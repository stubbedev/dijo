//! Tesseract through its C API (`capi.h`), in the process: linked into the static executable, or
//! else the library the build bundles, with the language data the build bundles. An engine per
//! model is loaded once and reused by one reading at a time, as our Java `LinkedTesseract` keeps
//! them, so that reading an image starts no process and loads no model.
//!
//! A reading runs to its end, as the `tesseract` program's does: the C API offers no safe way to
//! judge the words recognized so far while recognition runs, since a result iterator orders
//! right-to-left words by results the words not yet recognized do not have.
//!
//! The tesseract the static executable links, and the bundles' library, are built without
//! OpenMP, as tesseract's own CMake build is by default: readings run side by side on threads of
//! their own, a page each, rather than each dividing its work among a team of tesseract's.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::{c_char, c_float, c_int, CStr, CString};
use std::fmt;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::bitmap::Density;
use super::slots;
use super::table;
use crate::memory;

/// How long an engine may sit unused before it is freed with the model it loaded.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// The model orientation and script detection runs with.
const OSD_MODEL: &str = "osd";

/// The most threads that help a reading recognise the words of its page, beside the thread it
/// runs on: past four, the layout analysis tesseract runs alone takes most of the time left, and
/// each thread more costs more processor time than it saves.
const MAX_HELPERS: usize = 3;

/// The threads a reading with each number of helpers recognises its words on, as tesseract's
/// `lstm_threads` takes them.
const THREADS: [&CStr; MAX_HELPERS + 1] = [c"1", c"2", c"3", c"4"];
/// `OEM_DEFAULT`: the engine a model's data has.
const OEM_DEFAULT: c_int = 3;
/// What joins the models of a language read with more than one, as `-l eng+deu` does.
pub(crate) const MODEL_SEPARATOR: char = '+';
/// The extension of a model's file.
const MODEL_EXTENSION: &str = ".traineddata";
/// `PSM_OSD_ONLY`.
const OSD_ONLY: c_int = 0;
/// `RIL_BLOCK`: blocks of text, images and lines, as a result iterator steps through them.
const BLOCK: c_int = 0;
/// `RIL_PARA`: paragraphs, as a result iterator steps through them.
const PARAGRAPH: c_int = 1;
/// `RIL_TEXTLINE`: lines of text, as a result iterator steps through them.
const LINE: c_int = 2;
/// `RIL_WORD`: words, as a result iterator steps through them.
const WORD: c_int = 3;
/// `PT_HEADING_TEXT`: a block layout analysis took for a heading.
const HEADING_BLOCK: c_int = 2;
/// `PT_PULLOUT_TEXT`: a block layout analysis took for text pulled out of the running text.
const PULLOUT_BLOCK: c_int = 3;
/// `PT_TABLE`: a block layout analysis found words aligned in columns in.
const TABLE_BLOCK: c_int = 6;
/// `PT_CAPTION_TEXT`: a block layout analysis took for a caption.
const CAPTION_BLOCK: c_int = 8;
/// `PT_FLOWING_IMAGE` to `PT_VERT_LINE`: the blocks `GetUTF8Text` leaves out, images and lines.
const IMAGE_AND_LINE_BLOCKS: std::ops::RangeInclusive<c_int> = 9..=13;
/// `L_SEVERITY_NONE`: Leptonica reports nothing.
const LEPTONICA_QUIET: c_int = 6;
/// The memory tesseract and Leptonica take to read a grey image, a pixel.
const GRAY_BYTES_PER_PIXEL: u64 = 4;
/// The memory tesseract and Leptonica take to read a colour image, a pixel.
const COLOUR_BYTES_PER_PIXEL: u64 = 11;
/// The pixels of an image whose layout, kept for later readings, takes a byte: scanned pages took
/// from a seventh of a byte a pixel to almost a third, for a noisy fax.
const PIXELS_PER_LAYOUT_BYTE: u64 = 3;

#[repr(C)]
struct BaseApi {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Monitor {
    _opaque: [u8; 0],
}

/// Leptonica's image.
#[repr(C)]
struct Pix {
    _opaque: [u8; 0],
}

/// A walk through what an engine read.
#[repr(C)]
struct ResultIterator {
    _opaque: [u8; 0],
}

/// The layout a [`ResultIterator`] walks through.
#[repr(C)]
struct PageIterator {
    _opaque: [u8; 0],
}

/// The layout an engine found in an image, which engines of other models recognize the image in.
#[repr(C)]
struct PageLayout {
    _opaque: [u8; 0],
}

/// Declares the C functions readings call, once: as the static executable links them, and as a
/// table of pointers a loaded library resolves.
macro_rules! c_api {
    ($($field:ident = $symbol:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        /// The functions of tesseract's C API, and Leptonica's, that readings call.
        struct Api {
            $($field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        /// The names of the functions readings call, which a bundled library exports.
        #[cfg(test)]
        const SYMBOLS: &[&str] = &[$(stringify!($symbol)),*];

        #[cfg(feature = "static")]
        mod linked {
            use super::*;

            extern "C" {
                $(pub(super) fn $symbol($(_: $argument),*) $(-> $result)?;)*
            }
        }

        impl Api {
            /// The functions linked into the static executable.
            #[cfg(feature = "static")]
            fn linked() -> Self {
                Self { $($field: linked::$symbol,)* }
            }

            /// The functions of a loaded library, or which one it lacks.
            #[cfg(not(feature = "static"))]
            fn resolved(library: &libloading::Library) -> Result<Self, String> {
                Ok(Self {
                    $($field: *unsafe {
                        library.get::<unsafe extern "C" fn($($argument),*) $(-> $result)?>(
                            concat!(stringify!($symbol), "\0").as_bytes(),
                        )
                    }
                    .map_err(|e| format!(
                        "it has no {}: {}",
                        stringify!($symbol),
                        crate::bundle::loader_message(&e)
                    ))?,)*
                })
            }
        }
    };
}

c_api! {
    version = TessVersion() -> *const c_char;
    create = TessBaseAPICreate() -> *mut BaseApi;
    delete = TessBaseAPIDelete(*mut BaseApi);
    init = TessBaseAPIInit4(
        *mut BaseApi, *const c_char, *const c_char, c_int, *mut *mut c_char, c_int,
        *mut *mut c_char, *mut *mut c_char, usize, c_int) -> c_int;
    set_variable = TessBaseAPISetVariable(*mut BaseApi, *const c_char, *const c_char) -> c_int;
    set_page_seg_mode = TessBaseAPISetPageSegMode(*mut BaseApi, c_int);
    set_image = TessBaseAPISetImage(*mut BaseApi, *const u8, c_int, c_int, c_int, c_int);
    set_pix = TessBaseAPISetImage2(*mut BaseApi, *mut Pix);
    set_source_resolution = TessBaseAPISetSourceResolution(*mut BaseApi, c_int);
    read_pix = pixReadMem(*const u8, usize) -> *mut Pix;
    destroy_pix = pixDestroy(*mut *mut Pix);
    recognize = TessBaseAPIRecognize(*mut BaseApi, *mut Monitor) -> c_int;
    find_page_layout = TessBaseAPIFindPageLayout(*mut BaseApi) -> *mut PageLayout;
    fits_page_layout = TessBaseAPIFitsPageLayout(*const BaseApi, *const PageLayout) -> c_int;
    recognize_in_page_layout = TessBaseAPIRecognizeInPageLayout(
        *mut BaseApi, *const PageLayout, *mut Monitor) -> c_int;
    delete_page_layout = TessPageLayoutDelete(*mut PageLayout);
    result_iterator = TessBaseAPIGetIterator(*mut BaseApi) -> *mut ResultIterator;
    delete_result_iterator = TessResultIteratorDelete(*mut ResultIterator);
    page_iterator = TessResultIteratorGetPageIterator(*mut ResultIterator) -> *mut PageIterator;
    next = TessPageIteratorNext(*mut PageIterator, c_int) -> c_int;
    at_beginning_of = TessPageIteratorIsAtBeginningOf(*const PageIterator, c_int) -> c_int;
    bounding_box = TessPageIteratorBoundingBox(
        *const PageIterator, c_int, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int;
    block_type = TessPageIteratorBlockType(*const PageIterator) -> c_int;
    iterated_text = TessResultIteratorGetUTF8Text(*const ResultIterator, c_int) -> *mut c_char;
    iterated_confidence = TessResultIteratorConfidence(*const ResultIterator, c_int) -> c_float;
    delete_text = TessDeleteText(*const c_char);
    mean_text_conf = TessBaseAPIMeanTextConf(*mut BaseApi) -> c_int;
    is_valid_word = TessBaseAPIIsValidWord(*mut BaseApi, *const c_char) -> c_int;
    clear = TessBaseAPIClear(*mut BaseApi);
    clear_persistent_cache = TessBaseAPIClearPersistentCache(*mut BaseApi);
    detect_orientation_script = TessBaseAPIDetectOrientationScript(
        *mut BaseApi, *mut c_int, *mut c_float, *mut *const c_char, *mut c_float) -> c_int;
    create_monitor = TessMonitorCreate() -> *mut Monitor;
    delete_monitor = TessMonitorDelete(*mut Monitor);
    set_deadline = TessMonitorSetDeadlineMSecs(*mut Monitor, c_int);
    set_message_severity = setMsgSeverity(c_int) -> c_int;
}

/// How tesseract segments a page into text, as `--psm` numbers the modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageSegMode(pub(crate) u8);

/// How tesseract binarises an image, as its `thresholding_method` variable numbers the methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Thresholding {
    /// Otsu's threshold for the whole image.
    Otsu,
    /// Sauvola's adaptive threshold, for images lit unevenly.
    Sauvola,
}

impl Thresholding {
    fn value(self) -> &'static CStr {
        match self {
            Self::Otsu => c"0",
            Self::Sauvola => c"2",
        }
    }
}

/// An image as tesseract reads it.
#[derive(Debug, Clone)]
pub(crate) enum Pixels<'a> {
    /// Grey levels, row by row without padding, a byte each.
    Gray {
        data: &'a [u8],
        width: u32,
        height: u32,
    },
    /// Red, green and blue levels, row by row without padding, three bytes a pixel.
    Rgb {
        data: &'a [u8],
        width: u32,
        height: u32,
    },
    /// An image file of an image of `width` by `height` pixels, which tesseract decodes with
    /// Leptonica, as the `tesseract` program does a file it is handed: with the resolution the
    /// file records, and the transparency of a PNG laid over white.
    Encoded {
        data: Cow<'a, [u8]>,
        width: u32,
        height: u32,
    },
}

impl Pixels<'_> {
    /// The width and height of the image.
    fn extent(&self) -> (u32, u32) {
        match self {
            Self::Gray { width, height, .. }
            | Self::Rgb { width, height, .. }
            | Self::Encoded { width, height, .. } => (*width, *height),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Gray { width, height, .. } | Self::Rgb { width, height, .. } => {
                format!("a {width}x{height} image")
            }
            Self::Encoded { data, .. } => format!("an image file of {} bytes", data.len()),
        }
    }

    /// The memory tesseract and Leptonica take to read the image, beyond the counting
    /// allocator's sight: their copy of it, thresholded, and what recognition holds besides. A
    /// grey image takes four bytes a pixel, a colour one, held in 32 bits a pixel and turned
    /// grey, eleven, as the `tesseract` program's peak shows on images of 14 million pixels.
    fn footprint(&self) -> u64 {
        let (width, height, bytes) = match self {
            Self::Gray { width, height, .. } => (width, height, GRAY_BYTES_PER_PIXEL),
            Self::Rgb { width, height, .. } | Self::Encoded { width, height, .. } => {
                (width, height, COLOUR_BYTES_PER_PIXEL)
            }
        };
        u64::from(*width) * u64::from(*height) * bytes
    }

    /// The memory the layout tesseract finds in the image takes while it is kept: the binary
    /// image the lines found are removed from, a bit a pixel, and the outlines of what is on it.
    fn layout_footprint(&self) -> u64 {
        let (width, height) = self.extent();
        u64::from(width) * u64::from(height) / PIXELS_PER_LAYOUT_BYTE
    }

    /// Reserves the memory reading the image takes against the budget of the extraction, or
    /// fails when it does not fit.
    fn reserve(&self) -> Result<memory::Reserved, OcrError> {
        self.reserve_bytes(self.footprint())
    }

    fn reserve_bytes(&self, bytes: u64) -> Result<memory::Reserved, OcrError> {
        memory::reserve(bytes).map_err(|limit| OcrError::MemoryLimit {
            image: self.describe(),
            limit,
        })
    }

    /// Hands the image to an engine, which copies it: false when Leptonica cannot decode it.
    unsafe fn set_on(&self, api: &Api, handle: *mut BaseApi, density: Option<Density>) -> bool {
        match self {
            Self::Gray {
                data,
                width,
                height,
            } => (api.set_image)(
                handle,
                data.as_ptr(),
                *width as c_int,
                *height as c_int,
                1,
                *width as c_int,
            ),
            Self::Rgb {
                data,
                width,
                height,
            } => (api.set_image)(
                handle,
                data.as_ptr(),
                *width as c_int,
                *height as c_int,
                3,
                (*width * 3) as c_int,
            ),
            Self::Encoded { data, .. } => {
                let mut pix = (api.read_pix)(data.as_ptr(), data.len());
                if pix.is_null() {
                    return false;
                }
                (api.set_pix)(handle, pix);
                (api.destroy_pix)(&mut pix);
            }
        }
        if let Some(density) = density {
            (api.set_source_resolution)(handle, density.dpi());
        }
        true
    }
}

/// What tesseract read in an image: its text as the text renderer writes it, the mean
/// confidence of its words from 0 to 100, as `MeanTextConf` takes it, 0 without words, the
/// blocks of text it read, in the order their texts make up its text, and the width and height
/// of the image their areas lie in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reading {
    pub(crate) text: String,
    pub(crate) confidence: i32,
    pub(crate) blocks: Vec<Block>,
    pub(crate) extent: (u32, u32),
}

#[cfg(test)]
thread_local! {
    /// The orientation and script detections run on this thread.
    pub(crate) static DETECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The models of the readings made on this thread, in their order.
    pub(crate) static READINGS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// What orientation and script detection found in an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Detection {
    /// The script, by tesseract's name, or none when detection could not judge the image.
    pub(crate) script: Option<String>,
    /// The clockwise quarter turns that make the image upright.
    pub(crate) clockwise_quarter_turns: u8,
}

/// Why tesseract read nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrError {
    /// It did not finish within the time the reading was given.
    TimedOut {
        image: String,
        millis: u128,
    },
    /// It could not read the image.
    Failed {
        image: String,
        model: String,
    },
    /// It could not load a model.
    Model {
        model: String,
    },
    /// A model asked for is not among those the build bundles.
    NotInstalled {
        model: String,
        installed: Vec<String>,
    },
    Rereading {
        model: String,
        reason: String,
    },
    /// The models it reads with could not be listed.
    Models {
        dir: String,
        reason: String,
    },
    /// The tesseract the build carries could not be set up, for this reason.
    Unavailable {
        reason: String,
    },
    /// Reading the image would take more memory than is left of the extraction's budget, of
    /// `limit` bytes.
    MemoryLimit {
        image: String,
        limit: u64,
    },
}

impl fmt::Display for OcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut { image, millis } => write!(
                f,
                "Reading {image} failed: tesseract timed out after {millis} ms"
            ),
            Self::Failed { image, model } => write!(
                f,
                "Reading {image} failed: tesseract could not read it with {model}"
            ),
            Self::Model { model } => write!(f, "tesseract cannot load the model {model}"),
            Self::NotInstalled { model, installed } => write!(
                f,
                "The OCR language {model} is not installed; the installed ones are {}",
                installed.join(", ")
            ),
            Self::Rereading { model, reason } => {
                write!(f, "Reading again with PP-OCR's {model} failed: {reason}")
            }
            Self::Models { dir, reason } => {
                write!(f, "Listing tesseract's models under {dir} failed: {reason}")
            }
            Self::Unavailable { reason } => write!(f, "tesseract cannot run: {reason}"),
            Self::MemoryLimit { image, limit } => write!(
                f,
                "Reading {image} failed: it takes more memory than is left of the budget of \
                 {limit} bytes"
            ),
        }
    }
}

/// The layouts tesseract found in an image, each kept for the readings of the image with the
/// models it fits, which recognize the image in it rather than threshold the image and analyse its
/// layout again: those whose engines would find it, their variables and the direction of their
/// language alike.
#[derive(Default)]
pub(crate) struct Layouts(Mutex<Vec<Layout>>);

impl Layouts {
    /// Frees the layouts found, for an image no reading will recognize in them again.
    pub(crate) fn forget(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl fmt::Debug for Layouts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let layouts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_tuple("Layouts").field(&layouts.len()).finish()
    }
}

/// A layout tesseract found in an image, the memory it takes reserved, and the library that frees
/// it.
struct Layout {
    handle: NonNull<PageLayout>,
    delete: unsafe extern "C" fn(*mut PageLayout),
    _reserved: memory::Reserved,
    #[cfg(not(feature = "static"))]
    _library: Arc<libloading::Library>,
}

// SAFETY: a layout is read by one engine at a time, under the lock of its image's layouts, and
// never changes.
unsafe impl Send for Layout {}

impl Drop for Layout {
    fn drop(&mut self) {
        unsafe { (self.delete)(self.handle.as_ptr()) };
    }
}

/// An engine with a model loaded, used by one reading at a time.
struct Engine(NonNull<BaseApi>);

// SAFETY: an engine is used by one thread at a time, the one the pool hands it to.
unsafe impl Send for Engine {}

/// An engine no reading is using, the model it loaded, and since when.
struct Idle<E> {
    model: String,
    engine: E,
    since: Instant,
}

/// The engines no reading is using, the one released last at the end: as many as readings run
/// side by side at most, whichever their models, so that what they hold does not grow with the
/// models a long-running process has read with.
struct IdleEngines<E> {
    capacity: usize,
    engines: Vec<Idle<E>>,
}

impl<E> IdleEngines<E> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            engines: Vec::with_capacity(capacity + 1),
        }
    }

    /// The idle engine for `model` released last, if any, and the engines to free: those idle
    /// for [`IDLE`] by `now`.
    fn take(&mut self, model: &str, now: Instant) -> (Option<E>, Vec<E>) {
        let expired = self
            .engines
            .extract_if(.., |idle| now.duration_since(idle.since) >= IDLE)
            .map(|idle| idle.engine)
            .collect();
        let taken = self
            .engines
            .iter()
            .rposition(|idle| idle.model == model)
            .map(|index| self.engines.remove(index).engine);
        (taken, expired)
    }

    /// Keeps `engine` for `model` idle from `now` on, and returns the engine to free when that
    /// leaves more idle than the capacity: the one idle the longest.
    fn release(&mut self, model: &str, engine: E, now: Instant) -> Option<E> {
        self.engines.push(Idle {
            model: model.to_owned(),
            engine,
            since: now,
        });
        (self.engines.len() > self.capacity).then(|| self.engines.remove(0).engine)
    }

    /// The idle engines for `model`, no longer kept.
    fn forget(&mut self, model: &str) -> Vec<E> {
        self.engines
            .extract_if(.., |idle| idle.model == model)
            .map(|idle| idle.engine)
            .collect()
    }

    fn drain(&mut self) -> impl Iterator<Item = E> + '_ {
        self.engines.drain(..).map(|idle| idle.engine)
    }
}

/// Tesseract in this process, and its engines.
pub struct Tesseract {
    api: Api,
    /// Where the models are: the language data the build carries.
    data_dir: std::path::PathBuf,
    /// `data_dir` as tesseract takes it.
    datapath: CString,
    idle: Mutex<IdleEngines<Engine>>,
    languages: Mutex<Option<Arc<BTreeSet<String>>>>,
    #[cfg(not(feature = "static"))]
    library: Arc<libloading::Library>,
}

impl fmt::Debug for Tesseract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tesseract")
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl Tesseract {
    /// The tesseract linked into the static executable, with the language data under `data_dir`.
    #[cfg(feature = "static")]
    pub(crate) fn linked(data_dir: &std::path::Path) -> Result<Self, String> {
        Self::new(Api::linked(), data_dir)
    }

    /// The tesseract of a library, with the language data under `data_dir`.
    #[cfg(not(feature = "static"))]
    pub(crate) fn loaded(
        library: &std::path::Path,
        data_dir: &std::path::Path,
    ) -> Result<Self, String> {
        let loaded = unsafe { libloading::Library::new(library) }.map_err(|e| {
            format!(
                "Loading tesseract's library {} failed: {}",
                library.display(),
                crate::bundle::loader_message(&e)
            )
        })?;
        let api = Api::resolved(&loaded)
            .map_err(|e| format!("tesseract's library {} is unusable: {e}", library.display()))?;
        Self::new(api, data_dir, Arc::new(loaded))
    }

    fn new(
        api: Api,
        data_dir: &std::path::Path,
        #[cfg(not(feature = "static"))] library: Arc<libloading::Library>,
    ) -> Result<Self, String> {
        let datapath = c_path(data_dir)?;
        unsafe { (api.set_message_severity)(LEPTONICA_QUIET) };
        Ok(Self {
            api,
            data_dir: data_dir.to_path_buf(),
            datapath,
            idle: Mutex::new(IdleEngines::new(crate::process::processors())),
            languages: Mutex::new(None),
            #[cfg(not(feature = "static"))]
            library,
        })
    }

    /// The version of the tesseract, as `TessVersion` reports it.
    pub(crate) fn version(&self) -> String {
        unsafe { CStr::from_ptr((self.api.version)()) }
            .to_string_lossy()
            .into_owned()
    }

    /// Reads the text in an image with a model, a page segmentation mode and a thresholding,
    /// as `tesseract <image> stdout --psm <mode> -l <model> -c thresholding_method=<method>`
    /// prints it, with its words' mean confidence, within `timeout` when it has one. With the
    /// layouts found in the image, it reads in one that fits rather than find it again, or else
    /// keeps the one it finds.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read(
        &self,
        image: Pixels<'_>,
        density: Option<Density>,
        layouts: Option<&Layouts>,
        model: &str,
        segmentation: PageSegMode,
        thresholding: Thresholding,
        timeout: Option<Duration>,
    ) -> Result<Reading, OcrError> {
        #[cfg(test)]
        READINGS.with(|readings| readings.borrow_mut().push(model.to_owned()));
        let _reserved = image.reserve()?;
        let engine = self.take(model)?;
        let helpers = slots::helpers(MAX_HELPERS);
        let result = self.recognize(
            &engine,
            image,
            density,
            layouts,
            model,
            segmentation,
            thresholding,
            timeout,
            helpers.count(),
        );
        drop(helpers);
        self.release(model, engine);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn recognize(
        &self,
        engine: &Engine,
        image: Pixels<'_>,
        density: Option<Density>,
        layouts: Option<&Layouts>,
        model: &str,
        segmentation: PageSegMode,
        thresholding: Thresholding,
        timeout: Option<Duration>,
        helpers: usize,
    ) -> Result<Reading, OcrError> {
        let api = &self.api;
        let handle = engine.0.as_ptr();
        let failed = || OcrError::Failed {
            image: image.describe(),
            model: model.to_owned(),
        };
        let monitor = MonitorGuard::new(api);
        unsafe {
            (api.set_variable)(
                handle,
                c"thresholding_method".as_ptr(),
                thresholding.value().as_ptr(),
            );
            (api.set_variable)(handle, c"lstm_threads".as_ptr(), THREADS[helpers].as_ptr());
            (api.set_page_seg_mode)(handle, c_int::from(segmentation.0));
            if !image.set_on(api, handle, density) {
                return Err(failed());
            }
            if let Some(timeout) = timeout {
                let millis = c_int::try_from(timeout.as_millis()).unwrap_or(c_int::MAX);
                (api.set_deadline)(monitor.0, millis);
            }
        }
        let start = Instant::now();
        let status = match layouts {
            Some(layouts) => self.recognize_in_layout(handle, monitor.0, layouts, &image),
            None => Ok(unsafe { (api.recognize)(handle, monitor.0) }),
        };
        let reading = match status {
            Err(error) => Err(error),
            Ok(status) if status < 0 => {
                match timeout.filter(|&timeout| start.elapsed() >= timeout) {
                    Some(timeout) => Err(OcrError::TimedOut {
                        image: image.describe(),
                        millis: timeout.as_millis(),
                    }),
                    None => Err(failed()),
                }
            }
            Ok(_) => unsafe { text_of(api, handle, image.extent()) }.ok_or_else(failed),
        };
        unsafe { (api.clear)(handle) };
        reading
    }

    /// Recognizes the image an engine was handed in the first of its layouts the engine fits, or
    /// else finds its layout, keeps it with the others, and recognizes the image in it: the
    /// status of the recognition.
    fn recognize_in_layout(
        &self,
        handle: *mut BaseApi,
        monitor: *mut Monitor,
        layouts: &Layouts,
        image: &Pixels<'_>,
    ) -> Result<c_int, OcrError> {
        let api = &self.api;
        let mut found = layouts.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(layout) = found
            .iter()
            .find(|layout| unsafe { (api.fits_page_layout)(handle, layout.handle.as_ptr()) } != 0)
        {
            return Ok(unsafe {
                (api.recognize_in_page_layout)(handle, layout.handle.as_ptr(), monitor)
            });
        }
        let reserved = image.reserve_bytes(image.layout_footprint())?;
        let Some(layout) = NonNull::new(unsafe { (api.find_page_layout)(handle) }) else {
            return Ok(-1);
        };
        found.push(Layout {
            handle: layout,
            delete: api.delete_page_layout,
            _reserved: reserved,
            #[cfg(not(feature = "static"))]
            _library: Arc::clone(&self.library),
        });
        Ok(unsafe { (api.recognize)(handle, monitor) })
    }

    /// What `check` answers given whether a word is in a model's dictionary, as
    /// `TessBaseAPIIsValidWord` tells: the word list its recognizer reads with.
    pub(crate) fn with_dictionary<R>(
        &self,
        model: &str,
        check: impl FnOnce(&dyn Fn(&str) -> bool) -> R,
    ) -> Result<R, OcrError> {
        let engine = self.take(model)?;
        let handle = engine.0.as_ptr();
        let is_word = |word: &str| {
            CString::new(word)
                .is_ok_and(|word| unsafe { (self.api.is_valid_word)(handle, word.as_ptr()) } != 0)
        };
        let answer = check(&is_word);
        self.release(model, engine);
        Ok(answer)
    }

    /// Detects the orientation and script of an image, as `tesseract <image> stdout --psm 0`
    /// reports them, judged on the first fifty characters it classifies: ten, which stops
    /// sooner, take Thai for Latin. An image it cannot judge, such as one with too little text or
    /// one where no script is likelier than another, gives no script and no turns.
    pub(crate) fn detect(
        &self,
        image: Pixels<'_>,
        density: Option<Density>,
    ) -> Result<Detection, OcrError> {
        #[cfg(test)]
        DETECTIONS.with(|detections| detections.set(detections.get() + 1));
        let _reserved = image.reserve()?;
        let engine = self.take(OSD_MODEL)?;
        let api = &self.api;
        let handle = engine.0.as_ptr();
        let mut degrees: c_int = 0;
        let mut orientation_confidence: c_float = 0.0;
        let mut script: *const c_char = std::ptr::null();
        let mut script_confidence: c_float = 0.0;
        let found = unsafe {
            (api.set_page_seg_mode)(handle, OSD_ONLY);
            if !image.set_on(api, handle, density) {
                self.release(OSD_MODEL, engine);
                return Err(OcrError::Failed {
                    image: image.describe(),
                    model: OSD_MODEL.to_owned(),
                });
            }
            let detected = (api.detect_orientation_script)(
                handle,
                &mut degrees,
                &mut orientation_confidence,
                &mut script,
                &mut script_confidence,
            ) != 0;
            let found = (detected && !script.is_null())
                .then(|| CStr::from_ptr(script).to_string_lossy().into_owned());
            (api.clear)(handle);
            found
        };
        self.release(OSD_MODEL, engine);
        Ok(match found {
            Some(script) if decided(script_confidence) => Detection {
                script: Some(script),
                clockwise_quarter_turns: clockwise_quarter_turns(degrees),
            },
            _ => Detection {
                script: None,
                clockwise_quarter_turns: 0,
            },
        })
    }

    /// The models it reads with, named as `-l` names them, with a slash before a model in a
    /// subdirectory on every platform: `eng`, `script/Latin`.
    pub(crate) fn languages(&self) -> Result<Arc<BTreeSet<String>>, OcrError> {
        let mut known = self.languages.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(languages) = known.as_ref() {
            return Ok(Arc::clone(languages));
        }
        let languages = Arc::new(models_under(&self.data_dir)?);
        *known = Some(Arc::clone(&languages));
        Ok(languages)
    }

    /// Fails unless every model of a language, joined by `+` as `-l` joins them, is installed.
    pub fn check_installed(&self, language: &str) -> Result<(), OcrError> {
        let installed = self.languages()?;
        match language
            .split(MODEL_SEPARATOR)
            .find(|model| !installed.contains(*model))
        {
            Some(model) => Err(OcrError::NotInstalled {
                model: model.to_owned(),
                installed: installed
                    .iter()
                    .filter(|model| model.as_str() != OSD_MODEL)
                    .cloned()
                    .collect(),
            }),
            None => Ok(()),
        }
    }

    /// An idle engine for a model, the one used last, loaded when every engine for it is in use.
    /// Engines idle for longer than [`IDLE`] are freed first, so that a long-running process
    /// does not keep a model it read with once.
    fn take(&self, model: &str) -> Result<Engine, OcrError> {
        let (reused, expired) = self.idle().take(model, Instant::now());
        expired.into_iter().for_each(|engine| self.delete(engine));
        match reused {
            Some(engine) => Ok(engine),
            None => self.create(model),
        }
    }

    /// Frees the idle engines for models no reading is expected to read with again, the
    /// dictionaries tesseract keeps for every engine that no engine reads with any longer, which
    /// hold the mapped models they were loaded from, and returns the memory they took to the
    /// system.
    pub(crate) fn forget<'m>(&self, models: impl IntoIterator<Item = &'m str>) {
        let forgotten: Vec<Engine> = {
            let mut idle = self.idle();
            models
                .into_iter()
                .flat_map(|model| idle.forget(model))
                .collect()
        };
        if forgotten.is_empty() {
            return;
        }
        forgotten.into_iter().for_each(|engine| self.delete(engine));
        unsafe { (self.api.clear_persistent_cache)(std::ptr::null_mut()) };
        return_freed_memory();
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, IdleEngines<Engine>> {
        self.idle.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn delete(&self, engine: Engine) {
        unsafe { (self.api.delete)(engine.0.as_ptr()) };
    }

    /// A new engine for a model, set up as readings with it need it.
    fn create(&self, model: &str) -> Result<Engine, OcrError> {
        let unloadable = || OcrError::Model {
            model: model.to_owned(),
        };
        let language = CString::new(model).map_err(|_| unloadable())?;
        let api = &self.api;
        let handle = NonNull::new(unsafe { (api.create)() }).ok_or_else(unloadable)?;
        let datapath = self.datapath.as_ptr();
        let (mut names, mut values): (Vec<_>, Vec<_>) = init_variables(model)
            .iter()
            .map(|(name, value)| (name.as_ptr().cast_mut(), value.as_ptr().cast_mut()))
            .unzip();
        let initialized = unsafe {
            (api.set_variable)(
                handle.as_ptr(),
                c"debug_file".as_ptr(),
                c"/dev/null".as_ptr(),
            );
            (api.init)(
                handle.as_ptr(),
                datapath,
                language.as_ptr(),
                OEM_DEFAULT,
                std::ptr::null_mut(),
                0,
                names.as_mut_ptr(),
                values.as_mut_ptr(),
                names.len(),
                0,
            ) == 0
        };
        if !initialized {
            unsafe { (api.delete)(handle.as_ptr()) };
            return Err(unloadable());
        }
        for (name, value) in engine_variables(model) {
            unsafe { (api.set_variable)(handle.as_ptr(), name.as_ptr(), value.as_ptr()) };
        }
        Ok(Engine(handle))
    }

    fn release(&self, model: &str, engine: Engine) {
        let evicted = self.idle().release(model, engine, Instant::now());
        if let Some(engine) = evicted {
            self.delete(engine);
        }
    }
}

impl Drop for Tesseract {
    fn drop(&mut self) {
        let engines: Vec<Engine> = self
            .idle
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        engines.into_iter().for_each(|engine| self.delete(engine));
    }
}

/// Returns the memory freed and not yet given back to the system: glibc keeps what a thread frees
/// in that thread's arena, where the threads PP-OCR runs on, which allocate from arenas of their
/// own, never reuse it.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn return_freed_memory() {
    extern "C" {
        fn malloc_trim(pad: usize) -> c_int;
    }
    unsafe { malloc_trim(0) };
}

/// Returns the memory freed and not yet given back to the system, which allocators other than
/// glibc's give back as they free it.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn return_freed_memory() {}

/// The variables an engine for a model is set up with. The orientation and script model's engine
/// only detects, so it never learns, and keeps no adapted class for each of the unichars of every
/// script it tells apart (tesseract-patches/adapts-only-while-learning.patch).
fn init_variables(model: &str) -> &'static [(&'static CStr, &'static CStr)] {
    if model == OSD_MODEL {
        &[(c"classify_enable_learning", c"0")]
    } else {
        &[]
    }
}

/// The variables an engine for a model is set to once it is initialised. A reading engine
/// separates no pages, takes all text as proportional, which skips the fixed-pitch test, and
/// reads no line a second time inverted, which tesseract would do for every line it reads with
/// little confidence: the preparation inverts light text on a dark ground, of the whole page and
/// of each region, before tesseract sees it.
fn engine_variables(model: &str) -> &'static [(&'static CStr, &'static CStr)] {
    if model == OSD_MODEL {
        &[]
    } else {
        &[
            (c"page_separator", c""),
            (c"textord_all_prop", c"1"),
            (c"invert_threshold", c"0"),
        ]
    }
}

/// A path as tesseract's C API takes it.
fn c_path(path: &std::path::Path) -> Result<CString, String> {
    path.to_str()
        .and_then(|text| CString::new(text).ok())
        .ok_or_else(|| format!("The language data path {} is not UTF-8", path.display()))
}

/// The models under a directory, in its subdirectories too, named as `-l` names them: their
/// paths below it without the `.traineddata`, with a slash between directories on every
/// platform.
fn models_under(dir: &std::path::Path) -> Result<BTreeSet<String>, OcrError> {
    let unlisted = |e: std::io::Error| OcrError::Models {
        dir: dir.display().to_string(),
        reason: e.to_string(),
    };
    let mut models = BTreeSet::new();
    let mut pending = vec![(dir.to_path_buf(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        for entry in std::fs::read_dir(&directory).map_err(unlisted)? {
            let entry = entry.map_err(unlisted)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map_err(unlisted)?.is_dir() {
                pending.push((entry.path(), format!("{prefix}{name}/")));
            } else if let Some(model) = name.strip_suffix(MODEL_EXTENSION) {
                models.insert(format!("{prefix}{model}"));
            }
        }
    }
    Ok(models)
}

/// The text an engine recognized in an image of `extent`, and its words' mean confidence.
unsafe fn text_of(api: &Api, handle: *mut BaseApi, extent: (u32, u32)) -> Option<Reading> {
    let found = blocks_of(api, handle)?;
    let order = reading_order(&found);
    let mut found: Vec<Option<Block>> = found.into_iter().map(Some).collect();
    let blocks: Vec<Block> = order
        .into_iter()
        .filter_map(|block| found[block].take())
        .collect();
    Some(Reading {
        text: blocks.iter().map(|block| block.text.as_str()).collect(),
        confidence: (api.mean_text_conf)(handle),
        blocks,
        extent,
    })
}

/// A block of text an engine read: where it lies on the image, what kind of text layout analysis
/// took it for, its paragraphs' text, the mean confidence of its words from 0 to 100, as
/// `Confidence` takes it at the block level, and its paragraphs' lines and words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) area: Area,
    pub(crate) kind: TextKind,
    pub(crate) text: String,
    pub(crate) confidence: i32,
    pub(crate) paragraphs: Vec<Paragraph>,
}

/// What kind of text layout analysis took a block for, as `PolyBlockType` tells the kinds that
/// hOCR writes the lines of apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextKind {
    /// Running text, and every kind hOCR writes as such.
    Flowing,
    /// `PT_HEADING_TEXT`.
    Heading,
    /// `PT_PULLOUT_TEXT`.
    Pullout,
    /// `PT_CAPTION_TEXT`.
    Caption,
    /// `PT_TABLE`: words aligned in columns.
    Table,
}

impl TextKind {
    fn of(block_type: c_int) -> Self {
        match block_type {
            HEADING_BLOCK => Self::Heading,
            PULLOUT_BLOCK => Self::Pullout,
            CAPTION_BLOCK => Self::Caption,
            TABLE_BLOCK => Self::Table,
            _ => Self::Flowing,
        }
    }
}

/// A paragraph an engine read: where it lies on the image, and its lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Paragraph {
    pub(crate) area: Area,
    pub(crate) lines: Vec<Line>,
}

/// A line of text an engine read: where it lies on the image, and its words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) area: Area,
    pub(crate) words: Vec<Word>,
}

/// A word an engine read: its text, where it lies on the image, and the confidence of it from 0
/// to 100, as hOCR's `x_wconf` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word {
    pub(crate) text: String,
    pub(crate) area: Area,
    pub(crate) confidence: i32,
}

impl Reading {
    /// Every area of the reading, of its blocks, paragraphs, lines and words, put where `place`
    /// puts it, in an image of `extent`.
    pub(crate) fn placed(mut self, extent: (u32, u32), place: impl Fn(Area) -> Area) -> Self {
        for block in &mut self.blocks {
            block.area = place(block.area);
            for paragraph in &mut block.paragraphs {
                paragraph.area = place(paragraph.area);
                for line in &mut paragraph.lines {
                    line.area = place(line.area);
                    for word in &mut line.words {
                        word.area = place(word.area);
                    }
                }
            }
        }
        Self { extent, ..self }
    }

    /// The words of the reading, in its order.
    pub(crate) fn words_mut(&mut self) -> impl Iterator<Item = &mut Word> {
        self.blocks
            .iter_mut()
            .flat_map(|block| &mut block.paragraphs)
            .flat_map(|paragraph| &mut paragraph.lines)
            .flat_map(|line| &mut line.words)
    }
}

/// A rectangle on an image, in pixels from its top left corner, `right` and `bottom` exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Area {
    pub(crate) left: c_int,
    pub(crate) top: c_int,
    pub(crate) right: c_int,
    pub(crate) bottom: c_int,
}

impl Area {
    pub(crate) fn width(&self) -> c_int {
        self.right - self.left
    }

    pub(crate) fn height(&self) -> c_int {
        self.bottom - self.top
    }

    pub(crate) fn centre(&self) -> (c_int, c_int) {
        (
            self.left.midpoint(self.right),
            self.top.midpoint(self.bottom),
        )
    }

    pub(crate) fn contains(&self, x: c_int, y: c_int) -> bool {
        self.left <= x && x < self.right && self.top <= y && y < self.bottom
    }

    /// Whether this area shares some of the width of `other`: whether they lie in one column. No
    /// column shares width with one beside it.
    pub(crate) fn shares_width(&self, other: &Area) -> bool {
        self.left < other.right && other.left < self.right
    }

    /// Whether this area starts higher than `other` and shares some of its width: whether it is
    /// read before it on a page, as a heading or a verse is before the prose under it, even when
    /// tightly set lines make their areas overlap.
    fn above(&self, other: &Area) -> bool {
        self.top < other.top && self.shares_width(other)
    }
}

/// The area of the element of `level` a page iterator is in.
unsafe fn area_of(api: &Api, page: *const PageIterator, level: c_int) -> Area {
    let (mut left, mut top, mut right, mut bottom) = (0, 0, 0, 0);
    (api.bounding_box)(page, level, &mut left, &mut top, &mut right, &mut bottom);
    Area {
        left,
        top,
        right,
        bottom,
    }
}

/// The text of the element of `level` a result iterator is at, none when it has none.
unsafe fn iterated_text(api: &Api, results: *const ResultIterator, level: c_int) -> Option<String> {
    let text = (api.iterated_text)(results, level);
    if text.is_null() {
        return None;
    }
    let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
    (api.delete_text)(text);
    Some(owned)
}

/// The blocks of text an engine read, in its order, each with the text of its paragraphs as
/// `GetUTF8Text` joins them, or as a table when layout analysis found one in it and its words fall
/// into columns, and with the lines and words of its paragraphs: images, lines and empty
/// paragraphs left out. None when it read nothing it can walk through.
unsafe fn blocks_of(api: &Api, handle: *mut BaseApi) -> Option<Vec<Block>> {
    let results = NonNull::new((api.result_iterator)(handle))?;
    let page = (api.page_iterator)(results.as_ptr());
    let mut blocks: Vec<Block> = Vec::new();
    let mut new_block = true;
    let mut in_paragraph = false;
    loop {
        if (api.at_beginning_of)(page, BLOCK) != 0 {
            tabulate(blocks.last_mut());
            new_block = true;
        }
        let block_type = (api.block_type)(page);
        let text_block = !IMAGE_AND_LINE_BLOCKS.contains(&block_type);
        if text_block && (api.at_beginning_of)(page, PARAGRAPH) != 0 {
            let paragraph = iterated_text(api, results.as_ptr(), PARAGRAPH);
            in_paragraph = paragraph.is_some();
            if let Some(paragraph) = paragraph {
                let lines = Paragraph {
                    area: area_of(api, page, PARAGRAPH),
                    lines: Vec::new(),
                };
                match blocks.last_mut().filter(|_| !new_block) {
                    Some(block) => {
                        block.text.push_str(&paragraph);
                        block.paragraphs.push(lines);
                    }
                    None => blocks.push(Block {
                        area: area_of(api, page, BLOCK),
                        kind: TextKind::of(block_type),
                        text: paragraph,
                        confidence: (api.iterated_confidence)(results.as_ptr(), BLOCK) as i32,
                        paragraphs: vec![lines],
                    }),
                }
                new_block = false;
            }
        }
        if let Some(paragraph) = blocks
            .last_mut()
            .filter(|_| text_block && in_paragraph && !new_block)
            .and_then(|block| block.paragraphs.last_mut())
        {
            if (api.at_beginning_of)(page, LINE) != 0 {
                paragraph.lines.push(Line {
                    area: area_of(api, page, LINE),
                    words: Vec::new(),
                });
            }
            if let (Some(line), Some(text)) = (
                paragraph.lines.last_mut(),
                iterated_text(api, results.as_ptr(), WORD),
            ) {
                line.words.push(Word {
                    text,
                    area: area_of(api, page, WORD),
                    confidence: (api.iterated_confidence)(results.as_ptr(), WORD) as i32,
                });
            }
        }
        if (api.next)(page, WORD) == 0 {
            break;
        }
    }
    tabulate(blocks.last_mut());
    (api.delete_result_iterator)(results.as_ptr());
    Some(blocks)
}

/// Writes the block read last as a table when layout analysis found one in it and the rows of
/// words read in it, its lines, fall into columns.
fn tabulate(block: Option<&mut Block>) {
    let Some(block) = block.filter(|block| block.kind == TextKind::Table) else {
        return;
    };
    let rows: Vec<Vec<table::Word>> = block
        .paragraphs
        .iter()
        .flat_map(|paragraph| &paragraph.lines)
        .map(|line| {
            line.words
                .iter()
                .map(|word| table::Word {
                    left: word.area.left,
                    right: word.area.right,
                    height: word.area.height(),
                })
                .collect()
        })
        .collect();
    if let Some(text) = table::tabulated(&block.text, &rows) {
        block.text = text;
    }
}

/// The order to read blocks in: tesseract's, but for a block that starts higher than another
/// read before it and shares some of its width, which is read first. Tesseract's layout
/// analysis sometimes splits a page set solid into blocks of a few lines each and puts some of
/// the prose under a heading or a verse before them, depending on a pixel's difference in the
/// rendering; columns, which share no width, keep its order. Each step reads the first block in
/// tesseract's order that no unread block lies above; since a block lies above another only
/// when its top is higher, every block is read.
fn reading_order(blocks: &[Block]) -> Vec<usize> {
    let below: Vec<Vec<usize>> = blocks
        .iter()
        .map(|block| {
            (0..blocks.len())
                .filter(|&other| block.area.above(&blocks[other].area))
                .collect()
        })
        .collect();
    let mut waiting = vec![0usize; blocks.len()];
    for &other in below.iter().flatten() {
        waiting[other] += 1;
    }
    let mut ready: BTreeSet<usize> = (0..blocks.len()).filter(|&i| waiting[i] == 0).collect();
    let mut order = Vec::with_capacity(blocks.len());
    while let Some(next) = ready.pop_first() {
        order.push(next);
        for &other in &below[next] {
            waiting[other] -= 1;
            if waiting[other] == 0 {
                ready.insert(other);
            }
        }
    }
    order
}

/// Whether detection decided on a script: whether its confidence is above zero. Our Java read
/// it as `GetOsdText` prints it, with two decimals, so that a confidence under 0.005 decided
/// none (#117).
fn decided(script_confidence: c_float) -> bool {
    script_confidence > 0.0
}

/// `OrientationIdToValue` of the orientation detection found, in clockwise quarter turns.
fn clockwise_quarter_turns(degrees: c_int) -> u8 {
    match degrees / 90 {
        1 => 3,
        2 => 2,
        3 => 1,
        _ => 0,
    }
}

/// A progress monitor, freed when dropped.
struct MonitorGuard<'a>(*mut Monitor, &'a Api);

impl<'a> MonitorGuard<'a> {
    fn new(api: &'a Api) -> Self {
        Self(unsafe { (api.create_monitor)() }, api)
    }
}

impl Drop for MonitorGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.1.delete_monitor)(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ci/tesseract-library` builds the bundled library to export the functions this module calls,
    /// which it lists in `c-api.txt`.
    #[test]
    fn the_bundled_library_exports_every_function_readings_call() {
        let exported = std::fs::read_to_string("../ci/tesseract-library/c-api.txt").unwrap();
        assert_eq!(exported.lines().collect::<Vec<_>>(), SYMBOLS);
    }

    fn block(left: c_int, top: c_int, right: c_int, bottom: c_int) -> Block {
        Block {
            area: Area {
                left,
                top,
                right,
                bottom,
            },
            kind: TextKind::Flowing,
            text: String::new(),
            confidence: 0,
            paragraphs: Vec::new(),
        }
    }

    #[test]
    fn reads_a_heading_and_a_verse_before_the_prose_under_them() {
        let prose = block(100, 700, 1500, 2000);
        let heading = block(400, 100, 1300, 180);
        let verse = block(200, 200, 1400, 650);
        assert_eq!(reading_order(&[prose, heading, verse]), [1, 2, 0]);
    }

    #[test]
    fn reads_blocks_of_a_page_set_solid_from_the_top_down() {
        let blocks = [
            block(152, 963, 1126, 1053),
            block(140, 1098, 1130, 1798),
            block(155, 137, 1128, 999),
            block(151, 1048, 1129, 1106),
            block(952, 1801, 1488, 1851),
        ];
        assert_eq!(reading_order(&blocks), [2, 0, 3, 1, 4]);
    }

    #[test]
    fn keeps_the_order_of_columns_side_by_side() {
        let left = || block(100, 100, 700, 2000);
        let right = || block(800, 300, 1400, 2000);
        assert_eq!(reading_order(&[left(), right()]), [0, 1]);
        assert_eq!(reading_order(&[right(), left()]), [0, 1]);
    }

    #[test]
    fn reads_what_spans_columns_above_them_first_and_below_them_last() {
        let left = block(100, 300, 700, 2000);
        let right = block(800, 300, 1400, 2000);
        let heading = block(100, 100, 1400, 250);
        let footer = block(100, 2100, 1400, 2200);
        assert_eq!(reading_order(&[left, right, footer, heading]), [3, 0, 1, 2]);
    }

    /// Engines of many models released one after another, as a long-running server reading
    /// documents in many languages releases them (#305): no more stay idle than readings run side
    /// by side, and the one idle the longest is freed for each beyond them.
    #[test]
    fn keeps_no_more_engines_idle_than_readings_run_side_by_side() {
        let now = Instant::now();
        let mut idle = IdleEngines::new(2);
        assert_eq!(idle.release("eng", 1, now), None);
        assert_eq!(idle.release("deu", 2, now), None);
        assert_eq!(idle.release("fra", 3, now), Some(1));
        assert_eq!(idle.release("eng", 4, now), Some(2));
        assert_eq!(idle.drain().collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn reuses_the_engine_of_a_model_released_last() {
        let now = Instant::now();
        let mut idle = IdleEngines::new(4);
        for (model, engine) in [("eng", 1), ("deu", 2), ("eng", 3)] {
            assert_eq!(idle.release(model, engine, now), None);
        }
        assert_eq!(idle.take("eng", now), (Some(3), Vec::new()));
        assert_eq!(idle.take("eng", now), (Some(1), Vec::new()));
        assert_eq!(idle.take("eng", now), (None, Vec::new()));
        assert_eq!(idle.take("deu", now), (Some(2), Vec::new()));
    }

    #[test]
    fn frees_the_engines_idle_too_long_when_one_is_taken() {
        let start = Instant::now();
        let mut idle = IdleEngines::new(4);
        assert_eq!(idle.release("eng", 1, start), None);
        assert_eq!(idle.release("deu", 2, start + IDLE / 2), None);
        assert_eq!(idle.take("fra", start + IDLE), (None, vec![1]));
        assert_eq!(idle.take("deu", start + IDLE), (Some(2), Vec::new()));
    }

    #[test]
    fn forgets_every_idle_engine_of_a_model_and_keeps_the_others() {
        let now = Instant::now();
        let mut idle = IdleEngines::new(4);
        for (model, engine) in [("kor", 1), ("eng", 2), ("kor", 3)] {
            assert_eq!(idle.release(model, engine, now), None);
        }
        assert_eq!(idle.forget("kor"), [1, 3]);
        assert_eq!(idle.forget("kor"), Vec::<i32>::new());
        assert_eq!(idle.drain().collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn turns_as_tesseract_reports_rotation() {
        assert_eq!(clockwise_quarter_turns(0), 0);
        assert_eq!(clockwise_quarter_turns(90), 3);
        assert_eq!(clockwise_quarter_turns(180), 2);
        assert_eq!(clockwise_quarter_turns(270), 1);
    }

    #[test]
    fn lists_models_as_tesseract_names_them() {
        let scratch = crate::formats::testing::Scratch::new("tessdata");
        scratch.write("eng.traineddata", b"");
        scratch.write("notes.txt", b"");
        std::fs::create_dir(scratch.directory().join("script")).unwrap();
        std::fs::write(scratch.directory().join("script/Latin.traineddata"), b"").unwrap();
        let models: Vec<String> = models_under(scratch.directory())
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(models, ["eng", "script/Latin"]);
    }

    #[test]
    fn a_models_dictionary_holds_the_words_of_its_language() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let held = |model, words: [&str; 2]| {
            tesseract
                .with_dictionary(model, |is_word| words.map(is_word))
                .unwrap()
        };
        assert_eq!(held("eng", ["such", "fuch"]), [true, false]);
        assert_eq!(held("spa", ["casa", "cafa"]), [true, false]);
    }

    /// Engines of one model share its dictionaries, which a patched tesseract reads in place in
    /// the mapped model file (#211): an engine reads on alike after every other engine of its
    /// model, of another tesseract, is freed.
    #[test]
    fn an_engine_reads_on_after_the_others_of_its_model_are_freed() {
        let image =
            std::fs::read("../test_files/documents/table-multi-row-column-cells.png").unwrap();
        let read = |tesseract: &Tesseract| {
            let pixels = Pixels::Encoded {
                data: Cow::Borrowed(&image),
                width: 1377,
                height: 648,
            };
            tesseract
                .read(
                    pixels,
                    None,
                    None,
                    "script/Latin",
                    PageSegMode(3),
                    Thresholding::Otsu,
                    None,
                )
                .unwrap()
                .text
        };
        let first = super::super::set_up().unwrap();
        let second = super::super::set_up().unwrap();
        let alone = read(&first);
        assert!(alone.contains("Participants"), "{alone}");
        assert_eq!(read(&second), alone);
        drop(first);
        assert_eq!(read(&second), alone);
    }

    /// Each block read carries the mean confidence of its words, which a clean table read in its
    /// language holds about as high as the whole page's.
    #[test]
    fn reads_each_block_with_the_confidence_of_its_words() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let image =
            std::fs::read("../test_files/documents/table-multi-row-column-cells.png").unwrap();
        let pixels = Pixels::Encoded {
            data: Cow::Borrowed(&image),
            width: 1377,
            height: 648,
        };
        let read = tesseract
            .read(
                pixels,
                None,
                None,
                "eng",
                PageSegMode(3),
                Thresholding::Otsu,
                None,
            )
            .unwrap();
        assert!(read.confidence > 80, "{read:?}");
        assert!(!read.blocks.is_empty(), "{read:?}");
        for block in &read.blocks {
            assert!(
                (read.confidence - block.confidence).abs() <= 15,
                "{block:?} in {read:?}"
            );
        }
    }

    #[test]
    fn reads_alike_with_threads_helping_and_without() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let image = std::fs::read("../quality/corpus/innsbrucker-nachrichten-1864.tif").unwrap();
        let read = |helpers| {
            let pixels = Pixels::Encoded {
                data: Cow::Borrowed(&image),
                width: 1536,
                height: 2275,
            };
            let engine = tesseract.take("deu_latf").unwrap();
            let read = tesseract.recognize(
                &engine,
                pixels,
                None,
                None,
                "deu_latf",
                PageSegMode(3),
                Thresholding::Otsu,
                None,
                helpers,
            );
            tesseract.release("deu_latf", engine);
            read.unwrap()
        };
        let engine = tesseract.take("deu_latf").unwrap();
        let known = unsafe {
            (tesseract.api.set_variable)(
                engine.0.as_ptr(),
                c"lstm_threads".as_ptr(),
                THREADS[1].as_ptr(),
            )
        };
        tesseract.release("deu_latf", engine);
        assert_ne!(known, 0, "the bundled tesseract has no lstm_threads");
        let alone = read(0);
        assert!(alone.text.contains("Gemahlin Katharina"), "{alone:?}");
        assert_eq!(read(MAX_HELPERS), alone);
        assert_eq!(read(0), alone);
    }

    /// A table found on a scan reads as born-digital tables are written (#376).
    #[test]
    fn reads_a_table_a_row_a_line_its_cells_separated_by_tabs() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let image = std::fs::read("../quality/corpus/table-scan.png").unwrap();
        let pixels = Pixels::Encoded {
            data: Cow::Borrowed(&image),
            width: 2550,
            height: 3300,
        };
        let read = tesseract
            .read(
                pixels,
                None,
                None,
                "eng",
                PageSegMode(3),
                Thresholding::Otsu,
                None,
            )
            .unwrap();
        assert!(
            read.text
                .contains("Year\tShips\tWind\tLamp lit\n1921\t412\tsouth-west\t17:05\n"),
            "{read:?}"
        );
    }

    /// Readings of one image with models whose engines are set alike and whose languages read in
    /// one direction recognize it in the layout the first of them found, and read what they read
    /// finding it themselves; a language read right to left, or another thresholding, finds a
    /// layout of its own (#334).
    #[test]
    fn readings_of_an_image_alike_share_the_layout_found_in_it() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let image =
            std::fs::read("../test_files/documents/table-multi-row-column-cells.png").unwrap();
        let read = |model: &str, thresholding: Thresholding, layouts: Option<&Layouts>| {
            let pixels = Pixels::Encoded {
                data: Cow::Borrowed(&image),
                width: 1377,
                height: 648,
            };
            tesseract
                .read(
                    pixels,
                    None,
                    layouts,
                    model,
                    PageSegMode(3),
                    thresholding,
                    None,
                )
                .unwrap()
        };
        let layouts = Layouts::default();
        for (model, thresholding, found) in [
            ("script/Latin", Thresholding::Otsu, 1),
            ("eng", Thresholding::Otsu, 1),
            ("deu", Thresholding::Otsu, 1),
            ("heb", Thresholding::Otsu, 2),
            ("ara", Thresholding::Otsu, 2),
            ("eng", Thresholding::Sauvola, 3),
            ("script/Latin", Thresholding::Sauvola, 3),
        ] {
            let shared = read(model, thresholding, Some(&layouts));
            assert_eq!(shared, read(model, thresholding, None), "{model}");
            assert_eq!(layouts.0.lock().unwrap().len(), found, "{model}");
        }
    }

    /// A page with no text reads as nothing with no confidence, alone and in the layout found in
    /// it, which holds no block: the patched tesseract takes such a page as recognized, so that
    /// asking the confidence of its words analyses its layout no second time
    /// (tesseract-patches/takes-empty-pages-as-read.patch, #359).
    #[test]
    fn reads_a_blank_page_as_nothing_with_no_confidence() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let (width, height) = (600, 400);
        let white = vec![u8::MAX; width as usize * height as usize];
        let read = |layouts: Option<&Layouts>| {
            let pixels = Pixels::Gray {
                data: &white,
                width,
                height,
            };
            tesseract
                .read(
                    pixels,
                    Density::per_inch(300.0, 300.0),
                    layouts,
                    "eng",
                    PageSegMode(3),
                    Thresholding::Otsu,
                    None,
                )
                .unwrap()
        };
        let nothing = Reading {
            text: String::new(),
            confidence: 0,
            blocks: Vec::new(),
            extent: (width, height),
        };
        let layouts = Layouts::default();
        assert_eq!(read(None), nothing);
        assert_eq!(read(Some(&layouts)), nothing);
        assert_eq!(read(Some(&layouts)), nothing);
        assert_eq!(layouts.0.lock().unwrap().len(), 1);
    }

    /// Readings and detections on many threads at once, each with an engine of its own taken
    /// from and given back to the shared pool, read what one reading alone reads (#62).
    #[test]
    fn reads_alike_on_many_threads_at_once() {
        fn encoded(image: &[u8]) -> Pixels<'_> {
            Pixels::Encoded {
                data: Cow::Borrowed(image),
                width: 1377,
                height: 648,
            }
        }
        let tesseract = crate::ocr::tesseract().unwrap();
        let image =
            std::fs::read("../test_files/documents/table-multi-row-column-cells.png").unwrap();
        let read = || {
            tesseract
                .read(
                    encoded(&image),
                    None,
                    None,
                    "eng",
                    PageSegMode(3),
                    Thresholding::Otsu,
                    None,
                )
                .unwrap()
        };
        let detect = || tesseract.detect(encoded(&image), None).unwrap();
        let (alone, detected) = (read(), detect());
        assert!(alone.text.contains("Participants"), "{}", alone.text);
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| (0..3).map(|_| (read(), detect())).collect::<Vec<_>>()))
                .collect();
            for thread in threads {
                for (reading, detection) in thread.join().unwrap() {
                    assert_eq!(reading, alone);
                    assert_eq!(detection, detected);
                }
            }
        });
    }

    /// An engine keeps only what its readings use, as the tesseract the builds patch sets them up
    /// (#308, #311): one for an LSTM model no empty adapted class for each of its unichars, which
    /// the legacy classifier it never runs would adapt (tesseract-patches/adapts-only-while-
    /// learning.patch), nor the universal ambiguities, whose unichars grew its unicharset's map
    /// (lstm-skips-universal-ambigs.patch), and the orientation engine, which never learns, no
    /// adapted classes either. Each bound lies between what the engine took with and without them:
    /// chi_sim 8.7 and 42.9 MiB, eng 1.8 and 10.2 MiB, osd 19.1 and 31.5 MiB.
    #[cfg(all(not(feature = "static"), target_os = "linux", target_env = "gnu"))]
    #[test]
    fn engines_keep_only_what_their_readings_use() {
        #[repr(C)]
        struct Mallinfo2 {
            arena: usize,
            ordblks: usize,
            smblks: usize,
            hblks: usize,
            hblkhd: usize,
            usmblks: usize,
            fsmblks: usize,
            uordblks: usize,
            fordblks: usize,
            keepcost: usize,
        }
        extern "C" {
            fn mallinfo2() -> Mallinfo2;
        }
        let allocated = || {
            let info = unsafe { mallinfo2() };
            info.hblkhd + info.uordblks
        };
        let tesseract = crate::ocr::tesseract().unwrap();
        for (model, most_mib) in [("chi_sim", 16), ("eng", 5), (OSD_MODEL, 25)] {
            let before = allocated();
            let engine = tesseract.create(model).unwrap();
            let taken = allocated().saturating_sub(before);
            tesseract.delete(engine);
            assert!(
                taken < most_mib << 20,
                "a {model} engine took {} MiB",
                taken >> 20
            );
        }
    }

    #[test]
    fn reading_engines_skip_the_fixed_pitch_test() {
        for model in ["eng", "script/Latin", "eng+deu"] {
            assert!(
                engine_variables(model).contains(&(c"textord_all_prop", c"1")),
                "{model}"
            );
        }
    }

    #[test]
    fn reading_engines_read_no_line_again_inverted() {
        for model in ["eng", "script/Latin", "eng+deu"] {
            assert!(
                engine_variables(model).contains(&(c"invert_threshold", c"0")),
                "{model}"
            );
        }
    }

    #[test]
    fn the_orientation_engine_takes_none_of_the_reading_variables() {
        assert!(engine_variables(OSD_MODEL).is_empty());
    }

    #[test]
    fn decides_on_any_confidence_above_zero() {
        assert!(decided(0.01));
        assert!(decided(0.006));
        assert!(decided(0.004));
        assert!(!decided(0.0));
        assert!(!decided(f32::NAN));
    }

    #[test]
    fn names_the_models_installed_when_one_asked_for_is_not() {
        let tesseract = crate::ocr::tesseract().unwrap();
        tesseract.check_installed("eng+deu").unwrap();
        let Err(OcrError::NotInstalled { model, installed }) = tesseract.check_installed("eng+xyz")
        else {
            panic!("a model that is not installed passed");
        };
        assert_eq!(model, "xyz");
        assert!(
            installed.iter().any(|model| model == "spa"),
            "{installed:?}"
        );
        assert!(!installed.iter().any(|model| model == OSD_MODEL));
    }
}

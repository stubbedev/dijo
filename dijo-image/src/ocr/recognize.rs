//! Our Java `PreparingOcrParser`'s reading of an image: prepared first, turned upright by its
//! EXIF orientation and by the skew of its text lines, and resized so its text lines are of a
//! size tesseract reads well and fast, then read as it is: with the automatic language, as
//! upright text in the script and model the extraction assumes. When tesseract is neither
//! confident of that reading nor reads it as text in a language, its orientation and script
//! detection runs: the image is turned by the quarter turns it finds and, with the automatic
//! language, read with a model for the script it finds. With the automatic language, a reading
//! whose language is detected is then read again with that language's model, when one is
//! installed and it was not read with it, and the more confident reading kept; the next images
//! are first read with that model. A reading tesseract is not confident of and that is in no
//! language is taken for noise, such as a texture or blank paper, and dropped. In the reading
//! kept, the long s of early modern print, which tesseract reads as f, is restored by the
//! dictionary of the language's model. With the automatic language, a reading of 90 or less
//! confidence of a page whose lines bend across it, as a curled page's do, is read again with its
//! page flattened by UVDoc, which is kept when it reads with at least 10 more confidence; then, in
//! a script PP-OCRv5 reads but not in blackletter, the page is read again with PP-OCRv5 and the
//! more confident reading kept. A page tesseract reads neither confidently nor in a language whose
//! text lines run down it, as Chinese and Japanese set vertically do, is read with PP-OCRv5 column
//! by column, and the more confident reading kept. A page whose paper may be stained, first read
//! neither confidently nor in a language, is read again with its background normalised and
//! thresholded locally when a strip of it reads clearly more confidently so. With the automatic
//! language, the blocks of a page read unconfidently that are not text in its language, and read
//! far less confidently than those that are, are read again line by line in the scripts detection
//! finds in them, each run of lines in another script with its model, and such a page is not read
//! again with PP-OCRv5.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use image::GrayImage;
use unicode_script::Script;

use super::bitmap::{self, Bitmap, Density};
use super::flatten::{flatten, Quad};
use super::ppocr::{ppocr, LineModel, Lines};
use super::prepare::{self, scaled_dimensions, Orientation};
use super::report::Report;
use super::script::{
    holds, installed_language, is_script_model, kin, language, language_model, reads_hangul,
    tagged_language, vertical_script, written_in, BLACKLETTER_SCRIPT,
};
use super::slots;
use super::tesseract::{
    Area, Block, Detection, Layouts, OcrError, PageSegMode, Paragraph, Pixels, Reading, Tesseract,
    Thresholding,
};
use super::text::{corrected, every_long_s_restored, lexicality, long_s_restored, Corrections};
use crate::config::{OcrOutputType, TesseractOcrConfig};
use crate::formats::embedded::OcrLanguage;
use crate::language::{self as detection, DetectedLanguage};
use crate::unicode::is_letter;

/// The most pixels an image may have to be prepared; a larger one is read as it is.
pub(crate) const MAX_PIXELS: u64 = 60_000_000;
/// The scripts whose large text reads as well once reduced: the alphabets of Europe. The dots
/// and joins of Arabic, for one, need the resolution.
const REDUCIBLE_SCRIPTS: [&str; 3] = ["Latin", "Cyrillic", "Greek"];
/// The script the first image of an extraction is first read in, without detection.
const ASSUMED_SCRIPT: &str = "Latin";
/// The mean word confidence above which a first reading as upright Latin text stands: upright
/// pages of Latin script read at 90 or more, other scripts and turned pages at 60 or less.
const MIN_CONFIDENCE: i32 = 80;
/// The mean word confidence below which a reading is taken for noise when it is mostly digits
/// and marks, or in no language detected with confidence: tesseract reads a texture or blank
/// paper at 40 or so, and pages of text at 80 or more. From it, a first reading in a language
/// detected with confidence stands too: worn, old or faxed type reads at 55 to 85, while other
/// scripts and pages upside down read at 50 or less and in no language.
const MIN_TEXT_CONFIDENCE: i32 = 50;
const MAX_REREAD_CONFIDENCE: i32 = 90;
const MIN_UNWARPED_GAIN: i32 = 10;
/// The lines of a block whose script detection judges, and whose reading in that script must be
/// text in a language, before each of its lines has its script detected: a block of fewer lines,
/// such as a heading, a caption or a fragment of a table, is left as it was read, since detection
/// rarely judges a single line.
const HEAD_LINES: usize = 2;
/// The confidence by which a block that is not text in a language must fall short of the blocks
/// of its page that are, by their words' mean confidence, for its scripts to be detected: a
/// block in a script the page's model lacks reads 40 to 73 below them, while the unconfident
/// blocks in the page's own script that detection was run on in vain, worn type and tables of
/// figures, read at most 31 below them.
const MIN_FOREIGN_SHORTFALL: i32 = 35;
/// The confidence by which the [`sample_strip`] of a page on [`prepare::stained`] paper, read with
/// its background normalised and thresholded locally, must exceed the page's first reading for
/// the page to be read so. A strip reads within 2 of its page prepared alike; a newspaper page
/// whose stains a single threshold turns into ink reads its strip 10 more confidently so, while
/// pages that read as well either way read it within 1 of the page or less confidently.
const MIN_EVENED_GAIN: i32 = 5;
/// The [`prepare::curl_degrees`] from which a page is curled, and flattened by UVDoc to read
/// again: a photographed page curling away from the camera bends its lines by 6.6, while scans and
/// flat photographs bend theirs by none.
const MIN_CURL_DEGREES: f64 = 1.0;
/// Scripts tesseract's detection takes for others (Armenian for upside-down Latin, Georgian for
/// Malayalam, Hebrew for Thai, and Hebrew, Han, Japanese, Devanagari or none for Korean, whose
/// Hangul it tells apart only at some sizes), tried in turn when no reading of an image with
/// plenty of text is confident: each on the image's [`sample_strip`] first, and on the whole image
/// only when the strip reads more confidently than the best reading so far.
const OVERLOOKED_SCRIPTS: [&str; 4] = ["Armenian", "Georgian", "Hebrew", "Korean"];
/// Scripts detection reports for pages in another script, which is read first in its place:
/// Georgian pages are reported as Malayalam. The reported script is then the first of the
/// overlooked ones tried.
const REPORTED_FOR: [(&str, &str); 1] = [("Malayalam", "Georgian")];
const MIN_WORDS_TO_RETRY: usize = 20;
const LANGUAGE_STRIP_LINES: usize = 6;
/// The fifths of a page's height, about its middle, that its [`sample_strip`] takes when its
/// lines run together.
const SAMPLE_FIFTHS: Range<usize> = 2..3;
/// The share of a page's height within which each edge of its [`sample_strip`] moves to the row
/// with the least ink, to cut between lines rather than through them.
const SAMPLE_EDGE_SHARE: usize = 20;
/// Pages are segmented without tesseract's own orientation and script detection (mode 3, where
/// Tika's default is 1): an image is turned upright before it is read, and detection runs only
/// when a first reading needs it.
const SEGMENTATION: PageSegMode = PageSegMode(3);
/// Pages kept as read with a model of Hangul are read again as a single column of text lines
/// (mode 4): tesseract's column finding takes each stroke of a Hangul syllable for a blob of its
/// own, grades the runs of them it cannot chain into text lines as neither text nor image, and
/// drops them with the parts of lines and whole paragraphs they hold (#379).
const HANGUL_SEGMENTATION: PageSegMode = PageSegMode(4);
/// `TesseractOCRConfig`'s defaults: the language, the time a run may take, and the largest image
/// file it reads.
const DEFAULT_LANGUAGE: &str = "eng";
const DEFAULT_TIMEOUT_SECONDS: i32 = 120;
const MAX_FILE_SIZE: u64 = i32::MAX as u64;

/// The language images are read in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Language {
    /// Each image's script is detected and read with a model for it.
    Auto,
    /// Tesseract's models, joined by `+`.
    Configured(String),
}

/// How the images of an extraction are read: our Java `OcrConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrSettings {
    language: Language,
    /// The time a run of tesseract may take, or none for no limit.
    timeout: Option<Duration>,
    output: OcrOutputType,
}

impl OcrSettings {
    pub fn of(config: &TesseractOcrConfig) -> Self {
        let language = match config.language() {
            Some(TesseractOcrConfig::AUTO_LANGUAGE) => Language::Auto,
            Some(language) => Language::Configured(language.to_owned()),
            None => Language::Configured(DEFAULT_LANGUAGE.to_owned()),
        };
        let seconds = config.timeout_seconds().unwrap_or(DEFAULT_TIMEOUT_SECONDS);
        Self {
            language,
            timeout: u64::try_from(seconds)
                .ok()
                .filter(|&seconds| seconds > 0)
                .map(Duration::from_secs),
            output: config.output_type(),
        }
    }

    /// How what OCR read is written.
    pub fn output(&self) -> OcrOutputType {
        self.output
    }

    /// The time a run of tesseract, or of a program decoding an image for it, may take.
    pub(crate) fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Whether each image's script is detected, and its first script is learned.
    pub fn auto(&self) -> bool {
        self.language == Language::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageHint {
    code: &'static str,
    script: &'static str,
}

impl LanguageHint {
    pub fn tagged(tag: &str) -> Option<Self> {
        tagged_language(tag).map(|(code, script)| Self { code, script })
    }

    pub fn detected(text: &str) -> Option<Self> {
        detection::detect(text)
            .filter(|detected| detected.reliable)
            .map(|detected| Self {
                code: detected.code,
                script: detected.script,
            })
    }
}

/// An image to read.
pub struct Image<'a> {
    /// Its pixels, as Java decoded them.
    pub(crate) bitmap: &'a Bitmap,
    /// Its file, when tesseract reads the file itself while the image needs no preparation, as
    /// it does an image Java does not decode for it.
    pub(crate) file: Option<&'a [u8]>,
    /// Whether it is small enough to prepare: [`MAX_PIXELS`] or fewer, and decoded as it is.
    pub(crate) preparable: bool,
    /// The size of the image's file, for the limits it is read within.
    pub(crate) file_size: u64,
    /// The EXIF orientation recorded in it.
    pub(crate) orientation: Option<Orientation>,
    /// Its pixels to the inch, as its file records them or as it was rendered.
    pub(crate) density: Option<Density>,
    png: OnceLock<Vec<u8>>,
    detection: OnceLock<Detection>,
    layouts: Layouts,
}

impl<'a> Image<'a> {
    /// An image of a file of `file_size` bytes, prepared unless it has more than [`MAX_PIXELS`]
    /// pixels.
    pub fn of(
        bitmap: &'a Bitmap,
        file: Option<&'a [u8]>,
        file_size: u64,
        orientation: Option<Orientation>,
        density: Option<Density>,
    ) -> Self {
        let (width, height) = bitmap.dimensions();
        Self {
            bitmap,
            file,
            preparable: u64::from(width) * u64::from(height) <= MAX_PIXELS,
            file_size,
            orientation,
            density,
            png: OnceLock::new(),
            detection: OnceLock::new(),
            layouts: Layouts::default(),
        }
    }
}

/// How an image was read, and with the automatic language the script and model of the reading
/// kept, which the extraction assumes for its next images: none when it is noise.
#[derive(Debug)]
pub struct Recognized {
    pub read: Attempt,
    pub language: Option<OcrLanguage>,
}

/// An image read in the language detected in it: the best reading, the language, and the
/// image's reading in blackletter when it was read so on the way and that reading was not kept.
struct InDetectedLanguage {
    read: Attempt,
    language: Option<OcrLanguage>,
    blackletter: Option<Attempt>,
}

impl InDetectedLanguage {
    fn kept(read: Attempt, language: Option<OcrLanguage>) -> Self {
        Self {
            read,
            language,
            blackletter: None,
        }
    }
}

/// A way an image was prepared and what tesseract read in it that way.
#[derive(Debug, Clone)]
pub struct Attempt {
    prepared: Prepared,
    reading: Option<Reading>,
    /// Whether what tesseract read was taken for noise and dropped.
    noise: bool,
    recognizer: Option<&'static str>,
    /// The models of the runs of lines in scripts other than the page's that were read again
    /// with them, in their order.
    block_languages: Vec<String>,
}

impl Attempt {
    fn read(prepared: Prepared, reading: Reading) -> Self {
        Self {
            prepared,
            reading: Some(reading),
            noise: false,
            recognizer: None,
            block_languages: Vec::new(),
        }
    }

    fn confidence(&self) -> i32 {
        self.reading
            .as_ref()
            .map_or(-1, |reading| reading.confidence)
    }

    fn confident(&self) -> bool {
        self.confidence() > MIN_CONFIDENCE
    }

    /// The words of the reading, as `text.split("\\s+").length` counts them.
    fn words(&self) -> usize {
        self.reading
            .as_ref()
            .map_or(0, |reading| word_count(&reading.text))
    }

    /// The more confident of this attempt and another, this one on a tie.
    fn or(self, other: Attempt) -> Attempt {
        if other.confidence() > self.confidence() {
            other
        } else {
            self
        }
    }

    /// The language of what was read, when it is detected with confidence.
    fn detected_language(&self) -> Option<DetectedLanguage> {
        let reading = self.reading.as_ref()?;
        language_in_script(&reading.text, None)
    }

    /// The language of what was read, when it is detected with confidence in letters of the
    /// script it was read in, or in any script when it was read in the configured language.
    fn language_in_its_script(&self) -> Option<DetectedLanguage> {
        let reading = self.reading.as_ref()?;
        language_in_script(&reading.text, self.prepared.script.as_deref())
    }

    /// Whether what was read is text: in a language detected with confidence in its script, and
    /// read with a confidence of at least [`MIN_TEXT_CONFIDENCE`].
    fn in_a_language(&self) -> bool {
        self.confidence() >= MIN_TEXT_CONFIDENCE && self.language_in_its_script().is_some()
    }

    /// The attempt with its areas placed on `image` as it was decoded, and the image it was
    /// prepared into freed.
    fn placed_on(mut self, image: &Image<'_>) -> Self {
        let decoded = image.bitmap.dimensions();
        self.reading = self.reading.map(|reading| {
            let place = self.prepared.placement(image, reading.extent);
            reading.placed(decoded, place)
        });
        self.prepared.image = None;
        self
    }

    /// This attempt, its text dropped when it is noise: text tesseract read with less than
    /// [`MIN_TEXT_CONFIDENCE`] that is not mostly letters, such as the digits and marks it reads
    /// in a texture, or is in no language detected with confidence.
    fn without_noise(mut self) -> Self {
        let noise = self.reading.as_ref().is_some_and(|reading| {
            reading.confidence < MIN_TEXT_CONFIDENCE
                && !reading.text.trim().is_empty()
                && (!mostly_letters(&reading.text) || self.detected_language().is_none())
        });
        if let Some(reading) = self.reading.as_mut().filter(|_| noise) {
            reading.text.clear();
            reading.blocks.clear();
            self.noise = true;
        }
        self
    }

    /// The script and model it was read in, with the automatic language.
    fn language(&self) -> Option<OcrLanguage> {
        let prepared = &self.prepared;
        prepared.script.as_ref().map(|script| OcrLanguage {
            script: script.clone(),
            model: prepared.model.clone(),
        })
    }

    /// The report of how the image was read, on a page when it is one.
    pub fn report(&self, page: Option<u32>) -> String {
        let prepared = &self.prepared;
        Report::of(&prepared.model)
            .page(page)
            .script(prepared.script.as_deref())
            .exif_orientation(prepared.exif_orientation.map(Orientation::value))
            .prepared(
                prepared.decoded,
                prepared.flattening.is_some(),
                prepared.inverted,
                prepared.despeckled,
                prepared.quarter_turns,
                prepared.skew_degrees,
                prepared.scale,
                prepared.uneven_lighting,
            )
            .inverted_regions(prepared.inverted_regions)
            .noise(self.noise)
            .unwarped(prepared.unwarped)
            .ppocr(self.recognizer)
            .block_languages(&self.block_languages)
            .json()
    }

    /// The text read, unless the image was outside the limits it is read within.
    pub fn text(&self) -> Option<&str> {
        self.reading.as_ref().map(|reading| reading.text.as_str())
    }

    /// What was read, unless the image was outside the limits it is read within.
    pub(crate) fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref()
    }
}

/// The language of a text, when it is detected with confidence in letters of a script, or in any
/// script when none is given.
fn language_in_script(text: &str, script: Option<&str>) -> Option<DetectedLanguage> {
    detection::detect(text).filter(|detected| {
        detected.reliable
            && script.is_none_or(|script| {
                Script::from_full_name(detected.script)
                    .is_some_and(|letters| holds(script, letters))
            })
    })
}

/// Whether most of the characters of a text, but for whitespace, are letters.
fn mostly_letters(text: &str) -> bool {
    let (characters, letters) = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .fold((0u64, 0u64), |(characters, letters), c| {
            (characters + 1, letters + u64::from(is_letter(c)))
        });
    letters * 2 > characters
}

/// The words of `text`: the pieces between runs of whitespace. Our Java counted
/// `text.split("\\s+").length`, one for an empty text and one more for leading whitespace
/// (#117).
fn word_count(text: &str) -> usize {
    text.split(crate::java::is_regex_space)
        .filter(|piece| !piece.is_empty())
        .count()
}

/// How the background of an image is evened out before it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Background {
    /// Normalised and thresholded locally when its lighting is uneven, its faint marks whitened
    /// and thresholded once otherwise.
    Detected,
    /// Normalised and thresholded locally, as stained paper reads best.
    Normalised,
}

/// How an image was prepared to be read, and with which model.
#[derive(Debug, Clone)]
struct Prepared {
    /// The prepared image, or none when the image reads as it is.
    image: Option<Arc<Readable>>,
    /// The model to read it with: the configured one, or with the automatic language the one
    /// for its script.
    model: String,
    background: Background,
    uneven_lighting: bool,
    /// Whether its paper may be [`prepare::stained`].
    stained: bool,
    /// The script it is read in: the one detection found, the one assumed for a first reading,
    /// or none.
    script: Option<String>,
    exif_orientation: Option<Orientation>,
    /// Whether it was decoded to prepare it.
    decoded: bool,
    /// The page photographed at an angle it was made flat from, when it was.
    flattening: Option<Quad>,
    unwarped: bool,
    inverted: bool,
    /// How many regions of light text on a dark ground within it were inverted.
    inverted_regions: usize,
    despeckled: bool,
    quarter_turns: u8,
    skew_degrees: f64,
    scale: f64,
}

impl Prepared {
    /// The image, read as it is.
    fn unprepared(script: Option<String>, model: String) -> Self {
        Self {
            image: None,
            model,
            background: Background::Detected,
            uneven_lighting: false,
            stained: false,
            script,
            exif_orientation: None,
            decoded: false,
            flattening: None,
            unwarped: false,
            inverted: false,
            inverted_regions: 0,
            despeckled: false,
            quarter_turns: 0,
            skew_degrees: 0.0,
            scale: 1.0,
        }
    }

    /// Where an area of the image read, of `extent`, lies on `image` as it was decoded: through
    /// each step of preparing it undone, in turn from the last, by the edges of its pixels, the
    /// area bounding its corners so placed, within the image. A page UVDoc flattened, whose
    /// mapping the model keeps to itself, is taken as the page it flattened stretched to its size.
    fn placement(&self, image: &Image<'_>, extent: (u32, u32)) -> impl Fn(Area) -> Area {
        let decoded = image.bitmap.dimensions();
        let swapped = |(width, height): (u32, u32), swaps: bool| match swaps {
            true => (height, width),
            false => (width, height),
        };
        let (exif, flattening) = (self.exif_orientation, self.flattening);
        let oriented = swapped(decoded, exif.is_some_and(Orientation::swaps_sides));
        let upright = flattening.map_or(oriented, |page| page.dimensions());
        let turn = Orientation::clockwise(self.quarter_turns);
        let turned = swapped(upright, turn.is_some_and(Orientation::swaps_sides));
        let (rotated, unrotation) = match self.skew_degrees != 0.0 {
            true => {
                let (size, (_, inverse)) = bitmap::rotation(turned, self.skew_degrees);
                (size, Some(inverse))
            }
            false => (turned, None),
        };
        let scaled = match self.scale != 1.0 {
            true => scaled_dimensions(rotated, self.scale),
            false => rotated,
        };
        let ratio = |to: u32, from: u32| f64::from(to) / f64::from(from.max(1));
        let unstretch = (ratio(scaled.0, extent.0), ratio(scaled.1, extent.1));
        let unscale = (ratio(rotated.0, scaled.0), ratio(rotated.1, scaled.1));
        let source = move |x: f64, y: f64| {
            let (x, y) = (x * unstretch.0 * unscale.0, y * unstretch.1 * unscale.1);
            let (x, y) = unrotation.map_or((x, y), |inverse| inverse.apply(x, y));
            let (x, y) = turn.map_or((x, y), |turn| turn.source_point((x, y), upright));
            let (x, y) = flattening.map_or((x, y), |page| page.source_point(x, y));
            exif.map_or((x, y), |exif| exif.source_point((x, y), decoded))
        };
        move |area: Area| {
            let corners = [
                (area.left, area.top),
                (area.right, area.top),
                (area.left, area.bottom),
                (area.right, area.bottom),
            ]
            .map(|(x, y)| source(f64::from(x), f64::from(y)));
            let within = |value: f64, side: u32| value.clamp(0.0, f64::from(side)) as i32;
            let (xs, ys) = (corners.map(|(x, _)| x), corners.map(|(_, y)| y));
            let least = |values: [f64; 4]| values.into_iter().fold(f64::MAX, f64::min);
            let most = |values: [f64; 4]| values.into_iter().fold(f64::MIN, f64::max);
            Area {
                left: within(least(xs).floor(), decoded.0),
                top: within(least(ys).floor(), decoded.1),
                right: within(most(xs).ceil(), decoded.0),
                bottom: within(most(ys).ceil(), decoded.1),
            }
        }
    }

    /// This preparation, to read in another script with another model.
    fn read_in(&self, script: Option<String>, model: String) -> Self {
        Self {
            script,
            model,
            ..self.clone()
        }
    }

    fn thresholding(&self) -> Thresholding {
        if self.uneven_lighting {
            Thresholding::Sauvola
        } else {
            Thresholding::Otsu
        }
    }
}

/// An image prepared to read, at its pixels to the inch, with what is found in those pixels once:
/// their encoding as a PNG, what orientation and script detection finds in them, the layouts
/// tesseract finds in them, the text lines PP-OCRv5 finds in them, and its [`sample_strip`].
#[derive(Debug)]
struct Readable {
    bitmap: Bitmap,
    density: Option<Density>,
    png: OnceLock<Vec<u8>>,
    detection: OnceLock<Detection>,
    layouts: Layouts,
    lines: OnceLock<Lines>,
    sample: OnceLock<Option<Range<usize>>>,
}

impl Readable {
    fn of(bitmap: Bitmap, density: Option<Density>) -> Self {
        Self {
            bitmap,
            density,
            png: OnceLock::new(),
            detection: OnceLock::new(),
            layouts: Layouts::default(),
            lines: OnceLock::new(),
            sample: OnceLock::new(),
        }
    }
}

/// An image turned upright by its EXIF orientation and, when photographed at an angle, made
/// flat: the first steps of preparing it, which come before orientation detection. It keeps the
/// steps of preparing it that do not depend on the script it is read in, once made for a turn.
struct Oriented {
    image: Upright,
    exif_orientation: Option<Orientation>,
    flattening: Option<Quad>,
    unscaled: [[OnceCell<Unscaled>; 2]; 4],
}

/// The image as preparing it starts.
enum Upright {
    /// It is not prepared, but read as it is.
    Unprepared,
    /// It is upright as it is.
    AsItIs,
    /// It was turned or made flat into this.
    Made(Arc<Bitmap>),
}

impl Oriented {
    fn of(image: &Image<'_>) -> Self {
        if !image.preparable {
            return Self {
                image: Upright::Unprepared,
                exif_orientation: None,
                flattening: None,
                unscaled: Default::default(),
            };
        }
        let upright = image
            .orientation
            .map(|orientation| image.bitmap.oriented(orientation));
        let (flat, flattening) = match flatten(upright.as_ref().unwrap_or(image.bitmap)) {
            Some((flat, page)) => (Some(Bitmap::Gray(flat)), Some(page)),
            None => (None, None),
        };
        Self {
            exif_orientation: upright.as_ref().and(image.orientation),
            flattening,
            image: flat
                .or(upright)
                .map_or(Upright::AsItIs, |made| Upright::Made(Arc::new(made))),
            unscaled: Default::default(),
        }
    }
}

/// An upright image turned by the quarter turns detection found, its light text on a dark
/// ground inverted, its specks cleared, its regions of light text on a dark ground inverted, its
/// background normalised when the lighting is uneven and its faint marks whitened otherwise, and
/// its skew corrected: prepared up to scaling it, which depends on the script it is read in. The
/// regions are inverted before the lighting is judged, since a dark ground reads as shadow and
/// normalising it away takes its text with it.
struct Unscaled {
    image: Arc<Readable>,
    inverted: bool,
    inverted_regions: usize,
    despeckled: bool,
    uneven_lighting: bool,
    stained: bool,
    skew_degrees: f64,
}

impl Unscaled {
    fn of(
        upright: &Bitmap,
        quarter_turns: u8,
        density: Option<Density>,
        background: Background,
    ) -> Self {
        let turned = upright.turned_clockwise(quarter_turns);
        let turned = turned.as_ref().unwrap_or(upright);
        let analysis = prepare::analysis(turned);
        let inverted = prepare::inverted(&analysis);
        let mut gray = turned.gray();
        if inverted {
            gray = Cow::Owned(prepare::invert(gray.into_owned()));
        }
        let despeckled = prepare::speckled(&gray);
        if despeckled {
            gray = Cow::Owned(prepare::despeckle(&gray));
        }
        let (analysis, gray) = if inverted || despeckled {
            let made = Bitmap::Gray(gray.into_owned());
            (prepare::analysis(&made), Cow::Owned(made.into_gray()))
        } else {
            (analysis, gray)
        };
        let reversed = prepare::reversed_regions(&analysis);
        let (analysis, uneven_lighting, gray) = if !reversed.is_empty() {
            let made = Bitmap::Gray(prepare::invert_regions(
                gray.into_owned(),
                &analysis,
                &reversed,
            ));
            let analysis = prepare::analysis(&made);
            let uneven_lighting = prepare::uneven_lighting(&made, &analysis);
            (analysis, uneven_lighting, Cow::Owned(made.into_gray()))
        } else if inverted || despeckled {
            let made = Bitmap::Gray(gray.into_owned());
            let uneven_lighting = prepare::uneven_lighting(&made, &analysis);
            (analysis, uneven_lighting, Cow::Owned(made.into_gray()))
        } else {
            let uneven_lighting = prepare::uneven_lighting(turned, &analysis);
            (analysis, uneven_lighting, gray)
        };
        let stained = !uneven_lighting && prepare::stained(&analysis);
        let uneven_lighting = uneven_lighting || background == Background::Normalised;
        let evened = Bitmap::Gray(if uneven_lighting {
            prepare::normalise_background(gray.into_owned())
        } else {
            prepare::whiten_faint_marks(&analysis, gray.into_owned())
        });
        let analysis = prepare::analysis(&evened);
        let skew_degrees = prepare::skew_degrees(&analysis);
        let image = if skew_degrees != 0.0 {
            evened.rotated(skew_degrees)
        } else {
            evened
        };
        Self {
            image: Arc::new(Readable::of(image, density)),
            inverted,
            inverted_regions: reversed.len(),
            despeckled,
            uneven_lighting,
            stained,
            skew_degrees,
        }
    }
}

/// Reads images with a tesseract, as the settings of an extraction say.
pub struct Recognizer<'t> {
    tesseract: &'t Tesseract,
    settings: &'t OcrSettings,
}

impl<'t> Recognizer<'t> {
    pub fn new(tesseract: &'t Tesseract, settings: &'t OcrSettings) -> Self {
        Self {
            tesseract,
            settings,
        }
    }

    /// Prepares an image and reads it: what is read, how, and the script and model the
    /// extraction learns from it, if any. The image is first read as it is, upright text with
    /// the automatic language in the script and model assumed, or in the configured language
    /// otherwise. Only when tesseract is neither confident of that reading nor reads it as text
    /// in a language does its orientation and script detection run; the image is then turned by
    /// the quarter turns it finds and, with the automatic language, read with a model for the
    /// script it finds, unless that would read it as before. When no reading of an image with at
    /// least [`MIN_WORDS_TO_RETRY`] words is confident, the scripts detection overlooks are tried
    /// as well, and the most confident reading is kept; then, with the automatic language, when
    /// none is confident or in a language and the image's text lines run down it, it is read with
    /// PP-OCRv5 column by column, and the more confident reading kept. With the automatic
    /// language, the image is then read with the model of the language detected in the best
    /// reading, unless it was, and the more confident reading kept. A reading that is noise has
    /// its text dropped; in any other, long s read as f is restored by the dictionary of the
    /// language detected in it, or else of its model. Without a reading when the image is outside
    /// the configured limits.
    ///
    /// `assumed` is the script and model to read it in first with the automatic language: the
    /// ones an earlier image of this extraction settled on, or none for Latin, the most common
    /// kind, with its model. The image settles on the model of the language detected in it when
    /// one is installed, whichever reading is kept, so that the next images, read first with
    /// that model, need no second reading; else on the script and model of the reading kept.
    ///
    /// The images prepared to read it are freed once it is read: what was read keeps none. It is
    /// read once a slot of the process's readings is free, or on the one this thread holds.
    pub fn recognize(
        &self,
        image: &Image<'_>,
        assumed: Option<&OcrLanguage>,
    ) -> Result<Recognized, OcrError> {
        let _slot = slots::slot();
        let Recognized { read, language } = self.recognize_preparing(image, assumed)?;
        Ok(Recognized {
            read: read.placed_on(image),
            language,
        })
    }

    /// [`Recognizer::recognize`], the reading kept with the image it was prepared into.
    fn recognize_preparing(
        &self,
        image: &Image<'_>,
        assumed: Option<&OcrLanguage>,
    ) -> Result<Recognized, OcrError> {
        let auto = self.settings.auto();
        let oriented = Oriented::of(image);
        let first = self.first_preparation(image, &oriented, assumed)?;
        if image.file_size > MAX_FILE_SIZE {
            return Ok(Recognized {
                read: Attempt {
                    prepared: first,
                    reading: None,
                    noise: false,
                    recognizer: None,
                    block_languages: Vec::new(),
                },
                language: None,
            });
        }
        let seeded = match (auto, assumed) {
            (true, None) => self.in_language_of_strip(&first)?,
            _ => None,
        };
        let (optimistic, unconfident_seeded) = self.read_first(image, first, seeded)?;
        let optimistic = self.on_stained_paper(optimistic, image, &oriented)?;
        let best = match optimistic.confident() || optimistic.in_a_language() {
            true => optimistic,
            false => self.read_vertical(self.read_detected(optimistic, image, &oriented)?)?,
        };
        let InDetectedLanguage {
            read: best,
            language: detected,
            blackletter,
        } = match auto {
            true => {
                self.read_in_detected_language(best, unconfident_seeded.as_ref(), image, &oriented)?
            }
            false => InDetectedLanguage::kept(best, None),
        };
        let best = self.in_one_column_if_hangul(best, image)?.without_noise();
        let language = match best.noise {
            true => None,
            false => detected.or_else(|| best.language()),
        };
        let dictionary = language
            .as_ref()
            .map_or(&best.prepared.model, |language| &language.model)
            .clone();
        let best = self.in_scripts_of_blocks(best)?;
        let best = self.in_blackletter(best, image, &dictionary, blackletter)?;
        let best = self.read_again(best, image, &dictionary)?;
        Ok(Recognized {
            read: best,
            language,
        })
    }

    pub fn assumed(&self, hint: LanguageHint) -> Result<Option<OcrLanguage>, OcrError> {
        match self.settings.auto() {
            true => self.installed_language_model(hint.code, hint.script),
            false => Ok(None),
        }
    }

    fn installed_language_model(
        &self,
        code: &str,
        script: &str,
    ) -> Result<Option<OcrLanguage>, OcrError> {
        let installed = self.tesseract.languages()?;
        Ok(
            language_model(&installed, code, script).map(|model| OcrLanguage {
                script: script.to_owned(),
                model: model.to_owned(),
            }),
        )
    }

    fn first_preparation(
        &self,
        image: &Image<'_>,
        oriented: &Oriented,
        assumed: Option<&OcrLanguage>,
    ) -> Result<Prepared, OcrError> {
        let first_language = match (self.settings.auto(), assumed) {
            (false, _) => None,
            (true, Some(assumed)) => Some(assumed.clone()),
            (true, None) => Some(OcrLanguage {
                script: ASSUMED_SCRIPT.to_owned(),
                model: self.model(Some(ASSUMED_SCRIPT))?,
            }),
        };
        Ok(match first_language {
            Some(OcrLanguage { script, model }) => finish(
                image,
                oriented,
                Some(script),
                model,
                0,
                Background::Detected,
            ),
            None => finish(
                image,
                oriented,
                None,
                self.model(None)?,
                0,
                Background::Detected,
            ),
        })
    }

    fn read_first(
        &self,
        image: &Image<'_>,
        first: Prepared,
        seeded: Option<Prepared>,
    ) -> Result<(Attempt, Option<Attempt>), OcrError> {
        let Some(seeded) = seeded else {
            return Ok((
                Attempt::read(first.clone(), self.read(image, &first)?),
                None,
            ));
        };
        let seeded = Attempt::read(seeded.clone(), self.read(image, &seeded)?);
        if seeded.confident() {
            return Ok((seeded, None));
        }
        let unseeded = Attempt::read(first.clone(), self.read(image, &first)?);
        Ok((unseeded.or(seeded.clone()), Some(seeded)))
    }

    /// Reads a page whose paper may be [`prepare::stained`], and whose first reading, made with
    /// its faint marks whitened and thresholded once, is neither confident nor text in a
    /// language, again with its background normalised and thresholded locally, when its
    /// [`sample_strip`] reads at least [`MIN_EVENED_GAIN`] more confidently so than the page did:
    /// the more confident reading.
    fn on_stained_paper(
        &self,
        read: Attempt,
        image: &Image<'_>,
        oriented: &Oriented,
    ) -> Result<Attempt, OcrError> {
        if !read.prepared.stained || read.confident() || read.in_a_language() {
            return Ok(read);
        }
        let prepared = &read.prepared;
        let evened = finish(
            image,
            oriented,
            prepared.script.clone(),
            prepared.model.clone(),
            prepared.quarter_turns,
            Background::Normalised,
        );
        let Some(sample) = self.read_sample(&evened)? else {
            return Ok(read);
        };
        if sample.confidence < read.confidence() + MIN_EVENED_GAIN {
            return Ok(read);
        }
        let reading = self.read(image, &evened)?;
        Ok(read.or(Attempt::read(evened, reading)))
    }

    fn in_language_of_strip(&self, first: &Prepared) -> Result<Option<Prepared>, OcrError> {
        let Some(language) = self.language_of_strip(first)? else {
            return Ok(None);
        };
        Ok((language.model != first.model)
            .then(|| first.read_in(Some(language.script), language.model)))
    }

    fn language_of_strip(&self, first: &Prepared) -> Result<Option<OcrLanguage>, OcrError> {
        let Some(reading) = self.read_strip(first, |_, image| {
            language_strip(&prepare::ink_per_row(image))
        })?
        else {
            return Ok(None);
        };
        let read = Attempt::read(first.clone(), reading);
        match read.in_a_language() {
            true => self.model_of_detected_language(&read),
            false => Ok(None),
        }
    }

    /// Reads the rows `strip` cuts from an image as it was prepared, when it is prepared into
    /// grey levels and `strip` cuts some.
    fn read_strip(
        &self,
        prepared: &Prepared,
        strip: impl FnOnce(&Readable, &GrayImage) -> Option<Range<usize>>,
    ) -> Result<Option<Reading>, OcrError> {
        let Some(made) = prepared.image.as_deref() else {
            return Ok(None);
        };
        let Bitmap::Gray(image) = &made.bitmap else {
            return Ok(None);
        };
        let Some(rows) = strip(made, image) else {
            return Ok(None);
        };
        self.read_pixels(gray_rows(image, rows), made.density, None, prepared)
            .map(Some)
    }

    /// Whether an image prepared to read in an overlooked script may read more confidently whole
    /// than the best reading so far: whether its [`sample_strip`] reads more confidently than that
    /// reading, or it has none.
    fn may_read_better(&self, prepared: &Prepared, best: &Attempt) -> Result<bool, OcrError> {
        let sample = self.read_sample(prepared)?;
        Ok(sample.is_none_or(|sample| sample.confidence > best.confidence()))
    }

    /// Reads the [`sample_strip`] of an image as it was prepared, when it has one.
    fn read_sample(&self, prepared: &Prepared) -> Result<Option<Reading>, OcrError> {
        self.read_strip(prepared, |made, image| {
            made.sample
                .get_or_init(|| sample_strip(&prepare::ink_per_row(image)))
                .clone()
        })
    }

    fn model_of_detected_language(&self, read: &Attempt) -> Result<Option<OcrLanguage>, OcrError> {
        let Some(script) = read.prepared.script.as_deref() else {
            return Ok(None);
        };
        let Some(detected) = read.language_in_its_script() else {
            return Ok(None);
        };
        self.installed_language_model(detected.code, script)
    }

    /// Runs orientation and script detection on an image tesseract did not read confidently
    /// first, and reads it turned upright by the quarter turns it finds and, with the automatic
    /// language, with a model for the script it finds, then in the scripts detection overlooks
    /// when no reading of plenty of words is confident: the most confident reading.
    fn read_detected(
        &self,
        optimistic: Attempt,
        image: &Image<'_>,
        oriented: &Oriented,
    ) -> Result<Attempt, OcrError> {
        let auto = self.settings.auto();
        let first = optimistic.prepared.clone();
        let detected = self.detect(image, &first)?;
        let reported = detected.script;
        let script = reported.as_ref().filter(|_| auto).map(|reported| {
            REPORTED_FOR
                .iter()
                .find(|(name, _)| name == reported)
                .map_or_else(|| reported.clone(), |(_, read)| (*read).to_owned())
        });
        let model = self.model(script.as_deref())?;
        let mut best = optimistic;
        let mut fallback = first.clone();
        if detected.clockwise_quarter_turns != 0 || model != first.model {
            fallback = prepare_again(
                &first,
                image,
                oriented,
                script,
                model,
                detected.clockwise_quarter_turns,
            );
            let reading = self.read(image, &fallback)?;
            best = best.or(Attempt::read(fallback.clone(), reading));
        }
        if !auto || best.confident() || best.words() < MIN_WORDS_TO_RETRY {
            return Ok(best);
        }
        let tried: Vec<&str> = [&first, &fallback]
            .into_iter()
            .filter(|read| read.quarter_turns == 0)
            .filter_map(|read| read.script.as_deref())
            .collect();
        let scripts = overlooked(reported.as_deref(), &tried);
        self.read_overlooked(best, &scripts, image, oriented)
    }

    /// Reads a page whose text lines run down it, as Chinese and Japanese set vertically do, with
    /// PP-OCRv5's recognizer of those scripts, when tesseract, which reads text lines across a
    /// page, read it neither confidently nor in a language: the more confident reading, in the
    /// script of what PP-OCRv5 read and with its model.
    fn read_vertical(&self, best: Attempt) -> Result<Attempt, OcrError> {
        if !self.settings.auto() || best.confident() || best.in_a_language() {
            return Ok(best);
        }
        let Some(made) = best.prepared.image.as_deref() else {
            return Ok(best);
        };
        let lines = self.lines(made)?;
        if !lines.vertical() {
            return Ok(best);
        }
        let reading = ppocr()
            .read(&made.bitmap.gray(), LineModel::VERTICAL, lines, &[])?
            .reading();
        let script = vertical_script(&reading.text);
        let vertical = Attempt {
            prepared: best
                .prepared
                .read_in(Some(script.to_owned()), self.model(Some(script))?),
            reading: Some(corrected_reading(reading)),
            noise: false,
            recognizer: Some(LineModel::VERTICAL.name()),
            block_languages: Vec::new(),
        };
        Ok(best.or(vertical))
    }

    /// The text lines PP-OCRv5 finds in a prepared image, found once for each.
    fn lines<'r>(&self, made: &'r Readable) -> Result<&'r Lines, OcrError> {
        if let Some(lines) = made.lines.get() {
            return Ok(lines);
        }
        let lines = ppocr().lines(&made.bitmap.gray())?;
        Ok(made.lines.get_or_init(|| lines))
    }

    /// Reads an image again with the installed model of the language detected with confidence
    /// in its best reading so far, in the script it was read in, unless it was read with that
    /// model: the more confident reading, and that script and model, when such a model is
    /// installed. A page whose best reading shows the long s of blackletter, by that language's
    /// dictionary, is first read in blackletter, as [`Recognizer::blackletter_reading`] reads it,
    /// and that reading is kept in place of reading the page again when it reads more lexically
    /// than the best reading with the long s restored; else it is handed on, for
    /// [`Recognizer::in_blackletter`] to weigh without reading the page in blackletter again.
    fn read_in_detected_language(
        &self,
        best: Attempt,
        read_before: Option<&Attempt>,
        image: &Image<'_>,
        oriented: &Oriented,
    ) -> Result<InDetectedLanguage, OcrError> {
        let Some(language) = self.model_of_detected_language(&best)? else {
            return Ok(InDetectedLanguage::kept(best, None));
        };
        if language.model == best.prepared.model {
            return Ok(InDetectedLanguage::kept(best, Some(language)));
        }
        if let Some(read_before) = read_before.filter(|read_before| {
            read_before.prepared.model == language.model
                && read_before.prepared.quarter_turns == best.prepared.quarter_turns
        }) {
            return Ok(InDetectedLanguage::kept(
                best.or(read_before.clone()),
                Some(language),
            ));
        }
        let restored = self.with_long_s(best.clone(), &language.model)?;
        let blackletter = match restored.text() == best.text() {
            true => None,
            false => self.blackletter_reading(&best, image)?,
        };
        if let Some(blackletter) = blackletter.as_ref() {
            let kept = self.tesseract.with_dictionary(&language.model, |is_word| {
                reads_more_lexically(&restored, blackletter, is_word)
            })?;
            if kept {
                return Ok(InDetectedLanguage::kept(
                    blackletter.clone(),
                    Some(language),
                ));
            }
        }
        let retried = prepare_again(
            &best.prepared,
            image,
            oriented,
            Some(language.script.clone()),
            language.model.clone(),
            best.prepared.quarter_turns,
        );
        let reading = self.read(image, &retried)?;
        Ok(InDetectedLanguage {
            read: best.or(Attempt::read(retried, reading)),
            language: Some(language),
            blackletter,
        })
    }

    /// Reads an image in the given scripts in turn, until one reads it confidently, passing over
    /// each script whose [`sample_strip`] reads less confidently than the best reading so far and
    /// each reading whose letters are mostly in another script: the best reading, whose script
    /// the rest of the extraction then assumes. The engines of the scripts tried whose reading
    /// was not kept are freed, so that what they hold is not held while the page is read on.
    fn read_overlooked(
        &self,
        best: Attempt,
        scripts: &[String],
        image: &Image<'_>,
        oriented: &Oriented,
    ) -> Result<Attempt, OcrError> {
        let installed = self.tesseract.languages()?;
        let mut prepared = best.prepared.clone();
        let mut overlooked = best;
        let mut tried = Vec::with_capacity(scripts.len());
        for script in scripts {
            let Some(model) = installed_language(&installed, script) else {
                continue;
            };
            if overlooked.confident() {
                continue;
            }
            tried.push(model.clone());
            prepared = prepare_again(&prepared, image, oriented, Some(script.clone()), model, 0);
            if !self.may_read_better(&prepared, &overlooked)? {
                continue;
            }
            let reading = self.read(image, &prepared)?;
            if written_in(&reading.text, script) {
                overlooked = overlooked.or(Attempt::read(prepared.clone(), reading));
            }
        }
        self.tesseract.forget(
            tried
                .iter()
                .map(String::as_str)
                .filter(|model| *model != overlooked.prepared.model),
        );
        Ok(overlooked)
    }

    /// Reads again, each with a model for its own script, the runs of lines in other scripts in
    /// the blocks of a page read with the automatic language but not confidently: each block whose
    /// text is not text in a language in the page's script is read again in its scripts, as
    /// [`Recognizer::read_block_in_its_scripts`] reads it, and what it reads replaces the
    /// block's text, unless it falls short of the confidence of the blocks that are by less than
    /// [`MIN_FOREIGN_SHORTFALL`]. A page read confidently, or whose blocks all read as text in its
    /// language, has no block detected again.
    fn in_scripts_of_blocks(&self, read: Attempt) -> Result<Attempt, OcrError> {
        if !self.settings.auto() || read.noise || read.recognizer.is_some() {
            return Ok(read);
        }
        let (Some(page_script), Some(made), Some(reading)) = (
            read.prepared.script.as_deref(),
            read.prepared.image.as_deref(),
            read.reading.as_ref(),
        ) else {
            return Ok(read);
        };
        let Bitmap::Gray(page) = &made.bitmap else {
            return Ok(read);
        };
        if read.confident() {
            return Ok(read);
        }
        let in_language: Vec<bool> = reading
            .blocks
            .iter()
            .map(|block| language_in_script(&block.text, Some(page_script)).is_some())
            .collect();
        let ceiling = foreign_confidence_ceiling(&reading.blocks, &in_language);
        let mut reread: Vec<Option<RereadBlock>> = Vec::with_capacity(reading.blocks.len());
        for (block, &in_language) in reading.blocks.iter().zip(&in_language) {
            let foreign = !in_language && ceiling.is_none_or(|most| block.confidence <= most);
            reread.push(match foreign {
                true => self.read_block_in_its_scripts(&read.prepared, page, made, block)?,
                false => None,
            });
        }
        if reread.iter().all(Option::is_none) {
            return Ok(read);
        }
        Ok(with_blocks_reread(read, reread))
    }

    /// The runs of lines of a block read each with the model for its script: when orientation and
    /// script detection finds in the block's first [`HEAD_LINES`] lines a script that shares no
    /// letters with the page's, and they read as text in a language in it, each of the block's
    /// lines has its script detected, a line detection cannot judge taking the script that reads
    /// it most confidently in that script's letters among the one detection finds in the lines it
    /// cannot judge about it, taken together, and those of the nearest lines above and below it
    /// that it judges, and each run of lines in one
    /// script is read with its model. A run in another script that does not read as text in a
    /// language in it is read with the page's model. None when no run in another script reads as
    /// text in a language in it, or detection finds none.
    fn read_block_in_its_scripts(
        &self,
        prepared: &Prepared,
        page: &GrayImage,
        made: &Readable,
        block: &Block,
    ) -> Result<Option<RereadBlock>, OcrError> {
        let Some(page_script) = prepared.script.as_deref() else {
            return Ok(None);
        };
        let Some((crop, origin)) = cropped(page, block.area) else {
            return Ok(None);
        };
        let installed = self.tesseract.languages()?;
        let readable = |script: &str| {
            kin(page_script, script) || installed_language(&installed, script).is_some()
        };
        let detect = |rows: Range<usize>| -> Result<Option<String>, OcrError> {
            let detected = self
                .tesseract
                .detect(gray_rows(&crop, rows), made.density)?;
            Ok(detected.script.filter(|script| readable(script)))
        };
        let foreign = |script: &str| !kin(page_script, script);
        let lines = inked_lines(&prepare::ink_per_row(&crop));
        let fragments = fragments(&lines);
        let Some((head, _)) = lines
            .iter()
            .zip(&fragments)
            .filter(|(_, &fragment)| !fragment)
            .nth(HEAD_LINES - 1)
        else {
            return Ok(None);
        };
        let head_end = head.end;
        let Some(script) = detect(0..head_end)?.filter(|script| foreign(script)) else {
            return Ok(None);
        };
        let Some(model) = installed_language(&installed, &script) else {
            return Ok(None);
        };
        let in_script = prepared.read_in(Some(script), model);
        let head = self.read_pixels(
            gray_rows(&crop, 0..head_end),
            made.density,
            None,
            &in_script,
        )?;
        if !Attempt::read(in_script, head).in_a_language() {
            return Ok(None);
        }
        let mut scripts = Vec::with_capacity(lines.len());
        for (line, &fragment) in lines.iter().zip(&fragments) {
            scripts.push(match fragment {
                true => None,
                false => detect(line.clone())?,
            });
        }
        let read_line_in = |rows: Range<usize>, script: &str| -> Result<Option<i32>, OcrError> {
            let (model, letters) = match kin(page_script, script) {
                true => (prepared.model.clone(), page_script),
                false => match installed_language(&installed, script) {
                    Some(model) => (model, script),
                    None => return Ok(None),
                },
            };
            let in_script = prepared.read_in(Some(script.to_owned()), model);
            let reading =
                self.read_pixels(gray_rows(&crop, rows), made.density, None, &in_script)?;
            Ok(written_in(&reading.text, letters).then_some(reading.confidence))
        };
        let mut start = 0;
        while let Some(first) =
            (start..lines.len()).find(|&i| scripts[i].is_none() && !fragments[i])
        {
            let end = (first..lines.len())
                .find(|&i| scripts[i].is_some())
                .unwrap_or(lines.len());
            let mut candidates: Vec<String> = Vec::new();
            let above = scripts[..first].iter().rev().flatten().next().cloned();
            let below = scripts[end..].iter().flatten().next().cloned();
            for script in [
                detect(lines[first].start..lines[end - 1].end)?,
                above,
                below,
            ]
            .into_iter()
            .flatten()
            {
                if !candidates.contains(&script) {
                    candidates.push(script);
                }
            }
            for line in (first..end).filter(|&i| !fragments[i]) {
                let mut best: Option<(i32, &String)> = None;
                for script in &candidates {
                    if let Some(confidence) = read_line_in(lines[line].clone(), script)? {
                        if best.is_none_or(|(most, _)| confidence > most) {
                            best = Some((confidence, script));
                        }
                    }
                }
                scripts[line] = best.map(|(_, script)| script.clone());
            }
            start = end;
        }
        let runs = runs_of_script(&lines, scripts, crop.height() as usize);
        if !runs.iter().any(|(_, script)| foreign(script)) {
            return Ok(None);
        }
        let in_page_script = |rows: Range<usize>| {
            self.read_pixels(gray_rows(&crop, rows), made.density, None, prepared)
        };
        let mut text = String::new();
        let mut paragraphs = Vec::new();
        let mut models = Vec::new();
        let mut confidence_sum = 0i64;
        let mut words = 0usize;
        for (rows, script) in runs {
            let top = origin.1 + rows.start as i32;
            let reading = match installed_language(&installed, &script).filter(|_| foreign(&script))
            {
                Some(model) => {
                    let in_script = prepared.read_in(Some(script), model.clone());
                    let reading = self.read_pixels(
                        gray_rows(&crop, rows.clone()),
                        made.density,
                        None,
                        &in_script,
                    )?;
                    let run = Attempt::read(in_script, reading);
                    match (run.in_a_language(), run.reading) {
                        (true, Some(reading)) => {
                            models.push(model);
                            reading
                        }
                        _ => in_page_script(rows)?,
                    }
                }
                None => in_page_script(rows)?,
            };
            let run_words = word_count(&reading.text);
            confidence_sum += i64::from(reading.confidence) * run_words as i64;
            words += run_words;
            text.push_str(&reading.text);
            let extent = reading.extent;
            let shifted = reading.placed(extent, |area| Area {
                left: area.left + origin.0,
                top: area.top + top,
                right: area.right + origin.0,
                bottom: area.bottom + top,
            });
            paragraphs.extend(
                shifted
                    .blocks
                    .into_iter()
                    .flat_map(|block| block.paragraphs),
            );
        }
        if models.is_empty() {
            return Ok(None);
        }
        Ok(Some(RereadBlock {
            text,
            paragraphs,
            confidence_sum,
            words,
            models,
        }))
    }

    /// The attempt with the long s restored in what it read, by the dictionary of `model`.
    fn with_long_s(&self, mut attempt: Attempt, model: &str) -> Result<Attempt, OcrError> {
        if let Some(reading) = attempt
            .reading
            .as_mut()
            .filter(|reading| reading.text.contains('f'))
        {
            self.tesseract.with_dictionary(model, |is_word| {
                let Some(text) = long_s_restored(&reading.text, is_word) else {
                    return;
                };
                reading.text = text;
                for word in reading.words_mut() {
                    word.text = every_long_s_restored(&word.text, is_word);
                }
            })?;
        }
        Ok(attempt)
    }

    /// The best reading with the long s restored by the dictionary of `dictionary`, or, when that
    /// restores some, its reading in blackletter if that reads more lexically: `blackletter`, when
    /// the page was read so before, else as [`Recognizer::blackletter_reading`] reads it. A reading
    /// with the blackletter model, which reads the long s itself, is kept as it is.
    fn in_blackletter(
        &self,
        best: Attempt,
        image: &Image<'_>,
        dictionary: &str,
        blackletter: Option<Attempt>,
    ) -> Result<Attempt, OcrError> {
        if self.blackletter_model()?.as_deref() == Some(best.prepared.model.as_str()) {
            return Ok(best);
        }
        let read_with_f = best.text().map(str::to_owned);
        let modern = self.with_long_s(best, dictionary)?;
        if modern.text() == read_with_f.as_deref() {
            return Ok(modern);
        }
        let blackletter = match blackletter {
            Some(blackletter) => blackletter,
            None => match self.blackletter_reading(&modern, image)? {
                Some(blackletter) => blackletter,
                None => return Ok(modern),
            },
        };
        self.tesseract.with_dictionary(dictionary, |is_word| {
            more_lexical(modern, blackletter, is_word)
        })
    }

    /// The reading of a page with the blackletter model, with the automatic language, when one is
    /// installed, the page was read with another and detection finds blackletter on it.
    fn blackletter_reading(
        &self,
        modern: &Attempt,
        image: &Image<'_>,
    ) -> Result<Option<Attempt>, OcrError> {
        if !self.settings.auto() {
            return Ok(None);
        }
        let Some(model) = self.blackletter_model()? else {
            return Ok(None);
        };
        if model == modern.prepared.model {
            return Ok(None);
        }
        let detected = self.detect(image, &modern.prepared)?;
        if detected.script.as_deref() != Some(BLACKLETTER_SCRIPT) {
            return Ok(None);
        }
        let prepared = modern
            .prepared
            .read_in(modern.prepared.script.clone(), model);
        let reading = self.read(image, &prepared)?;
        Ok(Some(Attempt::read(prepared, reading)))
    }

    fn read_again(
        &self,
        read: Attempt,
        image: &Image<'_>,
        dictionary: &str,
    ) -> Result<Attempt, OcrError> {
        if !self.settings.auto()
            || read.noise
            || read.recognizer.is_some()
            || !read.block_languages.is_empty()
            || read.confidence() > MAX_REREAD_CONFIDENCE
        {
            return Ok(read);
        }
        let read = self.read_unwarped(read, image)?;
        let Some(model) = read
            .prepared
            .script
            .as_deref()
            .and_then(LineModel::of_script)
        else {
            return Ok(read);
        };
        if self.blackletter_model()?.as_deref() == Some(read.prepared.model.as_str()) {
            return Ok(read);
        }
        let (Some(made), Some(reading)) = (read.prepared.image.as_deref(), read.reading.as_ref())
        else {
            return Ok(read);
        };
        if reading.text.trim().is_empty() {
            return Ok(read);
        }
        let lines = self.lines(made)?;
        let blocks: Vec<Area> = reading.blocks.iter().map(|block| block.area).collect();
        let reread = ppocr().read(&made.bitmap.gray(), model, lines, &blocks)?;
        let reread = match is_script_model(dictionary) {
            true => reread.reading(),
            false => self.tesseract.with_dictionary(dictionary, |is_word| {
                reread.reading_in(&|word| is_word(&corrected(word)))
            })?,
        };
        let again = Attempt {
            prepared: read.prepared.clone(),
            reading: Some(corrected_reading(reread)),
            noise: false,
            recognizer: Some(model.name()),
            block_languages: Vec::new(),
        };
        Ok(read.or(self.with_long_s(again, dictionary)?))
    }

    fn read_unwarped(&self, read: Attempt, image: &Image<'_>) -> Result<Attempt, OcrError> {
        let Some(made) = read.prepared.image.as_deref() else {
            return Ok(read);
        };
        if prepare::curl_degrees(&prepare::analysis(&made.bitmap)) < MIN_CURL_DEGREES {
            return Ok(read);
        }
        let unwarped = Prepared {
            image: Some(Arc::new(Readable::of(
                Bitmap::Gray(ppocr().unwarped(&made.bitmap.gray())?),
                made.density,
            ))),
            unwarped: true,
            ..read.prepared.clone()
        };
        let reading = self.read(image, &unwarped)?;
        Ok(
            match reading.confidence >= read.confidence() + MIN_UNWARPED_GAIN {
                true => Attempt::read(unwarped, reading),
                false => read,
            },
        )
    }

    fn blackletter_model(&self) -> Result<Option<String>, OcrError> {
        let installed = self.tesseract.languages()?;
        Ok(installed_language(&installed, BLACKLETTER_SCRIPT))
    }

    /// The model to read a script with: with the automatic language, the one for the script,
    /// else the configured one, which must be installed.
    fn model(&self, script: Option<&str>) -> Result<String, OcrError> {
        Ok(match &self.settings.language {
            Language::Auto => language(self.tesseract.languages()?.as_ref(), script),
            Language::Configured(language) => {
                self.tesseract.check_installed(language)?;
                language.clone()
            }
        })
    }

    /// What orientation and script detection finds in an image as it was prepared, which runs
    /// once for each prepared image.
    fn detect(&self, image: &Image<'_>, prepared: &Prepared) -> Result<Detection, OcrError> {
        let source = source_of(image, prepared);
        if let Some(detected) = source.detection.get() {
            return Ok(detected.clone());
        }
        let detected = self.tesseract.detect(source.pixels, source.density)?;
        Ok(source.detection.get_or_init(|| detected).clone())
    }

    /// Reads a page whose reading kept is tesseract's with a model of Hangul again as a single
    /// column of text lines, with the [`HANGUL_SEGMENTATION`], in its place. Readings are compared
    /// segmented alike, by column finding, which reads a page of Hangul as confidently over the
    /// words it keeps as over all of them: a page of vertical Japanese reads more confidently as
    /// a single column of Hangul than column finding reads it in Japanese.
    fn in_one_column_if_hangul(
        &self,
        read: Attempt,
        image: &Image<'_>,
    ) -> Result<Attempt, OcrError> {
        if read.recognizer.is_some()
            || read.reading.is_none()
            || !reads_hangul(&read.prepared.model)
        {
            return Ok(read);
        }
        let source = source_of(image, &read.prepared);
        source.layouts.forget();
        let reading = self.read_segmented(
            source.pixels,
            source.density,
            None,
            &read.prepared,
            HANGUL_SEGMENTATION,
        )?;
        Ok(Attempt::read(read.prepared, reading))
    }

    fn read(&self, image: &Image<'_>, prepared: &Prepared) -> Result<Reading, OcrError> {
        let source = source_of(image, prepared);
        self.read_pixels(
            source.pixels,
            source.density,
            Some(source.layouts),
            prepared,
        )
    }

    fn read_pixels(
        &self,
        pixels: Pixels<'_>,
        density: Option<Density>,
        layouts: Option<&Layouts>,
        prepared: &Prepared,
    ) -> Result<Reading, OcrError> {
        self.read_segmented(pixels, density, layouts, prepared, SEGMENTATION)
    }

    fn read_segmented(
        &self,
        pixels: Pixels<'_>,
        density: Option<Density>,
        layouts: Option<&Layouts>,
        prepared: &Prepared,
        segmentation: PageSegMode,
    ) -> Result<Reading, OcrError> {
        let reading = self.tesseract.read(
            pixels,
            density,
            layouts,
            &prepared.model,
            segmentation,
            prepared.thresholding(),
            self.settings.timeout,
        )?;
        Ok(corrected_reading(reading))
    }
}

/// A reading with its text, and each of its words alike, corrected.
fn corrected_reading(mut reading: Reading) -> Reading {
    let corrections = Corrections::of(&reading.text);
    reading.text = corrections.apply(&reading.text);
    for word in reading.words_mut() {
        word.text = corrections.apply(&word.text);
    }
    reading
}

/// The highest confidence of a block that is not text in a language at which it may be in another
/// script than its page, of the blocks of a page and whether each is text in a language in its
/// script: [`MIN_FOREIGN_SHORTFALL`] below the mean confidence of the words of those that are.
/// None when none of them has words, as on a page with nothing in its language to compare to.
fn foreign_confidence_ceiling(blocks: &[Block], in_language: &[bool]) -> Option<i32> {
    let (confidence_sum, words) = blocks
        .iter()
        .zip(in_language)
        .filter(|(_, &in_language)| in_language)
        .fold((0i64, 0i64), |(sum, words), (block, _)| {
            let block_words = word_count(&block.text) as i64;
            (
                sum + i64::from(block.confidence) * block_words,
                words + block_words,
            )
        });
    (words > 0).then(|| (confidence_sum / words) as i32 - MIN_FOREIGN_SHORTFALL)
}

/// What the runs of lines of a block read with the models of their scripts: their text, their
/// paragraphs, placed on the page, the sum of their words' confidences and the count of their
/// words, and the models of the runs in scripts other than the page's.
struct RereadBlock {
    text: String,
    paragraphs: Vec<Paragraph>,
    confidence_sum: i64,
    words: usize,
    models: Vec<String>,
}

/// A reading with the blocks read again in their scripts in place of what it read in them: its
/// text made up of its blocks' again, and its confidence the mean of its words', each word of a
/// block kept taken at the confidence of the whole reading.
fn with_blocks_reread(mut read: Attempt, reread: Vec<Option<RereadBlock>>) -> Attempt {
    let Some(reading) = read.reading.as_mut() else {
        return read;
    };
    let mut confidence_sum = 0i64;
    let mut words = 0usize;
    for (block, again) in reading.blocks.iter_mut().zip(reread) {
        match again {
            Some(again) => {
                confidence_sum += again.confidence_sum;
                words += again.words;
                for model in again.models {
                    if !read.block_languages.contains(&model) {
                        read.block_languages.push(model);
                    }
                }
                block.text = again.text;
                block.paragraphs = again.paragraphs;
            }
            None => {
                let kept = word_count(&block.text);
                confidence_sum += i64::from(reading.confidence) * kept as i64;
                words += kept;
            }
        }
    }
    reading.text = reading
        .blocks
        .iter()
        .map(|block| block.text.as_str())
        .collect();
    reading.confidence = match words {
        0 => 0,
        words => (confidence_sum / words as i64) as i32,
    };
    read.reading = read.reading.map(corrected_reading);
    read
}

/// The runs of a block's lines in one script, each the rows from midway to the line above it to
/// midway to the line below it, of the lines and the script detection found in each, as rows
/// of a block `height` rows high: a line in no script detection could judge is in the script of
/// the line above it, or of the first line below it in one. None when detection judged no line.
fn runs_of_script(
    lines: &[Range<usize>],
    scripts: Vec<Option<String>>,
    height: usize,
) -> Vec<(Range<usize>, String)> {
    let Some(first) = scripts.iter().flatten().next().cloned() else {
        return Vec::new();
    };
    let mut current = first;
    let mut runs: Vec<(Range<usize>, String)> = Vec::new();
    for (index, (line, script)) in lines.iter().zip(scripts).enumerate() {
        if let Some(script) = script {
            current = script;
        }
        let top = match index {
            0 => 0,
            _ => lines[index - 1].end.midpoint(line.start),
        };
        match runs.last_mut().filter(|(_, script)| *script == current) {
            Some((rows, _)) => rows.end = line.end,
            None => {
                if let Some((rows, _)) = runs.last_mut() {
                    rows.end = top;
                }
                runs.push((top..line.end, current.clone()));
            }
        }
    }
    if let Some((rows, _)) = runs.last_mut() {
        rows.end = height;
    }
    runs
}

/// Which of a block's lines are fragments of the lines beside them, such as the dots and marks
/// above or below Arabic or Devanagari letters that leave a row without ink between them and
/// their line: those under half as high as the block's median line.
fn fragments(lines: &[Range<usize>]) -> Vec<bool> {
    let mut heights: Vec<usize> = lines.iter().map(ExactSizeIterator::len).collect();
    heights.sort_unstable();
    let median = heights.get(heights.len() / 2).copied().unwrap_or(0);
    lines.iter().map(|line| 2 * line.len() < median).collect()
}

/// The part of an image an area covers, within the image, and where its top left corner lies on
/// the image: none when it covers none of it.
fn cropped(image: &GrayImage, area: Area) -> Option<(GrayImage, (i32, i32))> {
    let left = area.left.clamp(0, image.width() as i32) as u32;
    let top = area.top.clamp(0, image.height() as i32) as u32;
    let right = area.right.clamp(0, image.width() as i32) as u32;
    let bottom = area.bottom.clamp(0, image.height() as i32) as u32;
    (left < right && top < bottom).then(|| {
        (
            image::imageops::crop_imm(image, left, top, right - left, bottom - top).to_image(),
            (left as i32, top as i32),
        )
    })
}

/// The pixels of some rows of a grey image, as tesseract reads them.
fn gray_rows(image: &GrayImage, rows: Range<usize>) -> Pixels<'_> {
    let width = image.width() as usize;
    Pixels::Gray {
        data: &image.as_raw()[rows.start * width..rows.end * width],
        width: image.width(),
        height: rows.len() as u32,
    }
}

/// What tesseract reads of an image as it was prepared: its pixels, their pixels to the inch,
/// and where what orientation and script detection and tesseract's layout analysis find in those
/// pixels is kept.
struct Source<'a> {
    pixels: Pixels<'a>,
    density: Option<Density>,
    detection: &'a OnceLock<Detection>,
    layouts: &'a Layouts,
}

/// The image as tesseract reads it: prepared, or else its file, as Java hands tesseract the
/// file of an image it does not decode for it, or else its pixels.
fn source_of<'a>(image: &'a Image<'a>, prepared: &'a Prepared) -> Source<'a> {
    if let Some(made) = &prepared.image {
        return Source {
            pixels: made.bitmap.pixels(&made.png),
            density: made.density,
            detection: &made.detection,
            layouts: &made.layouts,
        };
    }
    let pixels = match image.file {
        Some(file) => {
            let (width, height) = image.bitmap.dimensions();
            Pixels::Encoded {
                data: file.into(),
                width,
                height,
            }
        }
        None => image.bitmap.pixels(&image.png),
    };
    Source {
        pixels,
        density: image.density,
        detection: &image.detection,
        layouts: &image.layouts,
    }
}

fn more_lexical(read: Attempt, replacement: Attempt, is_word: &dyn Fn(&str) -> bool) -> Attempt {
    match reads_more_lexically(&read, &replacement, is_word) {
        true => replacement,
        false => read,
    }
}

/// Whether `replacement` reads more lexically than `read`, by the dictionary `is_word` asks.
fn reads_more_lexically(
    read: &Attempt,
    replacement: &Attempt,
    is_word: &dyn Fn(&str) -> bool,
) -> bool {
    let lexicality_of = |attempt: &Attempt| lexicality(attempt.text().unwrap_or_default(), is_word);
    lexicality_of(replacement) > lexicality_of(read)
}

/// The scripts to try when no reading is confident: the one detection reported, when another
/// was read in its place, then those detection overlooks, except the scripts already read
/// upright.
fn overlooked(reported: Option<&str>, tried: &[&str]) -> Vec<String> {
    let mut scripts: Vec<String> = Vec::new();
    for script in reported.into_iter().chain(OVERLOOKED_SCRIPTS) {
        if !tried.contains(&script) && !scripts.iter().any(|known| known == script) {
            scripts.push(script.to_owned());
        }
    }
    scripts
}

/// The rows about the middle of a page holding [`LANGUAGE_STRIP_LINES`] of its lines, cut midway
/// between lines, of the ink in each of its rows: none when it has fewer lines, or the strip
/// would be over half the page.
fn language_strip(ink: &[usize]) -> Option<Range<usize>> {
    strip_of_lines(&inked_lines(ink), ink.len())
}

/// The rows of a page read in an overlooked script before all of it is, of the ink in each of its
/// rows: its [`language_strip`]; or, when its lines run together into a run of ink over half its
/// height, as a frame, a tear or text set in columns down the page makes them, the
/// [`SAMPLE_FIFTHS`] of its height, each edge moved to the row with the least ink near it. None
/// when it has too few lines to cut a strip of, as a page that costs little to read whole.
fn sample_strip(ink: &[usize]) -> Option<Range<usize>> {
    let height = ink.len();
    let lines = inked_lines(ink);
    if let Some(strip) = strip_of_lines(&lines, height) {
        return Some(strip);
    }
    if !lines.iter().any(|line| 2 * line.len() > height) {
        return None;
    }
    let slack = height / SAMPLE_EDGE_SHARE;
    let lightest_near = |at: usize| {
        (at.saturating_sub(slack)..=(at + slack).min(height - 1))
            .min_by_key(|&row| (ink[row], row.abs_diff(at)))
            .unwrap_or(at)
    };
    let strip = lightest_near(height * SAMPLE_FIFTHS.start / 5)
        ..lightest_near(height * SAMPLE_FIFTHS.end / 5);
    (!strip.is_empty()).then_some(strip)
}

/// The lines of a page, of the ink in each of its rows: its runs of inked rows.
fn inked_lines(ink: &[usize]) -> Vec<Range<usize>> {
    prepare::runs_of_inked_rows(ink.iter().map(|&pixels| pixels > 0))
}

/// The [`language_strip`] of a page `height` rows high with these lines.
fn strip_of_lines(lines: &[Range<usize>], height: usize) -> Option<Range<usize>> {
    if lines.len() < LANGUAGE_STRIP_LINES {
        return None;
    }
    let first = (lines.len() - LANGUAGE_STRIP_LINES) / 2;
    let last = first + LANGUAGE_STRIP_LINES - 1;
    let top = match first.checked_sub(1) {
        Some(above) => lines[above].end.midpoint(lines[first].start),
        None => 0,
    };
    let bottom = lines
        .get(last + 1)
        .map_or(height, |below| lines[last].end.midpoint(below.start));
    (2 * (bottom - top) <= height).then_some(top..bottom)
}

fn reducible(script: Option<&str>) -> bool {
    script.is_some_and(|script| REDUCIBLE_SCRIPTS.contains(&script))
}

/// Prepares an image to read in a script with a model as [`finish`] does, reusing an earlier
/// preparation that turned it as far and reduces it as this script is reduced.
fn prepare_again(
    earlier: &Prepared,
    image: &Image<'_>,
    oriented: &Oriented,
    script: Option<String>,
    model: String,
    quarter_turns: u8,
) -> Prepared {
    if quarter_turns == earlier.quarter_turns
        && reducible(script.as_deref()) == reducible(earlier.script.as_deref())
    {
        return earlier.read_in(script, model);
    }
    finish(
        image,
        oriented,
        script,
        model,
        quarter_turns,
        earlier.background,
    )
}

/// Prepares an oriented image turned by the quarter turns detection found to read in a script
/// with a model: scales its text to a readable size for the script once the image is
/// [`Unscaled`], which it is once for each turn.
fn finish(
    image: &Image<'_>,
    oriented: &Oriented,
    script: Option<String>,
    model: String,
    quarter_turns: u8,
    background: Background,
) -> Prepared {
    let upright: &Bitmap = match &oriented.image {
        Upright::Unprepared => return Prepared::unprepared(script, model),
        Upright::AsItIs => image.bitmap,
        Upright::Made(upright) => upright,
    };
    let sideways = oriented
        .exif_orientation
        .is_some_and(Orientation::swaps_sides)
        != (quarter_turns % 2 == 1);
    let density = |scale| {
        image
            .density
            .map(|density| density.transformed(sideways, scale))
    };
    let unscaled = oriented.unscaled[usize::from(quarter_turns % 4)][background as usize]
        .get_or_init(|| Unscaled::of(upright, quarter_turns, density(1.0), background));
    let unscaled_bitmap = &unscaled.image.bitmap;
    let scale = prepare::scale_factor(unscaled_bitmap, MAX_PIXELS, reducible(script.as_deref()));
    let made = if scale != 1.0 {
        Arc::new(Readable::of(
            Bitmap::Gray(prepare::scale(unscaled_bitmap, scale)),
            density(scale),
        ))
    } else {
        Arc::clone(&unscaled.image)
    };
    Prepared {
        image: Some(made),
        model,
        background,
        uneven_lighting: unscaled.uneven_lighting,
        stained: unscaled.stained,
        script,
        exif_orientation: oriented.exif_orientation,
        decoded: true,
        flattening: oriented.flattening,
        unwarped: false,
        inverted: unscaled.inverted,
        inverted_regions: unscaled.inverted_regions,
        despeckled: unscaled.despeckled,
        quarter_turns,
        skew_degrees: unscaled.skew_degrees,
        scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_runs_as_the_configuration_says() {
        let timeout = |config: TesseractOcrConfig| OcrSettings::of(&config).timeout;
        assert_eq!(
            timeout(TesseractOcrConfig::new()),
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            timeout(TesseractOcrConfig::new().set_timeout_seconds(5)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            timeout(TesseractOcrConfig::new().set_timeout_seconds(0)),
            None
        );
        assert_eq!(
            timeout(TesseractOcrConfig::new().set_timeout_seconds(-1)),
            None
        );
    }

    #[test]
    fn counts_words_between_whitespace() {
        assert_eq!(word_count(""), 0);
        assert_eq!(word_count("   "), 0);
        assert_eq!(word_count("one two\n\nthree "), 3);
        assert_eq!(word_count(" one two"), 2);
    }

    fn attempt(text: &str, confidence: i32) -> Attempt {
        Attempt::read(
            Prepared::unprepared(Some("Latin".to_owned()), "script/Latin".to_owned()),
            Reading {
                text: text.to_owned(),
                confidence,
                blocks: Vec::new(),
                extent: (1, 1),
            },
        )
    }

    const SPANISH: &str = "En un lugar de la Mancha, de cuyo nombre no quiero acordarme, no ha mucho \
                           tiempo que vivia un hidalgo de los de lanza en astillero, adarga antigua, \
                           rocin flaco y galgo corredor.";

    #[test]
    fn drops_the_digits_and_marks_read_in_a_texture() {
        let texture = attempt("0 0\nرن 0\nس6 0 7 4-00\n4« ور 00 .6 5_7 7 83\nقي 70 0", 40);
        let dropped = texture.without_noise();
        assert!(dropped.noise);
        assert_eq!(dropped.text(), Some(""));
        assert!(dropped.report(None).ends_with(",\"noise\":true}"));
    }

    #[test]
    fn drops_letters_read_in_a_texture_in_no_language() {
        let texture = attempt(
            "EEE NEON EEA IERS AER TOEN ERA NEEESE RE EEL KOSEGOL JORIE",
            26,
        );
        assert!(texture.without_noise().noise);
    }

    #[test]
    fn keeps_text_in_a_language_read_with_little_confidence() {
        let kept = attempt(SPANISH, 45).without_noise();
        assert!(!kept.noise);
        assert_eq!(kept.text(), Some(SPANISH));
    }

    #[test]
    fn keeps_digits_read_with_confidence() {
        let table = "2019 2020 2021\n1 204,50 1 310,00 1 422,75\n-3,2% 8,8% 8,5%";
        let kept = attempt(table, 91).without_noise();
        assert!(!kept.noise);
        assert_eq!(kept.text(), Some(table));
        assert!(!kept.report(None).contains("noise"));
    }

    #[test]
    fn tells_text_that_is_mostly_letters() {
        assert!(mostly_letters(SPANISH));
        assert!(!mostly_letters("0 0 7 4-00 .6 5_7 رن"));
        assert!(!mostly_letters(""));
    }

    #[test]
    fn tries_the_reported_script_then_the_overlooked_ones() {
        assert_eq!(
            overlooked(Some("Georgian"), &["Latin"]),
            ["Georgian", "Armenian", "Hebrew", "Korean"]
        );
        assert_eq!(
            overlooked(None, &["Armenian"]),
            ["Georgian", "Hebrew", "Korean"]
        );
        assert_eq!(
            overlooked(Some("Cyrillic"), &["Latin"]),
            ["Cyrillic", "Armenian", "Georgian", "Hebrew", "Korean"]
        );
    }

    #[test]
    fn evens_out_the_lighting_of_a_page_in_shadow() {
        let page = prepare::tests::shadowed_page(800, 600);
        let image = Image::of(&page, None, 0, None, None);
        let oriented = Oriented {
            image: Upright::AsItIs,
            exif_orientation: None,
            flattening: None,
            unscaled: Default::default(),
        };
        let prepared = finish(
            &image,
            &oriented,
            None,
            "eng".to_owned(),
            0,
            Background::Detected,
        );
        assert!(prepared.uneven_lighting);
        assert_eq!(prepared.thresholding(), Thresholding::Sauvola);
        let made = &prepared.image.expect("a prepared image").bitmap;
        assert!(!prepare::uneven_lighting(made, &prepare::analysis(made)));
    }

    /// An image prepared as it was before the steps that do not depend on the script were kept:
    /// every step from the image the one before made, each judging it afresh.
    fn prepared_step_by_step(upright: &Bitmap, quarter_turns: u8, reduce: bool) -> Prepared {
        let mut image = upright
            .turned_clockwise(quarter_turns)
            .unwrap_or_else(|| upright.clone());
        let inverted = prepare::inverted(&prepare::analysis(&image));
        if inverted {
            image = Bitmap::Gray(prepare::invert(image.gray().into_owned()));
        }
        let despeckled = prepare::speckled(&image.gray());
        if despeckled {
            image = Bitmap::Gray(prepare::despeckle(&image.gray()));
        }
        let analysis = prepare::analysis(&image);
        let reversed = prepare::reversed_regions(&analysis);
        if !reversed.is_empty() {
            image = Bitmap::Gray(prepare::invert_regions(
                image.into_gray(),
                &analysis,
                &reversed,
            ));
        }
        let uneven_lighting = prepare::uneven_lighting(&image, &prepare::analysis(&image));
        image = Bitmap::Gray(if uneven_lighting {
            prepare::normalise_background(image.gray().into_owned())
        } else {
            prepare::whiten_faint_marks(&prepare::analysis(&image), image.gray().into_owned())
        });
        let skew_degrees = prepare::skew_degrees(&prepare::analysis(&image));
        if skew_degrees != 0.0 {
            image = image.rotated(skew_degrees);
        }
        let scale = prepare::scale_factor(&image, MAX_PIXELS, reduce);
        if scale != 1.0 {
            image = Bitmap::Gray(prepare::scale(&image, scale));
        }
        Prepared {
            image: Some(Arc::new(Readable::of(image, None))),
            uneven_lighting,
            inverted,
            inverted_regions: reversed.len(),
            despeckled,
            quarter_turns,
            skew_degrees,
            scale,
            ..Prepared::unprepared(None, String::new())
        }
    }

    #[test]
    fn prepares_each_turn_once_as_step_by_step() {
        let small_text = Bitmap::Rgb(image::RgbImage::from_fn(300, 200, |x, y| {
            let inked = y % 14 < 6 && (20..280).contains(&x) && x % 9 < 7;
            let speck = (x * 31 + y * 17) % 97 == 0;
            image::Rgb(match (inked, speck) {
                (true, _) => [20, 40, 160],
                (false, true) => [0, 0, 0],
                (false, false) => [250, 245, 230],
            })
        }));
        let negative = Bitmap::Gray(GrayImage::from_fn(240, 180, |x, y| {
            image::Luma([if y % 30 < 12 && x % 11 < 8 { 255 } else { 10 }])
        }));
        let large_text = Bitmap::Gray(lines(1000, (0..12).map(|line| 60 + line * 70)));
        let tiny = Bitmap::Gray(GrayImage::from_fn(6, 5, |x, y| {
            image::Luma([((x * 40 + y * 30) % 256) as u8])
        }));
        let pages = [
            prepare::tests::shadowed_page(400, 300),
            prepare::tests::page_with_banner(),
            small_text,
            negative,
            large_text,
            tiny,
        ];
        let readings = [
            (Some("Latin"), 0),
            (Some("Arabic"), 0),
            (None, 1),
            (Some("Latin"), 1),
            (Some("Cyrillic"), 2),
            (Some("Han"), 3),
            (Some("Greek"), 0),
            (Some("Latin"), 3),
        ];
        for page in &pages {
            let image = Image::of(page, None, 0, None, None);
            let oriented = Oriented {
                image: Upright::AsItIs,
                exif_orientation: None,
                flattening: None,
                unscaled: Default::default(),
            };
            for (script, quarter_turns) in readings {
                let prepared = finish(
                    &image,
                    &oriented,
                    script.map(str::to_owned),
                    String::new(),
                    quarter_turns,
                    Background::Detected,
                );
                let expected = prepared_step_by_step(page, quarter_turns, reducible(script));
                let gray = |prepared: &Prepared| {
                    prepared
                        .image
                        .as_deref()
                        .map(|image| image.bitmap.gray().into_owned())
                };
                let context = format!("{:?}, {script:?}, {quarter_turns}", page.dimensions());
                assert_eq!(gray(&prepared), gray(&expected), "{context}");
                assert_eq!(
                    (
                        prepared.inverted,
                        prepared.inverted_regions,
                        prepared.despeckled,
                        prepared.uneven_lighting,
                        prepared.skew_degrees,
                        prepared.scale,
                    ),
                    (
                        expected.inverted,
                        expected.inverted_regions,
                        expected.despeckled,
                        expected.uneven_lighting,
                        expected.skew_degrees,
                        expected.scale,
                    ),
                    "{context}"
                );
            }
        }
    }

    fn german(word: &str) -> bool {
        ["die", "der", "Zulassung", "Frauen", "zur", "Sitzung"].contains(&word)
    }

    #[test]
    fn keeps_the_blackletter_reading_with_more_words_of_the_language() {
        let modern = attempt("Die Zulafsung der Srauen zur Situng", 66);
        let blackletter = attempt("Die Zulassung der Frauen zur Sitzung", 80);
        assert_eq!(
            more_lexical(modern, blackletter, &german).text(),
            Some("Die Zulassung der Frauen zur Sitzung")
        );
    }

    #[test]
    fn keeps_the_reading_it_would_replace_unless_the_other_has_more_words() {
        let modern = attempt("Die Zulassung der Frauen zur Sitzung", 80);
        let blackletter = attempt("Die Zulafsung der Frauen zur Sitzung", 90);
        assert_eq!(
            more_lexical(modern.clone(), blackletter, &german).text(),
            Some("Die Zulassung der Frauen zur Sitzung")
        );
        let same = attempt("Die Zulassung der Frauen zur Sitzung", 95);
        assert_eq!(more_lexical(modern, same, &german).confidence(), 80);
    }

    fn lines(height: u32, tops: impl IntoIterator<Item = u32>) -> GrayImage {
        let mut page = GrayImage::from_pixel(400, height, image::Luma([255]));
        for top in tops {
            for y in top..top + 10 {
                for x in 20..380 {
                    page.put_pixel(x, y, image::Luma([0]));
                }
            }
        }
        page
    }

    fn ink(page: &GrayImage) -> Vec<usize> {
        prepare::ink_per_row(page)
    }

    #[test]
    fn cuts_a_strip_of_lines_about_the_middle_between_lines() {
        let page = lines(1000, (0..20).map(|line| 100 + line * 20));
        assert_eq!(language_strip(&ink(&page)), Some(235..355));
    }

    #[test]
    fn cuts_no_strip_of_a_page_of_few_lines_or_of_most_of_it() {
        assert_eq!(
            language_strip(&ink(&lines(1000, (0..5).map(|line| 100 + line * 20)))),
            None
        );
        assert_eq!(
            language_strip(&ink(&lines(400, (0..8).map(|line| 20 + line * 45)))),
            None
        );
    }

    #[test]
    fn samples_a_page_of_separate_lines_by_its_language_strip() {
        let page = lines(1000, (0..20).map(|line| 100 + line * 20));
        assert_eq!(sample_strip(&ink(&page)), Some(235..355));
    }

    #[test]
    fn samples_the_middle_of_a_framed_page_between_its_lines() {
        let mut page = lines(1000, (0..20).map(|line| 100 + line * 20));
        for y in 0..1000 {
            page.put_pixel(5, y, image::Luma([0]));
        }
        let ink = ink(&page);
        assert_eq!(language_strip(&ink), None);
        assert_eq!(sample_strip(&ink), Some(399..600));
    }

    #[test]
    fn samples_no_strip_of_a_page_of_few_lines() {
        let page = lines(1000, (0..5).map(|line| 100 + line * 20));
        assert_eq!(sample_strip(&ink(&page)), None);
    }

    fn auto_settings() -> OcrSettings {
        OcrSettings::of(&TesseractOcrConfig::new().set_language(TesseractOcrConfig::AUTO_LANGUAGE))
    }

    fn scan(name: &str) -> Bitmap {
        Bitmap::Gray(
            image::open(format!("../quality/corpus/{name}"))
                .unwrap()
                .to_luma8(),
        )
    }

    fn first_model(name: &str, assumed: Option<&OcrLanguage>) -> String {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let recognizer = Recognizer::new(tesseract, &settings);
        let bitmap = scan(name);
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        let oriented = Oriented::of(&image);
        let first = recognizer
            .first_preparation(&image, &oriented, assumed)
            .unwrap();
        match assumed {
            Some(_) => first.model,
            None => recognizer
                .in_language_of_strip(&first)
                .unwrap()
                .map_or(first.model, |seeded| seeded.model),
        }
    }

    #[test]
    fn reads_a_first_image_first_with_the_model_of_the_language_of_a_strip() {
        assert_eq!(first_model("spanish-scan.png", None), "spa");
        assert_eq!(first_model("german-scan.png", None), "deu");
    }

    #[test]
    fn reads_a_first_image_in_no_language_first_with_the_script_model() {
        assert_eq!(
            first_model("prose-scan-upside-down.png", None),
            "script/Latin"
        );
        assert_eq!(first_model("russian-scan.png", None), "script/Latin");
    }

    /// Japanese is written in Han and kana, which tesseract's script `Japanese` covers and the
    /// language detector names apart: a page read in it is read in a language (#360).
    #[test]
    fn a_horizontal_japanese_page_read_in_its_script_is_in_a_language() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let recognizer = Recognizer::new(tesseract, &settings);
        let bitmap = scan("japanese-scan.png");
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        let oriented = Oriented::of(&image);
        let japanese = OcrLanguage {
            script: "Japanese".to_owned(),
            model: "jpn".to_owned(),
        };
        let first = recognizer
            .first_preparation(&image, &oriented, Some(&japanese))
            .unwrap();
        let read = Attempt::read(first.clone(), recognizer.read(&image, &first).unwrap());
        let detected = read.detected_language().map(|detected| detected.script);
        assert!(read.in_a_language(), "{detected:?}, {}", read.confidence());
    }

    #[test]
    fn reads_a_first_image_first_with_the_model_of_the_language_hinted() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let recognizer = Recognizer::new(tesseract, &settings);
        let assumed = recognizer
            .assumed(LanguageHint::tagged("es-ES").unwrap())
            .unwrap();
        let spanish = OcrLanguage {
            script: "Latin".to_owned(),
            model: "spa".to_owned(),
        };
        assert_eq!(assumed.as_ref(), Some(&spanish));
        assert_eq!(first_model("spanish-scan.png", assumed.as_ref()), "spa");
        let configured = OcrSettings::of(&TesseractOcrConfig::new());
        let hint = LanguageHint::detected(SPANISH).unwrap();
        assert_eq!(
            Recognizer::new(tesseract, &configured)
                .assumed(hint)
                .unwrap(),
            None
        );
        assert_eq!(recognizer.assumed(hint).unwrap(), Some(spanish));
    }

    fn recognized(name: &str) -> Attempt {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let bitmap = scan(name);
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        Recognizer::new(tesseract, &settings)
            .recognize(&image, None)
            .unwrap()
            .read
    }

    #[test]
    fn groups_lines_into_runs_of_one_script_split_midway_between_them() {
        let lines = [0..10, 20..30, 40..50, 60..70, 80..90];
        let scripts = vec![
            None,
            Some("Arabic".to_owned()),
            None,
            Some("Han".to_owned()),
            Some("Han".to_owned()),
        ];
        assert_eq!(
            runs_of_script(&lines, scripts, 100),
            [(0..55, "Arabic".to_owned()), (55..100, "Han".to_owned())]
        );
        assert!(runs_of_script(&lines, vec![None; 5], 100).is_empty());
    }

    #[test]
    fn detects_scripts_only_in_blocks_far_less_confident_than_those_in_the_page_language() {
        let block = |text: &str, confidence: i32| Block {
            area: Area {
                left: 0,
                top: 0,
                right: 1,
                bottom: 1,
            },
            kind: crate::ocr::tesseract::TextKind::Flowing,
            text: text.to_owned(),
            confidence,
            paragraphs: Vec::new(),
        };
        let blocks = [
            block("one two three", 90),
            block("four", 50),
            block("garbled", 20),
        ];
        assert_eq!(
            foreign_confidence_ceiling(&blocks, &[true, true, false]),
            Some(80 - MIN_FOREIGN_SHORTFALL)
        );
        assert_eq!(foreign_confidence_ceiling(&blocks, &[false; 3]), None);
        assert_eq!(foreign_confidence_ceiling(&[block("", 90)], &[true]), None);
    }

    #[test]
    fn takes_lines_under_half_the_median_height_for_fragments() {
        assert_eq!(
            fragments(&[0..4, 6..40, 42..46, 50..84, 90..122]),
            [true, false, true, false, false]
        );
    }

    #[test]
    fn reads_each_script_of_a_page_in_several_with_its_model() {
        let read = recognized("mixed-scan.png");
        let report = read.report(None);
        for model in ["ara", "chi_sim", "hin", "heb"] {
            assert!(report.contains(&format!("\"{model}\"")), "{report}");
        }
        assert!(!report.contains("ppocr"), "{report}");
        let text = read.text().unwrap();
        for phrase in [
            "Every evening at dusk the keeper climbed",
            "كان الحارس يصعد درج البرج",
            "看守人都会",
            "हर शाम सूर्यास्त के समय",
            "בכל ערב עם שקיעת השמש",
            "Каждый вечер на закате",
            "έγραφε μια γραμμή στο ημερολόγιο",
        ] {
            assert!(text.contains(phrase), "{phrase} is not in {text}");
        }
    }

    #[test]
    fn reads_a_page_on_stained_paper_with_its_background_normalised() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let bitmap = Bitmap::Rgb(
            image::open("../quality/corpus/kronen-zeitung-1933.jpg")
                .unwrap()
                .to_rgb8(),
        );
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(325.0, 325.0));
        let read = Recognizer::new(tesseract, &settings)
            .recognize(&image, None)
            .unwrap()
            .read;
        let report = read.report(None);
        assert!(report.contains("\"thresholded\":true"), "{report}");
        let text = read.text().unwrap();
        assert!(text.contains("Krankenhaus vor Aerzten"), "{text}");
    }

    #[test]
    fn reads_worn_early_print_again_with_pp_ocr_and_keeps_its_more_confident_reading() {
        let read = recognized("more-epigrammata-1520.jpg");
        assert!(read.report(None).contains("\"ppocr\":\"latin\""));
        let text = read.text().unwrap();
        assert!(text.contains("picturæ lenocinio"), "{text}");
    }

    fn unwarpings() -> usize {
        super::super::ppocr::UNWARPINGS.with(std::cell::Cell::get)
    }

    #[test]
    fn reads_a_curled_page_flattened() {
        let before = unwarpings();
        let read = recognized("prose-photo-curled.jpg");
        assert_eq!(unwarpings(), before + 1);
        assert!(read.report(None).contains("\"unwarped\":true"));
        let text = read.text().unwrap();
        assert!(
            text.contains("Every evening at dusk the keeper climbed the one hundred"),
            "{text}"
        );
    }

    #[test]
    fn leaves_a_flat_page_read_unconfidently_unflattened() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let recognizer = Recognizer::new(tesseract, &settings);
        let bitmap = scan("prose-scan-100dpi-degraded.png");
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        let oriented = Oriented::of(&image);
        let first = recognizer
            .first_preparation(&image, &oriented, None)
            .unwrap();
        let read = Attempt::read(first.clone(), recognizer.read(&image, &first).unwrap());
        assert!(
            read.confidence() <= MAX_REREAD_CONFIDENCE,
            "{}",
            read.confidence()
        );
        let before = unwarpings();
        let kept = recognizer.read_unwarped(read, &image).unwrap();
        assert_eq!(unwarpings(), before);
        assert!(!kept.prepared.unwarped);
    }

    #[test]
    fn reads_light_text_in_a_round_bubble_on_a_light_page() {
        let read = recognized("speech-bubble-scan.png");
        let report = read.report(None);
        assert!(report.contains("\"inverted\":false"), "{report}");
        assert!(report.contains("\"inverted_regions\":1"), "{report}");
        let text = read.text().unwrap();
        assert!(text.contains("Ooops"), "{text}");
    }

    #[test]
    fn reads_a_banner_and_a_box_of_light_text_on_a_dark_ground_in_a_page_of_dark_text() {
        let read = recognized("prose-scan-reversed-regions.png");
        let report = read.report(None);
        assert!(report.contains("\"inverted\":false"), "{report}");
        assert!(report.contains("\"inverted_regions\":2"), "{report}");
        assert!(!report.contains("ppocr"), "{report}");
        let text = read.text().unwrap();
        for line in [
            "The Lighthouse Keeper's Ledger",
            "Historians who later studied the ledgers found that the plain entries",
            "Even the handwriting changed, growing smaller and more careful",
        ] {
            assert!(text.contains(line), "{text}");
        }
    }

    #[test]
    fn reads_a_vertical_japanese_spread_by_columns_from_the_right_page_first() {
        let read = recognized("japanese-ndl-1920s.jpg");
        let report = read.report(None);
        assert!(report.contains("\"ppocr\":\"cjk\""), "{report}");
        assert!(report.contains("\"script\":\"Japanese\""), "{report}");
        assert!(!report.contains("noise"), "{report}");
        let text = read.text().unwrap();
        let at = |phrase: &str| {
            text.find(phrase)
                .unwrap_or_else(|| panic!("{phrase} is not in {text}"))
        };
        assert!(
            at("到底他人を敬して自己を") < at("成人教育を一寸申上げて"),
            "{text}"
        );
        assert!(
            at("成人教育を一寸申上げて") < at("英國に於ける成人教育\n"),
            "{text}"
        );
        assert!(
            at("英國に於ける成人教育\n") < at("英國の成人教育は"),
            "{text}"
        );
    }

    /// Detection reports no script for this page of Hangul at 150 pixels to the inch, and
    /// Japanese for it faxed: it is read in Korean all the same (#364).
    #[test]
    fn reads_a_korean_page_detection_does_not_report_with_the_korean_model() {
        for name in ["korean-scan-150dpi.png", "korean-scan-fax.png"] {
            let report = recognized(name).report(None);
            assert!(report.contains(r#""language":"kor""#), "{name}: {report}");
        }
    }

    /// Column finding drops the parts of lines and the paragraphs of Hangul it cannot chain into
    /// text lines, the last paragraph of this page among them (#379).
    #[test]
    fn reads_every_line_of_a_korean_page() {
        for name in ["korean-scan.png", "korean-scan-150dpi.png"] {
            let read = recognized(name);
            let text = read.text().unwrap();
            assert!(
                text.contains("커다란 렌즈를 돌리는 태엽을 감고 일지에"),
                "{name}: {text}"
            );
            assert!(
                text.contains("배들 사이의 긴 공백은 북쪽 항구가 얼어붙은 겨울을 나타냈다."),
                "{name}: {text}"
            );
        }
    }

    #[test]
    fn leaves_a_page_tesseract_reads_confidently_to_tesseract() {
        assert!(!recognized("spanish-scan.png")
            .report(None)
            .contains("ppocr"));
    }

    #[test]
    fn reads_a_first_image_once_in_the_language_of_a_strip_as_it_read_it_before() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let bitmap = scan("spanish-scan.png");
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        let Recognized { read, language } = Recognizer::new(tesseract, &settings)
            .recognize(&image, None)
            .unwrap();
        assert_eq!(
            language,
            Some(OcrLanguage {
                script: "Latin".to_owned(),
                model: "spa".to_owned(),
            })
        );
        let text = read.text().unwrap();
        assert!(
            text.contains("Declaración Universal de Derechos Humanos"),
            "{text}"
        );
    }

    #[test]
    fn keeps_the_script_reading_of_a_first_image_its_languages_model_reads_unconfidently() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let bitmap = scan("luxembourgish-scan.png");
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        assert_eq!(first_model("luxembourgish-scan.png", None), "ltz");
        let Recognized { read, language } = Recognizer::new(tesseract, &settings)
            .recognize(&image, None)
            .unwrap();
        assert_eq!(read.prepared.model, "script/Latin");
        assert_eq!(
            language.map(|language| language.model).as_deref(),
            Some("ltz")
        );
        let text = read.text().unwrap();
        assert!(text.starts_with("UNIVERSAL - DEKLARATIOUN"), "{text}");
        assert!(text.contains("Dignitéit, déi all Mêmber"), "{text}");
    }

    #[test]
    fn reads_a_blackletter_page_in_blackletter_without_reading_it_in_its_language_first() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let Bitmap::Gray(page) = scan("neue-freie-presse-1873.tif") else {
            panic!("a grey page");
        };
        let (width, height) = page.dimensions();
        let column = image::imageops::crop_imm(
            &page,
            width * 3 / 10,
            height * 7 / 20,
            width * 2 / 5,
            height * 3 / 10,
        )
        .to_image();
        let bitmap = Bitmap::Gray(column);
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        super::super::tesseract::READINGS.with(|readings| readings.borrow_mut().clear());
        let Recognized { read, language } = Recognizer::new(tesseract, &settings)
            .recognize(&image, None)
            .unwrap();
        let readings = super::super::tesseract::READINGS.with(|readings| readings.take());
        assert_eq!(read.prepared.model, "deu_latf");
        assert_eq!(
            language.map(|language| language.model).as_deref(),
            Some("deu")
        );
        assert!(readings.contains(&"deu_latf".to_owned()), "{readings:?}");
        assert!(!readings.contains(&"deu".to_owned()), "{readings:?}");
        let text = read.text().unwrap();
        assert!(text.contains("Assicurazioni"), "{text}");
    }

    #[test]
    fn detects_a_page_read_again_in_blackletter_once_for_the_detection_it_was_read_after() {
        let tesseract = crate::ocr::tesseract().unwrap();
        let settings = auto_settings();
        let recognizer = Recognizer::new(tesseract, &settings);
        let bitmap = scan("more-epigrammata-1520.jpg");
        let image = Image::of(&bitmap, None, 0, None, Density::per_inch(300.0, 300.0));
        let oriented = Oriented::of(&image);
        let first = recognizer
            .first_preparation(&image, &oriented, None)
            .unwrap();
        let optimistic = Attempt::read(first.clone(), recognizer.read(&image, &first).unwrap());
        let detections = || super::super::tesseract::DETECTIONS.with(std::cell::Cell::get);
        let before = detections();
        let best = recognizer
            .read_detected(optimistic, &image, &oriented)
            .unwrap();
        assert_eq!(detections(), before + 1);
        let (Some(read), Some(detected)) = (&first.image, &best.prepared.image) else {
            panic!("a prepared image");
        };
        assert!(Arc::ptr_eq(read, detected));
        let blackletter = recognizer.blackletter_model().unwrap();
        assert!(blackletter.is_some_and(|model| model != best.prepared.model));
        let dictionary = best.prepared.model.clone();
        recognizer
            .in_blackletter(best, &image, &dictionary, None)
            .unwrap();
        assert_eq!(detections(), before + 1);
    }
}

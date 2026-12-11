//! The dijo command line: one-shot extraction and the HTTP server. [`fuzz`] exposes the
//! parsers of untrusted input to the coverage-guided fuzz targets in `fuzz/`.

mod batch;
mod cache;
mod cli;
mod health;
mod inputs;
mod limit;
mod normalize;
mod render;
mod running;
mod schema;
mod server;
mod settings;
mod spool;
mod structure;
mod tree;

pub mod fuzz;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use dijo_core::{Extractor, Metadata, OcrOutputType, Password, ProcessSettings};

use cache::{Cache, OutputSettings};
use cli::{Cli, Command, Embedded, ExtractArgs, Format, InputArgs, Isolation, ServeArgs};
use inputs::{Input, InputError, Source};
use normalize::Steps;
use render::RenderOptions;
use schema::Status;
use spool::Spool;

const LICENSES: &str = concat!(
    include_str!("../../LICENSE"),
    "\n",
    include_str!("../../THIRD-PARTY-LICENSES.md")
);

/// Runs the command line on the process's arguments.
pub fn main() -> ExitCode {
    if run_program(std::env::args_os().collect()) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// musl's allocator, which the static executable would otherwise use, is slow under
/// concurrent allocation. Each allocation is counted against the memory budget of the
/// extraction that makes it, which `--max-heap-bytes` sets for native extractions.
#[cfg(feature = "static")]
#[global_allocator]
static ALLOCATOR: dijo_core::memory::CountingAllocator<mimalloc::MiMalloc> =
    dijo_core::memory::CountingAllocator(mimalloc::MiMalloc);

/// Each allocation is counted against the memory budget of the extraction that makes it, which
/// `--max-heap-bytes` sets for native extractions.
#[cfg(not(feature = "static"))]
#[global_allocator]
static ALLOCATOR: dijo_core::memory::CountingAllocator<std::alloc::System> =
    dijo_core::memory::CountingAllocator(std::alloc::System);

/// glibc's allocator gives the threads that allocate arenas of their own, up to eight per
/// processor, and keeps what is freed in each for that arena: as readings run on threads of
/// their own, a server's memory climbs towards every arena's high-water mark. As many arenas as
/// the processors this process may use allocate as concurrently as its readings run.
///
/// Blocks of [`MMAP_THRESHOLD`] bytes or more are mapped on their own and unmapped when freed.
/// glibc raises that threshold to the size of each large block freed, up to 32 MiB, after which
/// rasters, prepared images and model buffers are carved from the arenas and stay there once
/// freed: an idle server held 2.58 GB of them for 47 MB in use (#309). Setting the threshold
/// keeps it fixed, and the trim threshold with it.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn configure_allocator() -> Result<(), String> {
    let processors = dijo_core::process::processors();
    let arenas = libc::c_int::try_from(processors).map_err(|_| {
        format!("{processors} processors are more allocator arenas than glibc counts")
    })?;
    mallopt(
        libc::M_ARENA_MAX,
        arenas,
        "the most arenas its allocator keeps",
    )?;
    mallopt(
        libc::M_MMAP_THRESHOLD,
        MMAP_THRESHOLD,
        "the size from which it maps a block on its own",
    )
}

/// The smallest block mapped on its own: a page's raster or a model's buffer, but not the
/// smaller blocks whose mapping and faulting in on each allocation cost 8 to 12% more processor
/// time at glibc's initial 128 KiB.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MMAP_THRESHOLD: libc::c_int = 4 << 20;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn mallopt(parameter: libc::c_int, value: libc::c_int, what: &str) -> Result<(), String> {
    match unsafe { libc::mallopt(parameter, value) } {
        0 => Err(format!("glibc refused to set {what} to {value}")),
        _ => Ok(()),
    }
}

/// The program this process runs, to start worker processes with and to tell the build by: on
/// Linux the image the process runs, which stays valid once its file is replaced or removed, as
/// an upgrade under a running server does (#312), else the file it was started from.
fn this_program() -> std::io::Result<std::path::PathBuf> {
    if cfg!(target_os = "linux") {
        Ok(std::path::PathBuf::from("/proc/self/exe"))
    } else {
        std::env::current_exe()
    }
}

static ARGUMENTS: OnceLock<Vec<OsString>> = OnceLock::new();

/// The arguments the program was run with, without the program name: those a worker process is
/// started with too.
fn arguments() -> &'static [OsString] {
    ARGUMENTS
        .get()
        .map_or(&[], |arguments| arguments.get(1..).unwrap_or(&[]))
}

fn run_program(arguments: Vec<OsString>) -> bool {
    let cli = Cli::parse_from(&arguments);
    ARGUMENTS
        .set(arguments)
        .expect("the command line runs once per process");
    if let Some(conflict) = usage_conflict(&cli) {
        Cli::command()
            .error(ErrorKind::ArgumentConflict, conflict)
            .exit();
    }
    if cli.licenses {
        print_licenses()
    } else {
        run_command(cli)
    }
}

/// Why the arguments cannot be combined, if they cannot.
fn usage_conflict(cli: &Cli) -> Option<&'static str> {
    match &cli.command {
        None => cache_conflict(&cli.extract),
        Some(Command::Serve(args)) => isolation_conflict(args),
        Some(Command::Detect(_) | Command::Health(_) | Command::Worker(_)) => None,
    }
}

/// Why the server arguments cannot limit worker memory, if they ask to: only a worker process can
/// be stopped on its own, and only Linux reports its resident memory cheaply.
fn isolation_conflict(args: &ServeArgs) -> Option<&'static str> {
    args.worker_max_rss_bytes?;
    if args.isolation != Isolation::Process {
        Some("--worker-max-rss-bytes requires --isolation process")
    } else if !cfg!(target_os = "linux") {
        Some("--worker-max-rss-bytes is only supported on Linux")
    } else {
        None
    }
}

/// Why the extraction arguments cannot use the cache, if they ask for it: decrypted text must not
/// land on disk.
fn cache_conflict(args: &ExtractArgs) -> Option<&'static str> {
    args.cache.cache_dir.as_ref()?;
    (!args.passwords.is_empty() || args.password_file.is_some())
        .then_some("--cache-dir cannot be combined with --password or --password-file")
}

fn render_options(args: &ExtractArgs) -> RenderOptions {
    RenderOptions {
        format: args.format,
        metadata: args.metadata,
        raw_metadata: args.raw_metadata,
        normalization: Steps::selected(args.raw, &args.no_normalize),
        max_chars: None,
    }
}

/// What, besides each input, decides the output of these extraction arguments.
fn output_settings(args: &ExtractArgs) -> OutputSettings<'_> {
    OutputSettings {
        render: render_options(args),
        ocr: args.ocr,
        ocr_lang: args.ocr_lang.as_deref(),
        ocr_output: OcrOutputType::Txt,
        embedded: args.embedded,
    }
}

fn print_licenses() -> bool {
    let sections = [
        (
            "Bundled OCR: tesseract, the libraries it links and its language data",
            Some(dijo_core::bundled_ocr_licenses()),
        ),
        (
            "Linked native libraries: fonts, HEIC and AVIF decoding",
            dijo_core::linked_native_licenses(),
        ),
    ];
    let mut stdout = io::stdout().lock();
    let written = stdout.write_all(LICENSES.as_bytes()).and_then(|()| {
        sections
            .iter()
            .filter_map(|(title, licenses)| licenses.map(|licenses| (title, licenses)))
            .try_for_each(|(title, licenses)| {
                write!(stdout, "\n# {title}\n\n")?;
                stdout.write_all(licenses.as_bytes())
            })
    });
    written.map_or_else(|error| stdout_failed(&error), |()| true)
}

fn run_command(cli: Cli) -> bool {
    let runtime = match &cli.command {
        Some(Command::Serve(args)) => Some(&args.runtime),
        Some(Command::Worker(args)) => Some(&args.runtime),
        Some(Command::Detect(_) | Command::Health(_)) => None,
        None => Some(&cli.extract.runtime),
    };
    if let Some(runtime) = runtime {
        let settings = ProcessSettings {
            temp_dir: runtime.spool_dir.clone(),
            max_heap_bytes: runtime.max_heap_bytes,
            processors: runtime.processors,
        };
        if let Err(error) = dijo_core::configure_process(settings) {
            report("dijo", &error.to_string());
            return false;
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if let Err(error) = configure_allocator() {
            report("dijo", &error);
            return false;
        }
    }
    match cli.command {
        Some(Command::Detect(args)) => detect(&args),
        Some(Command::Serve(args)) => server::serve(&args),
        Some(Command::Health(args)) => health::check(&args),
        Some(Command::Worker(args)) => server::work(&args),
        None => match &cli.extract.batch_worker {
            Some(spool_dir) => batch::serve(&cli.extract, spool_dir),
            None => extract(&cli.extract),
        },
    }
}

fn report(display: &str, message: &str) {
    eprintln!("dijo: {display}: {message}");
}

/// An input together with the file on disk it is read from.
struct Resolved {
    input: Input,
    path: PathBuf,
}

/// Resolves every input to a file on disk. Standard input is copied once into the spool, since
/// many formats need random access.
fn resolve_inputs(
    args: &InputArgs,
    spool: &Spool,
) -> Result<Vec<Result<Resolved, InputError>>, String> {
    let mut stdin_path: Option<PathBuf> = None;
    let mut resolved = Vec::new();
    for input in inputs::expand(&args.inputs, args.recursive) {
        resolved.push(match input {
            Err(error) => Err(error),
            Ok(input) => match &input.source {
                Source::File(path) => {
                    let path = path.clone();
                    Ok(Resolved { input, path })
                }
                Source::Stdin if stdin_path.is_some() => Err(InputError {
                    display: input.display,
                    message: "standard input can only be read once".to_string(),
                }),
                Source::Stdin => {
                    let path = spool
                        .copy_stdin()
                        .map_err(|e| format!("Failed to read standard input: {e}"))?;
                    stdin_path = Some(path.clone());
                    Ok(Resolved { input, path })
                }
            },
        });
    }
    Ok(resolved)
}

fn detect(args: &InputArgs) -> bool {
    let spool = match Spool::create(None) {
        Ok(spool) => spool,
        Err(error) => {
            report("spool", &error.to_string());
            return false;
        }
    };
    let inputs = match resolve_inputs(args, &spool) {
        Ok(inputs) => inputs,
        Err(error) => {
            report("-", &error);
            return false;
        }
    };
    let single = inputs.len() == 1;
    let extractor = Extractor::new();
    let mut stdout = io::stdout().lock();
    let mut succeeded = true;
    for input in inputs {
        let (display, detected) = match input {
            Err(error) => (error.display, Err(error.message)),
            Ok(Resolved { input, path }) => (input.display, detect_one(&extractor, &path)),
        };
        let written = match detected {
            Ok(media_type) if single => writeln!(stdout, "{media_type}"),
            Ok(media_type) => writeln!(stdout, "{display}: {media_type}"),
            Err(message) => {
                report(&display, &message);
                succeeded = false;
                Ok(())
            }
        };
        if let Err(error) = written {
            return stdout_failed(&error);
        }
    }
    succeeded
}

fn detect_one(extractor: &Extractor, path: &Path) -> Result<String, String> {
    let path = path
        .to_str()
        .ok_or_else(|| format!("{} is not valid UTF-8", path.display()))?;
    extractor
        .detect_file(path)
        .map(|media_type| media_type.to_string())
        .map_err(|e| e.to_string())
}

fn stdout_failed(error: &io::Error) -> bool {
    if error.kind() != io::ErrorKind::BrokenPipe {
        report("standard output", &error.to_string());
    }
    false
}

/// The `--password` values in order, then the lines of `--password-file`.
fn read_passwords(args: &ExtractArgs) -> Result<Vec<String>, String> {
    let mut passwords = args.passwords.clone();
    if let Some(path) = &args.password_file {
        let contents = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        passwords.extend(
            contents
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_string),
        );
    }
    Ok(passwords)
}

/// The extractor and cache every input of a run is extracted with, or what failed and why.
fn prepare(
    args: &ExtractArgs,
    passwords: Vec<String>,
) -> Result<(Extractor, Option<Cache>), (&'static str, String)> {
    let extractor = settings::extractor(
        render_options(args),
        args.ocr,
        args.ocr_lang.as_deref(),
        OcrOutputType::Txt,
        passwords.iter().map(Password::new).collect(),
        args.timeout.map(Duration::from_secs),
    );
    let cache = Cache::from_args(&args.cache, args.cache_trust_mtime)
        .map_err(|error| ("--cache-dir", error))?;
    Ok((extractor, cache))
}

/// Where one input's output goes.
enum Sink {
    Stdout,
    Spooled(PathBuf),
    OutputFile(PathBuf),
}

/// The result of one input, emitted in input order by the main thread.
struct Finished {
    display: String,
    output: Result<Option<PathBuf>, SinkFailure>,
    metadata: Option<Metadata>,
    status: Status,
    errors: Vec<String>,
}

fn extract(args: &ExtractArgs) -> bool {
    let spool = match Spool::create(args.runtime.spool_dir.as_deref()) {
        Ok(spool) => spool,
        Err(error) => {
            report("spool", &error.to_string());
            return false;
        }
    };
    let inputs = match resolve_inputs(&args.input, &spool) {
        Ok(inputs) => inputs,
        Err(error) => {
            report("-", &error);
            return false;
        }
    };
    let passwords = match read_passwords(args) {
        Ok(passwords) => passwords,
        Err(error) => {
            report("--password-file", &error);
            return false;
        }
    };
    let workers = args
        .jobs
        .min(NonZeroUsize::new(inputs.len()).unwrap_or(NonZeroUsize::MIN));
    let (sender, receiver) = mpsc::channel::<(usize, Finished)>();
    if workers.get() > batch::JOBS_PER_PROCESS {
        return thread::scope(|scope| {
            let (inputs, spool) = (&inputs, &spool);
            scope.spawn(move || {
                batch::extract(args, inputs, spool.dir(), &passwords, workers, &sender);
            });
            emit_in_order(receiver, args.format, args.strict)
        });
    }
    let (extractor, cache) = match prepare(args, passwords) {
        Ok(prepared) => prepared,
        Err((what, error)) => {
            report(what, &error);
            return false;
        }
    };
    let context = Context {
        extractor: &extractor,
        args,
        options: render_options(args),
        cache: cache.as_ref(),
        spool_dir: spool.dir(),
        stream_to_stdout: workers == NonZeroUsize::MIN,
    };
    let next = AtomicUsize::new(0);

    let succeeded = thread::scope(|scope| {
        for _ in 0..workers.get() {
            let sender = sender.clone();
            let (inputs, next, context) = (&inputs, &next, &context);
            scope.spawn(move || loop {
                if STDOUT_CLOSED.load(Ordering::Relaxed) {
                    break;
                }
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(input) = inputs.get(index) else {
                    break;
                };
                let finished = run(context, index, input);
                if sender.send((index, finished)).is_err() {
                    break;
                }
            });
        }
        drop(sender);
        emit_in_order(receiver, args.format, args.strict)
    });
    succeeded
}

/// What every input of one run is extracted with.
struct Context<'a> {
    extractor: &'a Extractor,
    args: &'a ExtractArgs,
    options: RenderOptions,
    cache: Option<&'a Cache>,
    spool_dir: &'a Path,
    /// Whether output goes straight to standard output, as it can when one input is extracted
    /// at a time, rather than through the spool.
    stream_to_stdout: bool,
}

fn run(context: &Context, index: usize, input: &Result<Resolved, InputError>) -> Finished {
    let Context {
        extractor,
        args,
        options,
        cache,
        spool_dir,
        stream_to_stdout,
    } = *context;
    let Resolved { input, path } = match input {
        Ok(resolved) => resolved,
        Err(error) => {
            return Finished {
                display: error.display.clone(),
                output: Ok(None),
                metadata: None,
                status: Status::Failed,
                errors: vec![error.message.clone()],
            }
        }
    };
    let sink = sink(args, spool_dir, index, input, stream_to_stdout);
    let keep_failed = matches!(args.format, Format::Json | Format::Pages | Format::Elements);
    let rendered = write_sink(&sink, keep_failed, |writer| match args.embedded {
        Embedded::Inline => {
            let source = render::source(path, &input.display, None);
            let render = |writer: &mut dyn Write| {
                render::render_opened(render::open(extractor, path), &source, options, writer)
            };
            match cache {
                Some(cache) => cache.render(
                    path,
                    &input.display,
                    &source,
                    output_settings(args),
                    writer,
                    render,
                ),
                None => render(writer),
            }
        }
        Embedded::Separate => {
            let scratch = embedded_scratch(spool_dir, index);
            fs::create_dir(&scratch)?;
            let rendered = tree::render_tree(
                extractor,
                path,
                &input.display,
                args.limits.limits(),
                &scratch,
                &mut tree::DijoRecords::new(
                    options,
                    cache.map(|cache| (cache, output_settings(args))),
                    writer,
                ),
            );
            fs::remove_dir_all(&scratch)?;
            rendered
        }
    });
    match rendered {
        Ok(outcome) => Finished {
            display: input.display.clone(),
            output: Ok(match sink {
                Sink::Spooled(path) => Some(path),
                Sink::Stdout | Sink::OutputFile(_) => None,
            }),
            metadata: outcome.metadata,
            status: outcome.status,
            errors: outcome
                .errors
                .into_iter()
                .map(|error| error.message)
                .collect(),
        },
        Err(error) => Finished {
            display: input.display.clone(),
            output: Err(error),
            metadata: None,
            status: Status::Failed,
            errors: Vec::new(),
        },
    }
}

fn sink(
    args: &ExtractArgs,
    spool_dir: &Path,
    index: usize,
    input: &Input,
    stream_to_stdout: bool,
) -> Sink {
    match &args.output {
        Some(dir) => Sink::OutputFile(
            dir.join(&input.output_path)
                .with_added_extension(args.format.file_extension()),
        ),
        None if stream_to_stdout => Sink::Stdout,
        None => Sink::Spooled(spool_dir.join(format!("{index}.out"))),
    }
}

/// Where the embedded documents of input `index` are kept while they are extracted.
fn embedded_scratch(spool_dir: &Path, index: usize) -> PathBuf {
    spool_dir.join(format!("{index}.embedded"))
}

/// The file an output file is written to by process `pid` before it is renamed into place.
fn partial_output(path: &Path, pid: u32) -> PathBuf {
    path.with_added_extension(format!("partial-{pid}"))
}

/// Why an input's output could not be written.
enum SinkFailure {
    StdoutClosed,
    Failed(String),
}

/// Set once standard output is closed by its reader, after which nothing more is extracted.
static STDOUT_CLOSED: AtomicBool = AtomicBool::new(false);

fn stdout_closed(error: &io::Error) -> bool {
    let closed = error.kind() == io::ErrorKind::BrokenPipe;
    if closed {
        STDOUT_CLOSED.store(true, Ordering::Relaxed);
    }
    closed
}

fn write_sink(
    sink: &Sink,
    keep_failed: bool,
    render: impl FnOnce(&mut dyn Write) -> io::Result<render::Outcome>,
) -> Result<render::Outcome, SinkFailure> {
    let (target, written) = match sink {
        Sink::Stdout => {
            let mut stdout = BufWriter::new(io::stdout().lock());
            let written = render(&mut stdout).and_then(|outcome| stdout.flush().map(|()| outcome));
            ("standard output".to_string(), written)
        }
        Sink::Spooled(path) => (path.display().to_string(), write_file(path, render)),
        Sink::OutputFile(path) => (
            path.display().to_string(),
            write_file_atomically(path, keep_failed, render),
        ),
    };
    written.map_err(|error| {
        if matches!(sink, Sink::Stdout) && stdout_closed(&error) {
            SinkFailure::StdoutClosed
        } else {
            SinkFailure::Failed(format!("Failed to write {target}: {error}"))
        }
    })
}

fn write_file(
    path: &Path,
    render: impl FnOnce(&mut dyn Write) -> io::Result<render::Outcome>,
) -> io::Result<render::Outcome> {
    let mut file = BufWriter::new(fs::File::create_new(path)?);
    let outcome = render(&mut file)?;
    file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    Ok(outcome)
}

fn write_file_atomically(
    path: &Path,
    keep_failed: bool,
    render: impl FnOnce(&mut dyn Write) -> io::Result<render::Outcome>,
) -> io::Result<render::Outcome> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = partial_output(path, std::process::id());
    let written = write_file(&partial, render);
    match written {
        Ok(outcome)
            if outcome.status == Status::Complete
                || outcome.status == Status::Partial
                || keep_failed =>
        {
            fs::rename(&partial, path)?;
            Ok(outcome)
        }
        result => {
            fs::remove_file(&partial)?;
            result
        }
    }
}

fn emit_in_order(
    receiver: mpsc::Receiver<(usize, Finished)>,
    format: Format,
    strict: bool,
) -> bool {
    let mut pending = BTreeMap::new();
    let mut next = 0;
    let mut succeeded = true;
    for (index, finished) in receiver {
        pending.insert(index, finished);
        while let Some(finished) = pending.remove(&next) {
            succeeded &= !STDOUT_CLOSED.load(Ordering::Relaxed) && emit(finished, format, strict);
            next += 1;
        }
    }
    succeeded
}

fn emit(finished: Finished, format: Format, strict: bool) -> bool {
    let mut succeeded = match finished.status {
        Status::Complete => true,
        Status::Partial => !strict,
        Status::Encrypted | Status::Failed => false,
    };
    match finished.output {
        Ok(Some(spooled)) => {
            let copied = fs::File::open(&spooled)
                .and_then(|mut file| io::copy(&mut file, &mut io::stdout().lock()))
                .and_then(|_| fs::remove_file(&spooled));
            if let Err(error) = copied {
                succeeded = false;
                if !stdout_closed(&error) {
                    report("standard output", &error.to_string());
                }
            }
        }
        Ok(None) => {}
        Err(SinkFailure::StdoutClosed) => succeeded = false,
        Err(SinkFailure::Failed(error)) => {
            succeeded = false;
            report(&finished.display, &error);
        }
    }
    if let (Some(metadata), Format::Text | Format::Xhtml | Format::Markdown) =
        (&finished.metadata, format)
    {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "==> {} <==", finished.display);
        for (key, values) in metadata.iter().collect::<BTreeMap<_, _>>() {
            for value in values {
                let _ = writeln!(stderr, "{key}: {value}");
            }
        }
    }
    for error in &finished.errors {
        report(&finished.display, error);
    }
    succeeded
}

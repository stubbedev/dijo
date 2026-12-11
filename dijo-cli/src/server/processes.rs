use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::num::{NonZeroU64, NonZeroUsize};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use dijo_core::{OcrOutputType, Password};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc as async_mpsc, oneshot};

use super::tika::output as tika;
use crate::cache::Cache;
use crate::cli::{Embedded, Ocr, PROCESSORS_VARIABLE};
use crate::render::RenderOptions;
use crate::schema::ErrorCategory;
use crate::server::handlers::{
    self, crash_head, error_head, status_for, Crash, ExtractRequest, Files, Head, Report, Respond,
    Task,
};
use crate::server::metrics::Metrics;
use crate::server::workers::{client_gone, Chunk, Job};
use crate::tree::Limits;

const JOB: u8 = b'J';
const READY: u8 = b'Y';
const HEAD: u8 = b'H';
const CHUNK: u8 = b'C';
const REPORT: u8 = b'R';
const END: u8 = b'E';
const WATCH_INTERVAL: Duration = Duration::from_millis(100);

/// A job as it crosses to a worker process: the deadline as the time left, the passwords as text.
#[derive(Serialize, Deserialize)]
struct WireJob {
    task: WireTask,
    files: Files,
}

#[derive(Serialize, Deserialize)]
enum WireTask {
    Extract(WireExtract),
    Tika(WireExtract, tika::Output),
    Detect,
}

#[derive(Serialize, Deserialize)]
struct WireExtract {
    remaining: Option<Duration>,
    embedded: Embedded,
    limits: Limits,
    render: RenderOptions,
    ocr: Ocr,
    ocr_lang: Option<String>,
    ocr_output: OcrOutputType,
    passwords: Vec<String>,
}

impl WireExtract {
    fn of(request: &ExtractRequest) -> Self {
        WireExtract {
            remaining: request
                .deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now())),
            embedded: request.embedded,
            limits: request.limits,
            render: request.render,
            ocr: request.ocr,
            ocr_lang: request.ocr_lang.clone(),
            ocr_output: request.ocr_output,
            passwords: request
                .passwords
                .iter()
                .map(|password| password.expose().to_string())
                .collect(),
        }
    }

    fn into_request(self) -> ExtractRequest {
        ExtractRequest {
            deadline: self.remaining.map(|remaining| Instant::now() + remaining),
            embedded: self.embedded,
            limits: self.limits,
            render: self.render,
            ocr: self.ocr,
            ocr_lang: self.ocr_lang,
            ocr_output: self.ocr_output,
            passwords: self.passwords.into_iter().map(Password::new).collect(),
        }
    }
}

impl WireTask {
    fn of(task: &Task) -> Self {
        match task {
            Task::Extract(request) => WireTask::Extract(WireExtract::of(request)),
            Task::Tika(request, output) => WireTask::Tika(WireExtract::of(request), output.clone()),
            Task::Detect => WireTask::Detect,
        }
    }

    fn into_task(self) -> Task {
        match self {
            WireTask::Extract(request) => Task::Extract(request.into_request()),
            WireTask::Tika(request, output) => Task::Tika(request.into_request(), output),
            WireTask::Detect => Task::Detect,
        }
    }
}

fn write_frame(sink: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a frame of {} bytes is too large", payload.len()),
        )
    })?;
    sink.write_all(&[tag])?;
    sink.write_all(&length.to_be_bytes())?;
    sink.write_all(payload)
}

/// The tag of the next frame, with its payload read into `payload`, or None when the stream ended
/// cleanly between frames.
fn read_frame(source: &mut impl Read, payload: &mut Vec<u8>) -> io::Result<Option<u8>> {
    let mut tag = [0; 1];
    if source.read(&mut tag)? == 0 {
        return Ok(None);
    }
    let mut length = [0; 4];
    source.read_exact(&mut length)?;
    payload.resize(u32::from_be_bytes(length) as usize, 0);
    source.read_exact(payload)?;
    Ok(Some(tag[0]))
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// The pipe a worker process answers on: its standard output, which from then on goes to
/// standard error, so nothing a parser prints can corrupt the answers.
#[cfg(unix)]
pub(crate) fn answer_channel() -> io::Result<File> {
    use std::os::fd::AsFd;
    let channel = io::stdout().as_fd().try_clone_to_owned()?;
    if unsafe { libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(channel))
}

#[cfg(windows)]
pub(crate) fn answer_channel() -> io::Result<File> {
    use std::os::windows::io::AsHandle;
    Ok(File::from(io::stdout().as_handle().try_clone_to_owned()?))
}

/// The worker process: takes jobs from standard input, one at a time, and answers each in turn,
/// until its input closes.
pub fn serve_jobs(cache: Option<&Cache>) -> io::Result<()> {
    let mut output = BufWriter::new(answer_channel()?);
    let mut input = BufReader::new(io::stdin().lock());
    write_frame(&mut output, READY, &[])?;
    output.flush()?;
    let mut payload = Vec::new();
    while let Some(tag) = read_frame(&mut input, &mut payload)? {
        if tag != JOB {
            return Err(invalid(format!("expected a job, got frame {tag}")));
        }
        let job: WireJob = serde_json::from_slice(&payload).map_err(invalid)?;
        let mut respond = ProcessResponder {
            output: &mut output,
            failed: None,
        };
        handlers::run(&job.task.into_task(), &job.files, cache, &mut respond);
        if let Some(error) = respond.failed {
            return Err(error);
        }
        write_frame(&mut output, END, &[])?;
        output.flush()?;
    }
    Ok(())
}

/// Answers the server process, from a worker process. Once the server stops listening the
/// worker cannot do anything useful, so the first failed write ends it.
struct ProcessResponder<'a, W: Write> {
    output: &'a mut W,
    failed: Option<io::Error>,
}

impl<W: Write> ProcessResponder<'_, W> {
    fn frame(&mut self, tag: u8, payload: &[u8]) -> io::Result<()> {
        if self.failed.is_some() {
            return Err(client_gone());
        }
        write_frame(self.output, tag, payload)
            .and_then(|()| self.output.flush())
            .map_err(|error| {
                self.failed = Some(error);
                client_gone()
            })
    }
}

impl<W: Write> Respond for ProcessResponder<'_, W> {
    fn head(&mut self, head: Head) -> io::Result<()> {
        let payload = serde_json::to_vec(&head).expect("a head serialises");
        self.frame(HEAD, &payload)
    }

    fn chunk(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.frame(CHUNK, bytes)
    }

    fn report(&mut self, report: Report) {
        let payload = serde_json::to_vec(&report).expect("a report serialises");
        let _ = self.frame(REPORT, &payload);
    }
}

/// How worker processes are started and what they are held to.
#[derive(Clone)]
pub struct ProcessOptions {
    /// The options of the `worker` command.
    pub arguments: Vec<OsString>,
    /// The processors each worker process may use.
    pub processors: NonZeroUsize,
    pub max_rss_bytes: Option<NonZeroU64>,
    /// How long past its deadline a job may keep its worker process before it is stopped.
    pub grace: Duration,
}

/// Why the server stopped a worker process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    Deadline,
    Memory,
}

pub struct WorkerProcess {
    child: Mutex<Child>,
    input: BufWriter<ChildStdin>,
    output: BufReader<ChildStdout>,
    /// The payload of the last frame read from `output`, whose buffer the next one reuses.
    payload: Vec<u8>,
}

impl WorkerProcess {
    /// Starts a worker process and waits until it is ready for jobs.
    pub fn start(options: &ProcessOptions) -> io::Result<Self> {
        let executable = crate::this_program()?;
        let mut child = Command::new(&executable)
            .arg("worker")
            .args(&options.arguments)
            .env(PROCESSORS_VARIABLE, options.processors.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", executable.display())))?;
        let input = BufWriter::new(child.stdin.take().expect("standard input is piped"));
        let mut output = BufReader::new(child.stdout.take().expect("standard output is piped"));
        let mut payload = Vec::new();
        let ready = read_frame(&mut output, &mut payload);
        if let Ok(Some(READY)) = ready {
            return Ok(WorkerProcess {
                child: Mutex::new(child),
                input,
                output,
                payload,
            });
        }
        let _ = child.kill();
        let status = child.wait()?;
        let reason = match ready {
            Err(error) => error.to_string(),
            Ok(_) => "it sent no ready signal".to_string(),
        };
        Err(io::Error::other(format!(
            "the worker process did not start ({status}): {reason}"
        )))
    }

    fn is_running(&self) -> bool {
        matches!(
            self.child.lock().expect("worker process lock").try_wait(),
            Ok(None)
        )
    }

    /// Kills the process, unless it already ended, and tells how it ended.
    fn stop(self) -> String {
        let mut child = self.child.lock().expect("worker process lock");
        let _ = child.kill();
        match child.wait() {
            Ok(status) => status.to_string(),
            Err(error) => format!("unknown status: {error}"),
        }
    }
}

/// Serves jobs from the queue through one worker process, starting a new one whenever the last
/// one died or was stopped.
pub fn supervise(
    receiver: &Mutex<mpsc::Receiver<Job>>,
    metrics: &Metrics,
    options: &ProcessOptions,
    first: WorkerProcess,
) {
    let mut process = Some(first);
    loop {
        let Ok(job) = receiver.lock().expect("job queue lock").recv() else {
            if let Some(process) = process {
                process.stop();
            }
            return;
        };
        let current = match next_process(process.take(), metrics, options) {
            Ok(current) => current,
            Err(error) => {
                metrics.record(Report::Failure(ErrorCategory::Internal));
                let _ = job.head.send(error_head(
                    status_for(ErrorCategory::Internal),
                    &format!("Failed to start a worker process: {error}"),
                ));
                continue;
            }
        };
        process = relay(current, job, metrics, options);
        if process.is_none() {
            metrics.workers.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The worker process for the next job: the current one while it runs, or else a new one.
fn next_process(
    current: Option<WorkerProcess>,
    metrics: &Metrics,
    options: &ProcessOptions,
) -> io::Result<WorkerProcess> {
    if let Some(current) = current {
        if current.is_running() {
            return Ok(current);
        }
        metrics.workers.fetch_sub(1, Ordering::Relaxed);
        eprintln!(
            "dijo: a worker process ended between jobs ({})",
            current.stop()
        );
    }
    let started = WorkerProcess::start(options)?;
    metrics.workers.fetch_add(1, Ordering::Relaxed);
    Ok(started)
}

/// Hands one job to a worker process and relays its answer. Returns the process when it can take
/// the next job, or None when it died or was stopped.
fn relay(
    mut process: WorkerProcess,
    job: Job,
    metrics: &Metrics,
    options: &ProcessOptions,
) -> Option<WorkerProcess> {
    let deadline = match &job.task {
        Task::Extract(request) | Task::Tika(request, _) => {
            request.deadline.map(|deadline| deadline + options.grace)
        }
        Task::Detect => None,
    };
    let payload = serde_json::to_vec(&WireJob {
        task: WireTask::of(&job.task),
        files: job.upload.files(),
    })
    .expect("a job serialises");
    let Job { head, body, .. } = job;
    let mut head = Some(head);
    let sent = write_frame(&mut process.input, JOB, &payload).and_then(|()| process.input.flush());
    if let Err(error) = sent {
        let message = format!("The worker process is gone ({}): {error}", process.stop());
        fail(&mut head, &body, metrics, Crash::Unspecified, &message);
        return None;
    }

    let enforcer = Enforcer::new(&process.child, deadline, options.max_rss_bytes);
    let answered = thread::scope(|scope| {
        let (finished, watching) = mpsc::channel::<()>();
        let enforcer = &enforcer;
        scope.spawn(move || watch(enforcer, &watching));
        let mut within_limits = || match enforcer.overrun() {
            None => Ok(()),
            Some(_) => Err(io::Error::other("it overran its limits before answering")),
        };
        let answered = relay_answer(
            &mut process.output,
            &mut process.payload,
            &mut head,
            &body,
            metrics,
            &mut within_limits,
        );
        drop(finished);
        answered
    });
    let stopped = enforcer.stopped();

    let error = match answered {
        Ok(Answered::Completely) => return Some(process),
        Ok(Answered::OverTime | Answered::ToNobody) => {
            process.stop();
            return None;
        }
        Err(error) => error,
    };
    let status = process.stop();
    let (crash, message) = match stopped {
        Some(Stopped::Deadline) => (
            Crash::Timeout,
            "The extraction overran --timeout; its worker process was stopped".to_string(),
        ),
        Some(Stopped::Memory) => (
            Crash::OutOfMemory,
            "The extraction exceeded --worker-max-rss-bytes; its worker process was stopped"
                .to_string(),
        ),
        None => (
            Crash::Unspecified,
            format!("The worker process died ({status}): {error}"),
        ),
    };
    fail(&mut head, &body, metrics, crash, &message);
    None
}

enum Answered {
    Completely,
    /// Completely, with an extraction that overran its timeout: its parse, which the worker
    /// stopped waiting for, may still run.
    OverTime,
    /// The client went away mid-answer.
    ToNobody,
}

/// Relays a worker's answer frame by frame, read into `payload`. `within_limits` is asked before
/// the head goes out, since a status once sent cannot become the 413 or 504 of a worker over its
/// limits.
fn relay_answer(
    output: &mut impl Read,
    payload: &mut Vec<u8>,
    head: &mut Option<oneshot::Sender<Head>>,
    body: &async_mpsc::Sender<Chunk>,
    metrics: &Metrics,
    within_limits: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<Answered> {
    let mut over_time = false;
    loop {
        let Some(tag) = read_frame(output, payload)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "it ended in the middle of an answer",
            ));
        };
        match tag {
            HEAD => {
                let parsed: Head = serde_json::from_slice(payload).map_err(invalid)?;
                within_limits()?;
                let sender = head
                    .take()
                    .ok_or_else(|| invalid("it sent a second head"))?;
                if sender.send(parsed).is_err() {
                    return Ok(Answered::ToNobody);
                }
            }
            CHUNK => {
                let length = payload.len() as u64;
                if body
                    .blocking_send(Ok(Bytes::copy_from_slice(payload)))
                    .is_err()
                {
                    return Ok(Answered::ToNobody);
                }
                metrics.bytes_out(length);
            }
            REPORT => {
                let report = serde_json::from_slice(payload).map_err(invalid)?;
                over_time |= matches!(report, Report::Failure(ErrorCategory::Timeout));
                metrics.record(report);
            }
            END if over_time => return Ok(Answered::OverTime),
            END => return Ok(Answered::Completely),
            other => return Err(invalid(format!("it sent an unknown frame {other}"))),
        }
    }
}

/// Fails a job whose worker process died: with its head when none was sent yet, or else by
/// cutting the body short.
fn fail(
    head: &mut Option<oneshot::Sender<Head>>,
    body: &async_mpsc::Sender<Chunk>,
    metrics: &Metrics,
    crash: Crash,
    message: &str,
) {
    metrics.record(Report::Failure(crash.category()));
    match head.take() {
        Some(head) => {
            let _ = head.send(crash_head(crash, message));
        }
        None => {
            let _ = body.blocking_send(Err(io::Error::other(message.to_string())));
        }
    }
}

struct Enforcer<'a> {
    child: &'a Mutex<Child>,
    deadline: Option<Instant>,
    max_rss_bytes: Option<NonZeroU64>,
    stopped: Mutex<Option<Stopped>>,
}

impl<'a> Enforcer<'a> {
    fn new(
        child: &'a Mutex<Child>,
        deadline: Option<Instant>,
        max_rss_bytes: Option<NonZeroU64>,
    ) -> Self {
        Enforcer {
            child,
            deadline,
            max_rss_bytes,
            stopped: Mutex::new(None),
        }
    }

    fn overrun(&self) -> Option<Stopped> {
        let mut child = self.child.lock().expect("worker process lock");
        let mut stopped = self.stopped.lock().expect("enforcer lock");
        if stopped.is_none() {
            *stopped = exceeded(&child, self.deadline, self.max_rss_bytes);
            if stopped.is_some() {
                let _ = child.kill();
            }
        }
        *stopped
    }

    fn stopped(&self) -> Option<Stopped> {
        *self.stopped.lock().expect("enforcer lock")
    }
}

/// Stops the worker process when its job overruns the deadline or the memory limit, until the
/// job is finished.
fn watch(enforcer: &Enforcer, finished: &mpsc::Receiver<()>) {
    while let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(WATCH_INTERVAL) {
        if enforcer.overrun().is_some() {
            return;
        }
    }
}

/// The limit a worker process's job has overrun, if any.
fn exceeded(
    child: &Child,
    deadline: Option<Instant>,
    max_rss_bytes: Option<NonZeroU64>,
) -> Option<Stopped> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Some(Stopped::Deadline)
    } else if max_rss_bytes
        .is_some_and(|max| resident_bytes(child.id()).is_some_and(|rss| rss > max.get()))
    {
        Some(Stopped::Memory)
    } else {
        None
    }
}

/// The resident memory of a process; `--worker-max-rss-bytes` is limited to Linux.
#[cfg(target_os = "linux")]
fn resident_bytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kilobytes: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()?;
    Some(kilobytes * 1024)
}

#[cfg(not(target_os = "linux"))]
fn resident_bytes(_pid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_end_cleanly_between_frames() {
        let mut stream = Vec::new();
        write_frame(&mut stream, CHUNK, b"some text").unwrap();
        write_frame(&mut stream, END, &[]).unwrap();
        let mut source = stream.as_slice();
        let mut payload = Vec::new();
        assert_eq!(read_frame(&mut source, &mut payload).unwrap(), Some(CHUNK));
        assert_eq!(payload, b"some text");
        assert_eq!(read_frame(&mut source, &mut payload).unwrap(), Some(END));
        assert_eq!(payload, b"");
        assert_eq!(read_frame(&mut source, &mut payload).unwrap(), None);
    }

    #[test]
    fn frames_read_into_one_buffer_read_as_into_fresh_ones() {
        let payloads: [&[u8]; 6] = [b"a longer payload", b"ab", b"", b"xyz123", &[0; 40], b"q"];
        let mut stream = Vec::new();
        for (tag, payload) in [HEAD, CHUNK, REPORT, CHUNK, CHUNK, END]
            .into_iter()
            .zip(payloads)
        {
            write_frame(&mut stream, tag, payload).unwrap();
        }
        let mut reused = stream.as_slice();
        let mut fresh = stream.as_slice();
        let mut payload = Vec::new();
        loop {
            let mut alone = Vec::new();
            let tag = read_frame(&mut fresh, &mut alone).unwrap();
            assert_eq!(read_frame(&mut reused, &mut payload).unwrap(), tag);
            if tag.is_none() {
                break;
            }
            assert_eq!(payload, alone);
        }
    }

    #[test]
    fn a_frame_cut_short_is_an_error() {
        let mut stream = Vec::new();
        write_frame(&mut stream, CHUNK, b"some text").unwrap();
        stream.truncate(stream.len() - 2);
        let error = read_frame(&mut stream.as_slice(), &mut Vec::new()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_job_over_its_memory_limit_stays_over_it_once_its_worker_process_is_dead() {
        let child = Mutex::new(Command::new("sleep").arg("60").spawn().unwrap());
        let pid = child.lock().unwrap().id();
        let enforcer = Enforcer::new(&child, None, NonZeroU64::new(1));
        assert_eq!(enforcer.overrun(), Some(Stopped::Memory));
        let started = Instant::now();
        while resident_bytes(pid).is_some() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the worker process was not stopped"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(enforcer.overrun(), Some(Stopped::Memory));
        assert_eq!(enforcer.stopped(), Some(Stopped::Memory));
        assert!(!child.lock().unwrap().wait().unwrap().success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_resident_memory_of_this_process_is_known() {
        assert!(resident_bytes(std::process::id()).is_some_and(|bytes| bytes > 0));
    }
}

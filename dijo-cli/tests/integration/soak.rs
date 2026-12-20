//! Long runs of the server under load, which `just test-soak` runs nightly. SOAK_SECONDS sets
//! how long each lasts, SOAK_SEED repeats the documents each client sent in a failing run.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::common::server::{Answer, Server};
#[cfg(target_os = "linux")]
use crate::common::tree_rss_bytes;
use crate::common::{corpus, mutate, XorShift};

const CLIENTS: usize = 4;
const DEFAULT_SECONDS: u64 = 120;
const ANSWERED: [u16; 6] = [200, 413, 415, 422, 500, 504];
const MEMORY_GROWTH: f64 = 1.25;
const MEMORY_SLACK_BYTES: u64 = 64 << 20;
const CLIENT_SEED_STRIDE: u64 = 0x9E37_79B9_7F4A_7C15;

fn duration() -> Duration {
    Duration::from_secs(
        std::env::var("SOAK_SECONDS").map_or(DEFAULT_SECONDS, |seconds| {
            seconds.parse().expect("SOAK_SECONDS is a number")
        }),
    )
}

fn seed() -> u64 {
    std::env::var("SOAK_SEED").map_or_else(
        |_| {
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
                | 1
        },
        |seed| seed.parse().expect("SOAK_SEED is a number"),
    )
}

/// One client's documents, half of them damaged, drawn from a generator of the client's own, so
/// a seed fixes what each client sends however the clients' threads are scheduled.
fn damaged_picker(
    originals: &[(String, Vec<u8>)],
    seed: u64,
    client: usize,
) -> impl FnMut() -> (String, Vec<u8>) + '_ {
    let mut random =
        XorShift(seed.wrapping_add((client as u64).wrapping_mul(CLIENT_SEED_STRIDE)) | 1);
    move || {
        let (name, bytes) = &originals[random.below(originals.len())];
        if random.below(2) == 0 {
            (name.clone(), bytes.clone())
        } else {
            (format!("damaged {name}"), mutate(bytes, &mut random))
        }
    }
}

/// What a load run saw: how many requests were answered, and the server's memory, sampled every
/// second.
struct Run {
    requests: usize,
    memory: Vec<u64>,
}

/// Posts documents from `CLIENTS` threads until `duration` has passed, each client taking them
/// in turn from the picker `picker` makes for it, and hands every answer to `check`.
fn load<Pick: FnMut() -> (String, Vec<u8>)>(
    server: &Server,
    duration: Duration,
    picker: &(dyn Fn(usize) -> Pick + Sync),
    check: &(dyn Fn(&str, Answer) + Sync),
) -> Run {
    let deadline = Instant::now() + duration;
    let samples = Mutex::new(Vec::new());
    let requests = AtomicUsize::new(0);
    let requests = &requests;
    thread::scope(|scope| {
        for client in 0..CLIENTS {
            scope.spawn(move || {
                let mut pick = picker(client);
                while Instant::now() < deadline {
                    let (name, body) = pick();
                    check(
                        &name,
                        server.answer("POST", "/extract?format=json", &[], &body),
                    );
                    requests.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        scope.spawn(|| {
            while Instant::now() < deadline {
                #[cfg(target_os = "linux")]
                samples
                    .lock()
                    .unwrap()
                    .push(tree_rss_bytes(server.child.id()));
                thread::sleep(Duration::from_secs(1));
            }
        });
    });
    Run {
        requests: requests.load(Ordering::Relaxed),
        memory: samples.into_inner().unwrap(),
    }
}

/// Every document, again and again, from four clients: each answers as it did the first time,
/// and after the first half of the run the server's memory stays level.
#[test]
#[ignore = "runs for minutes; run with `just test-soak`"]
fn a_long_run_answers_alike_and_keeps_its_memory_level() {
    let server = Server::start(&["--workers", &CLIENTS.to_string(), "--timeout", "60"]);
    let originals = &corpus();
    let first: Mutex<HashMap<String, u16>> = Mutex::new(HashMap::new());
    let run = load(
        &server,
        duration(),
        &|client| {
            let mut next = client * 7;
            move || {
                let document = originals[next % originals.len()].clone();
                next += 1;
                document
            }
        },
        &|name, answer| {
            let status = answer.complete().status;
            let expected = *first
                .lock()
                .unwrap()
                .entry(name.to_string())
                .or_insert(status);
            assert_eq!(
                status, expected,
                "{name} answered {status}, before {expected}"
            );
        },
    );
    let samples = &run.memory;
    eprintln!("{} requests answered", run.requests);
    if samples.len() >= 4 {
        let quarter = samples.len() / 4;
        let settled = *samples[quarter..2 * quarter].iter().max().unwrap();
        let last = *samples[3 * quarter..].iter().max().unwrap();
        eprintln!(
            "peak memory {} MiB settled, {} MiB at the end",
            settled >> 20,
            last >> 20
        );
        assert!(
            last as f64 <= settled as f64 * MEMORY_GROWTH + MEMORY_SLACK_BYTES as f64,
            "memory grew from {} MiB to {} MiB",
            settled >> 20,
            last >> 20
        );
    }
}

/// Damaged copies among the documents, from four clients, with every worker in a process of
/// its own: each request is answered, with an extraction or a JSON error, or with an extraction
/// whose worker crashed or ran out of time after it began, which the server cuts short; workers
/// that crash or hang are replaced, and at the end the server still extracts a clean document
/// correctly.
#[test]
#[ignore = "runs for minutes; run with `just test-soak`"]
fn damaged_documents_under_load_are_answered_and_workers_recover() {
    let seed = seed();
    eprintln!("SOAK_SEED={seed}");
    let server = Server::start(&[
        "--isolation",
        "process",
        "--workers",
        &CLIENTS.to_string(),
        "--timeout",
        "20",
    ]);
    let originals = &corpus();
    let cut_short = AtomicUsize::new(0);
    let run = load(
        &server,
        duration(),
        &|client| damaged_picker(originals, seed, client),
        &|name, answer| match answer {
            Answer::Complete(response) => {
                let status = response.status;
                assert!(
                    ANSWERED.contains(&status),
                    "{name} answered {status}; SOAK_SEED={seed}"
                );
                assert!(
                    serde_json::from_slice::<serde_json::Value>(&response.body).is_ok(),
                    "{name} answered {status} with no JSON; SOAK_SEED={seed}"
                );
            }
            Answer::CutShort { status, received } => {
                assert_eq!(
                    status, 200,
                    "{name} answered {status} and was cut short after {received} bytes; SOAK_SEED={seed}"
                );
                cut_short.fetch_add(1, Ordering::Relaxed);
            }
        },
    );
    eprintln!(
        "{} requests answered, {} of them cut short",
        run.requests,
        cut_short.load(Ordering::Relaxed)
    );
    assert_eq!(server.request("GET", "/healthz", &[], b"").status, 200);
    let clean = server.post_file("/extract", &[], "simple.odt");
    assert_eq!(clean.status, 200);
    assert!(clean
        .text()
        .contains("These are a few of my favorite things"));
}

/// A seed repeats each client's documents whatever the other clients drew in between.
#[test]
fn a_seed_repeats_each_clients_documents_however_the_clients_interleave() {
    const DRAWS: usize = 32;
    let originals = &corpus();
    let seed = 1_797_673_968_813_973_013;
    let alone: Vec<_> = (0..CLIENTS)
        .map(|client| {
            let mut pick = damaged_picker(originals, seed, client);
            (0..DRAWS).map(|_| pick()).collect::<Vec<_>>()
        })
        .collect();
    let mut pickers: Vec<_> = (0..CLIENTS)
        .map(|client| damaged_picker(originals, seed, client))
        .collect();
    let mut interleaved = vec![Vec::new(); CLIENTS];
    for _ in 0..DRAWS {
        for client in (0..CLIENTS).rev() {
            interleaved[client].push(pickers[client]());
        }
    }
    assert_eq!(interleaved, alone);
    assert_ne!(alone[0], alone[1]);
}

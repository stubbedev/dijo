use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use super::DOCUMENTS;

/// An `dijo serve` process listening on a free local port, killed when dropped. Its standard
/// error is kept in a log, printed when it is dropped by a failing test.
pub struct Server {
    pub child: Child,
    pub address: String,
    log: PathBuf,
}

impl Server {
    pub fn start(args: &[&str]) -> Self {
        Self::start_with_env(args, &[])
    }

    pub fn start_with_env(args: &[&str], env: &[(&str, &str)]) -> Self {
        Self::start_program(Path::new(env!("CARGO_BIN_EXE_dijo")), args, env)
    }

    /// Starts `serve` of another build of dijo, such as the static executable.
    pub fn start_program(program: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut child = Command::new(program)
            .args(["serve", "--listen", "127.0.0.1:0"])
            .args(args)
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = std::env::temp_dir().join(format!("dijo-serve-{}.log", child.id()));
        let mut file = File::create(&log)
            .unwrap_or_else(|error| panic!("creating the server log {}: {error}", log.display()));
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        let address = loop {
            line.clear();
            assert!(
                stderr
                    .read_line(&mut line)
                    .expect("reading the server's standard error")
                    > 0,
                "the server exited before listening"
            );
            file.write_all(line.as_bytes())
                .expect("writing the server log");
            if let Some(url) = line.trim().strip_prefix("dijo: listening on http://") {
                break url.to_string();
            }
        };
        thread::spawn(move || {
            io::copy(&mut stderr, &mut file)
                .expect("copying the server's standard error to its log");
        });
        Self {
            child,
            address,
            log,
        }
    }

    pub fn connect(&self) -> TcpStream {
        connect(&self.address)
    }

    pub fn request(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Response {
        request(&self.address, method, target, headers, body)
    }

    /// Like `request`, but a body the server cut short is an answer too.
    pub fn answer(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Answer {
        read_answer(send(&self.address, method, target, headers, body))
    }

    pub fn post_file(&self, target: &str, headers: &[(&str, &str)], name: &str) -> Response {
        let body = fs::read(format!("{DOCUMENTS}/{name}")).unwrap();
        self.request("POST", target, headers, &body)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if thread::panicking() {
            match fs::read(&self.log) {
                Ok(log) => eprintln!(
                    "standard error of the server at {}:\n{}",
                    self.address,
                    String::from_utf8_lossy(&log)
                ),
                Err(error) => eprintln!("reading the server log {}: {error}", self.log.display()),
            }
        }
        let _ = fs::remove_file(&self.log);
    }
}

/// A connection to a server at `address`, which gives up on an answer after two minutes.
pub fn connect(address: &str) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .unwrap();
    stream
}

/// Sends one request to the server at `address`, on a connection of its own, and reads its
/// complete answer.
pub fn request(
    address: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response {
    read_response(send(address, method, target, headers, body))
}

fn send(
    address: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> TcpStream {
    let mut stream = connect(address);
    write_head(&mut stream, method, target, headers, body.len());
    stream
        .write_all(body)
        .unwrap_or_else(|error| panic!("sending {method} {target} to {address}: {error}"));
    stream
}

pub fn write_head(
    stream: &mut TcpStream,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    length: usize,
) {
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {length}\r\n"
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
}

#[derive(Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// What the server sent back: a status, headers and either the whole body or the part of it
/// that came before the server closed the connection, as it does when a streamed extraction
/// fails after its head was sent.
#[derive(Debug, PartialEq)]
pub enum Answer {
    Complete(Response),
    CutShort { status: u16, received: usize },
}

impl Answer {
    pub fn complete(self) -> Response {
        match self {
            Self::Complete(response) => response,
            Self::CutShort { status, received } => panic!(
                "the server answered {status} and closed the connection after {received} bytes of the body"
            ),
        }
    }
}

/// Reads an answer whose body must be complete.
pub fn read_response(stream: TcpStream) -> Response {
    read_answer(stream).complete()
}

fn read_head_line(reader: &mut impl BufRead) -> String {
    let mut line = String::new();
    let read = reader
        .read_line(&mut line)
        .expect("reading the head of the answer");
    assert!(
        read > 0,
        "the server closed the connection before the end of the head"
    );
    line
}

pub fn read_answer(stream: TcpStream) -> Answer {
    let mut reader = BufReader::new(stream);
    let status_line = read_head_line(&mut reader);
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("no status in the status line {status_line:?}"));
    let mut headers = Vec::new();
    loop {
        let line = read_head_line(&mut reader);
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .unwrap_or_else(|| panic!("no colon in the header line {line:?}"));
        headers.push((name.to_string(), value.trim().to_string()));
    }
    let cut_short = |received: usize| Answer::CutShort { status, received };
    let mut body = Vec::new();
    if header(&headers, "transfer-encoding") == Some("chunked") {
        loop {
            let mut size = String::new();
            let read = reader
                .read_line(&mut size)
                .expect("reading the size of a chunk of the body");
            if read == 0 {
                return cut_short(body.len());
            }
            let size = usize::from_str_radix(size.trim(), 16)
                .unwrap_or_else(|error| panic!("the chunk size line {size:?}: {error}"));
            if size == 0 {
                break;
            }
            let mut chunk = vec![0; size + 2];
            match reader.read_exact(&mut chunk) {
                Ok(()) => body.extend_from_slice(&chunk[..size]),
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    return cut_short(body.len());
                }
                Err(error) => panic!("reading a chunk of {size} bytes of the body: {error}"),
            }
        }
    } else {
        reader
            .read_to_end(&mut body)
            .expect("reading the body of the answer");
        let length = header(&headers, "content-length").map(|length| {
            length
                .parse::<usize>()
                .unwrap_or_else(|error| panic!("the Content-Length {length:?}: {error}"))
        });
        if length.is_some_and(|length| body.len() < length) {
            return cut_short(body.len());
        }
    }
    Answer::Complete(Response {
        status,
        headers,
        body,
    })
}

#[test]
fn answers_tell_a_complete_body_from_one_cut_short() {
    const CHUNKED: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    let cases = [
        (
            format!("{CHUNKED}5\r\nhello\r\n"),
            Answer::CutShort {
                status: 200,
                received: 5,
            },
        ),
        (
            format!("{CHUNKED}5\r\nhello\r\n6\r\nwor"),
            Answer::CutShort {
                status: 200,
                received: 5,
            },
        ),
        (
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 10\r\n\r\nabc".to_string(),
            Answer::CutShort {
                status: 500,
                received: 3,
            },
        ),
        (
            format!("{CHUNKED}5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"),
            Answer::Complete(Response {
                status: 200,
                headers: vec![("Transfer-Encoding".to_string(), "chunked".to_string())],
                body: b"hello world".to_vec(),
            }),
        ),
    ];
    for (sent, expected) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let sending = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(sent.as_bytes()).unwrap();
            sent
        });
        let answer = read_answer(connect(&address));
        let sent = sending.join().unwrap();
        assert_eq!(answer, expected, "after {sent:?}");
    }
}

//! One bounded, single-request HTTP connection per worker for the two loopback ports.
//! Routing and authorization stay with each host.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WRITE_LIMIT: Duration = Duration::from_secs(30);
const MAX_HEAD: usize = 16 * 1024;

/// Only Studio uses absolute request targets, 100-continue and draining refused uploads.
#[derive(Clone, Copy)]
pub enum Endpoint {
    Control,
    Studio { body_limit: fn(&str) -> usize, max_drained: u64 },
}

/// How many connections a port serves at once. Clones share the count, so a port served on
/// several listeners (IPv4 and IPv6) keeps one cap.
#[derive(Clone)]
pub struct Cap {
    live: Arc<AtomicUsize>,
    limit: usize,
}

impl Cap {
    pub fn new(limit: usize) -> Cap {
        Cap { live: Arc::default(), limit }
    }
}

/// A connection returns its slot on drop, even if its handler panics.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// None while all slots are taken.
    fn take(cap: &Cap) -> Option<Slot> {
        let slot = Slot(Arc::clone(&cap.live));
        (cap.live.fetch_add(1, Ordering::SeqCst) < cap.limit).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Long polls and approval waits must leave room for other calls, within `cap`.
pub fn serve(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    endpoint: Endpoint,
    cap: Cap,
    read_limit: Duration,
    handle: impl Fn(&Request, &TcpStream) -> (u16, Value) + Send + Clone + 'static,
) -> io::Result<()> {
    let (name, worker, busy) = match endpoint {
        Endpoint::Control => ("control", "control call", "Hangar is answering too many calls; try again"),
        Endpoint::Studio { .. } => ("bridge port", "bridge", "Hangar is answering too many requests; try again"),
    };
    thread::Builder::new().name(name.into()).spawn(move || {
        for stream in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else {
                // Out of sockets for a moment. Wait instead of spinning.
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            let Some(slot) = Slot::take(&cap) else {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                reply(&stream, 503, &json!({ "error": busy }));
                continue;
            };
            let handle = handle.clone();
            // The socket and slot also drop if the OS cannot start a thread.
            let _ = thread::Builder::new().name(worker.into()).spawn(move || {
                let _slot = slot;
                let deadline = Instant::now() + read_limit;
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(WRITE_LIMIT));
                match read_request(&stream, deadline, endpoint) {
                    Ok(request) => {
                        let answered = panic::catch_unwind(AssertUnwindSafe(|| handle(&request, &stream)));
                        let (status, body) = answered.unwrap_or_else(|_| (500, json!({ "error": "Internal error" })));
                        reply(&stream, status, &body);
                    }
                    Err(refused) => {
                        reply(&stream, refused.status, &json!({ "error": refused.error }));
                        if let Endpoint::Studio { max_drained, .. } = endpoint {
                            drain(&stream, refused.unread.min(max_drained), deadline);
                        }
                    }
                }
            });
        }
    })?;
    Ok(())
}

/// A request as read off its connection.
pub struct Request {
    pub post: bool,
    pub path: String,
    headers: Vec<(String, String)>,
    /// Its Content-Length, when it gave one.
    pub length: Option<usize>,
    pub body: Vec<u8>,
}

impl Request {
    /// Header `name`'s value, the name matched ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(field, _)| field.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// A request refused before its route ran: its status, why, and the bytes of its body still to
/// come, read and thrown away after the answer so the client reads it.
struct Refused {
    status: u16,
    error: String,
    unread: u64,
}

impl Refused {
    fn new(status: u16, error: &str) -> Refused {
        Refused { status, error: error.into(), unread: 0 }
    }
}

/// Reads one request off `stream` by `deadline`: its head, then a body of its Content-Length, at
/// most what its route takes, refused 413 before any of it is read.
fn read_request(mut stream: &TcpStream, deadline: Instant, endpoint: Endpoint) -> Result<Request, Refused> {
    let mut data = Vec::new();
    let mut chunk = vec![0; 16 * 1024];
    let end = loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if data.len() > MAX_HEAD {
            return Err(Refused::new(431, "Request head is too large"));
        }
        let read = read_by(stream, &mut chunk, deadline)?;
        data.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&data[..end]);
    let mut lines = head.split("\r\n");
    let mut start = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (start.next().unwrap_or_default(), start.next().unwrap_or_default());
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    let (path, limit) = match endpoint {
        Endpoint::Control => (target, crate::MAX_BODY),
        Endpoint::Studio { body_limit, .. } => {
            let path = request_path(target);
            (path, body_limit(path.trim_matches('/').split('/').next().unwrap_or_default()))
        }
    };
    let mut request = Request { post: method == "POST", path: path.into(), headers, length: None, body: Vec::new() };
    if request.header("Transfer-Encoding").is_some() {
        return Err(Refused::new(411, "Send the body with a Content-Length"));
    }
    let length = match request.header("Content-Length") {
        Some(length) => length.parse::<u64>().map_err(|_| Refused::new(400, "Invalid Content-Length"))?,
        None => 0,
    };
    let Some(length) = usize::try_from(length).ok().filter(|length| *length <= limit) else {
        let mut refused = Refused::new(413, "Request body is too large");
        refused.unread = length.saturating_sub((data.len() - end - 4) as u64);
        return Err(refused);
    };
    request.length = request.header("Content-Length").map(|_| length);
    let mut body = data.split_off(end + 4);
    if matches!(endpoint, Endpoint::Studio { .. })
        && body.len() < length
        && request.header("Expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    while body.len() < length {
        let read = read_by(stream, &mut chunk, deadline)?;
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(length);
    request.body = body;
    Ok(request)
}

/// One read from `stream` that gives up at `deadline`. The client hanging up mid-request is an
/// error too.
fn read_by(mut stream: &TcpStream, buffer: &mut [u8], deadline: Instant) -> Result<usize, Refused> {
    let too_slow = || Refused::new(408, "The request took too long to arrive");
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(too_slow());
    }
    stream.set_read_timeout(Some(left)).map_err(|error| Refused::new(400, &error.to_string()))?;
    match stream.read(buffer) {
        Ok(0) => Err(Refused::new(400, "The connection closed mid-request")),
        Ok(read) => Ok(read),
        Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Err(too_slow()),
        Err(error) => Err(Refused::new(400, &error.to_string())),
    }
}

/// Reads and throws away up to `left` bytes of a refused body, by `deadline`.
fn drain(mut stream: &TcpStream, mut left: u64, deadline: Instant) {
    if left == 0 {
        return;
    }
    let mut chunk = vec![0; 64 * 1024];
    while left > 0 {
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() || stream.set_read_timeout(Some(wait)).is_err() {
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => left = left.saturating_sub(read as u64),
        }
    }
}

/// Sends the whole reply in one write (split writes stall on Nagle plus delayed ACKs), then ends
/// the connection's sending side.
fn reply(mut stream: &TcpStream, status: u16, body: &Value) {
    let data = body.to_string();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    );
    let _ = stream.write_all((head + &data).as_bytes()).and_then(|()| stream.flush());
    let _ = stream.shutdown(Shutdown::Write);
}

/// A request's path; HTTP/1.1 servers must also accept the absolute form a client may send.
fn request_path(target: &str) -> &str {
    match target.split_once("://") {
        Some((_, rest)) if !target.starts_with('/') => rest.find('/').map_or("", |slash| &rest[slash..]),
        _ => target,
    }
}

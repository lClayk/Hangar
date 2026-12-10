//! The host's side: a token-protected HTTP server on a random 127.0.0.1 port. It speaks just the
//! HTTP/1.1 `Client` does: one `POST /call` with a Content-Length body per connection, answered,
//! then closed.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::{self, ActionReply, ApprovalId, Call, Handler, ImportFolder, Register, SessionId, WaitApproval};
use crate::{ControlError, bridge_control_path, control_path};

/// The largest model file a call carries (instance load sends it base64). Asset kits pass 1 MB.
pub const MAX_MODEL: usize = 32 * 1024 * 1024;
/// The largest call body: long Luau, or a model file at its largest, base64, with room to spare.
pub const MAX_BODY: usize = MAX_MODEL.div_ceil(3) * 4 + 1024 * 1024;
/// How long the server holds an approval wait before answering "still waiting". Under the 60 s
/// tool timeout some MCP clients use, with room for the call around it.
pub const WAIT: Duration = Duration::from_secs(45);
/// The most connections served at once, each on a thread of its own; more are turned away with
/// 503. Agents make a handful of calls at a time, held approval waits included.
const MAX_CONNECTIONS: usize = 128;
/// How long a caller has to send its whole request, so one that stalls lets go of its connection.
const READ_LIMIT: Duration = Duration::from_secs(10);
/// How long a reply may take to send, so a caller that stops reading lets go of its connection.
const WRITE_LIMIT: Duration = Duration::from_secs(30);
/// The largest request head: the request line and headers.
const MAX_HEAD: usize = 16 * 1024;

/// Wakes held approval waits. The host makes one, gives a clone to its handler state, and calls
/// `notify` after the user decides an approval, an allowed action finishes, or a session ends.
#[derive(Clone, Default)]
pub struct Notifier(Arc<(Mutex<u64>, Condvar)>);

impl Notifier {
    pub fn notify(&self) {
        let (generation, changed) = &*self.0;
        *generation.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        changed.notify_all();
    }

    fn generation(&self) -> u64 {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sleeps until `notify` is called after generation `seen`, or `deadline` passes (false).
    fn wait_past(&self, seen: u64, deadline: Instant) -> bool {
        let (generation, changed) = &*self.0;
        let mut current = generation.lock().unwrap_or_else(PoisonError::into_inner);
        while *current == seen {
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) else {
                return false;
            };
            current = changed.wait_timeout(current, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }
}

/// The running control API. Starting writes control.json atomically; `close` removes it if it is
/// still ours.
pub struct ControlServer {
    pub port: u16,
    pub token: String,
    path: PathBuf,
    closed: Arc<AtomicBool>,
}

impl ControlServer {
    /// Serves the app's `handler`, recording the server in [`control_path`] with the bridge port the
    /// app owns, if it got one.
    pub fn start(handler: Arc<dyn Handler>, notifier: Notifier, bridge: Option<u16>) -> io::Result<ControlServer> {
        let path = control_path().ok_or_else(|| io::Error::other("No data folder"))?;
        Self::serve(handler, notifier, path, WAIT, bridge)
    }

    /// Serves the `handler` of a host other than the app that owns the bridge port `bridge`,
    /// recording the server in [`bridge_control_path`].
    pub fn start_for_bridge(handler: Arc<dyn Handler>, bridge: u16) -> io::Result<ControlServer> {
        let path = bridge_control_path(bridge).ok_or_else(|| io::Error::other("No data folder"))?;
        Self::serve(handler, Notifier::default(), path, WAIT, Some(bridge))
    }

    /// As `start`, with control.json at `path` and approval waits held up to `wait`; for tests.
    pub fn start_at(
        handler: Arc<dyn Handler>,
        notifier: Notifier,
        path: PathBuf,
        wait: Duration,
    ) -> io::Result<ControlServer> {
        Self::serve(handler, notifier, path, wait, None)
    }

    fn serve(
        handler: Arc<dyn Handler>,
        notifier: Notifier,
        path: PathBuf,
        wait: Duration,
        bridge: Option<u16>,
    ) -> io::Result<ControlServer> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let token = new_token()?;
        write_control_file(&path, port, &token, bridge)?;
        let route = Arc::new(Route { handler, notifier, token: token.clone(), wait });
        let closed = Arc::new(AtomicBool::new(false));
        // A thread per call: held approval waits and slow calls (opening Studio, a playtest, an
        // Open Cloud action) never keep quick ones such as register waiting. Callers are local
        // agents with the token, a handful at a time, so MAX_CONNECTIONS bounds the threads.
        let (stop, live) = (closed.clone(), Arc::new(AtomicUsize::new(0)));
        let accept = thread::Builder::new().name("control".into()).spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else {
                    // Out of sockets for a moment: wait instead of spinning.
                    thread::sleep(Duration::from_millis(50));
                    continue;
                };
                let Some(slot) = Slot::take(&live) else {
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    reply(&stream, 503, &json!({ "error": "Hangar is answering too many calls; try again" }));
                    continue;
                };
                let route = route.clone();
                // Not spawned (out of threads), the call's connection and slot are dropped.
                let _ = thread::Builder::new().name("control call".into()).spawn(move || {
                    let _slot = slot;
                    serve_call(stream, &route);
                });
            }
        });
        if let Err(error) = accept {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        Ok(ControlServer { port, token, path, closed })
    }

    /// Records the bridge port a host got after it started (serving it failed at first), so
    /// [`crate::Client::for_bridge`] finds the host.
    pub fn set_bridge(&self, bridge: u16) -> io::Result<()> {
        write_control_file(&self.path, self.port, &self.token, Some(bridge))
    }

    /// Stops serving (calls in progress still finish), then removes control.json unless another
    /// host has taken it over since.
    pub fn close(self) {
        self.closed.store(true, Ordering::SeqCst);
        // Wakes the accept loop, which sees `closed` and lets go of the port.
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), Duration::from_secs(1));
        let stored = std::fs::read(&self.path).ok().and_then(|data| serde_json::from_slice::<Value>(&data).ok());
        if stored.is_some_and(|info| info.get("token").and_then(Value::as_str) == Some(self.token.as_str())) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    op: String,
    #[serde(default)]
    session: Option<SessionId>,
    /// Who in the session calls (see `protocol::owner`).
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    args: Value,
}

struct Route {
    handler: Arc<dyn Handler>,
    notifier: Notifier,
    token: String,
    wait: Duration,
}

impl Route {
    /// Checks the Origin and token, then runs the call.
    fn answer(&self, request: &Request) -> Result<Value, ControlError> {
        if request.header("Origin").is_some() {
            return Err(ControlError::new("Browser requests are not allowed", 403));
        }
        let supplied = request.header("Authorization").unwrap_or_default();
        if !same_bytes(supplied.strip_prefix("Bearer ").unwrap_or(supplied).as_bytes(), self.token.as_bytes()) {
            return Err(ControlError::new("Missing or invalid token", 401));
        }
        if request.method != "POST" || request.path != "/call" {
            return Err(ControlError::new("Unknown route", 404));
        }
        let envelope: Envelope =
            serde_json::from_slice(&request.body).map_err(|error| ControlError::bad(error.to_string()))?;
        if envelope.op == Register::OP {
            return protocol::run(envelope.args, |call| self.handler.register(call));
        }
        if envelope.op == ImportFolder::OP {
            return protocol::run(envelope.args, |call| self.handler.import(call));
        }
        let session = envelope.session.ok_or_else(|| ControlError::bad("Pass session"))?;
        if envelope.op == WaitApproval::OP {
            return protocol::run(envelope.args, |call: WaitApproval| self.wait(session, call.approval));
        }
        if envelope.owner.as_deref().is_some_and(|owner| !protocol::valid_owner(owner)) {
            let error = format!("owner takes 1 to {} letters, digits, - and _.", protocol::MAX_OWNER);
            return Err(ControlError::bad(error));
        }
        protocol::with_owner(envelope.owner, || {
            protocol::dispatch(&*self.handler, session, &envelope.op, envelope.args)
        })
        .unwrap_or_else(|| Err(ControlError::new(format!("Unknown call {}", envelope.op), 404)))
    }

    /// Asks the handler until the approval settles or the wait limit passes, sleeping between
    /// notifications. Still pending or running at the limit answers so: the agent calls again.
    fn wait(&self, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError> {
        let deadline = Instant::now() + self.wait;
        loop {
            let seen = self.notifier.generation();
            let reply = self.handler.approval(session, approval)?;
            let waiting = matches!(reply, ActionReply::Pending { .. } | ActionReply::Running { .. });
            if !waiting || !self.notifier.wait_past(seen, deadline) {
                return Ok(reply);
            }
        }
    }
}

/// One of the MAX_CONNECTIONS a call's connection holds, given back when dropped, however its
/// thread ends.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// A slot, or None while all MAX_CONNECTIONS are taken.
    fn take(live: &Arc<AtomicUsize>) -> Option<Slot> {
        let slot = Slot(live.clone());
        (live.fetch_add(1, Ordering::SeqCst) < MAX_CONNECTIONS).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A call as read off its connection.
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    /// Header `name`'s value, the name matched ignoring case.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(field, _)| field.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// Reads one call off `stream`, answers it, and closes the connection.
fn serve_call(stream: TcpStream, route: &Route) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(WRITE_LIMIT));
    let answered = read_request(&stream, Instant::now() + READ_LIMIT).and_then(|request| {
        // A panicking handler fails its call, not the server.
        panic::catch_unwind(AssertUnwindSafe(|| route.answer(&request)))
            .unwrap_or_else(|_| Err(ControlError::new("Internal error", 500)))
    });
    match answered {
        Ok(body) => reply(&stream, 200, &body),
        Err(error) => reply(&stream, error.status, &json!({ "error": error.message })),
    }
}

/// Reads one request off `stream` by `deadline`: its head, then a body of its Content-Length. A
/// Content-Length past MAX_BODY is refused before any of the body is read.
fn read_request(stream: &TcpStream, deadline: Instant) -> Result<Request, ControlError> {
    let mut data: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    let end = loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if data.len() > MAX_HEAD {
            return Err(ControlError::new("Request head is too large", 431));
        }
        let read = read_by(stream, &mut chunk, deadline)?;
        data.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut start = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (start.next().unwrap_or_default().to_string(), start.next().unwrap_or_default().to_string());
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    let mut request = Request { method, path, headers, body: Vec::new() };
    if request.header("Transfer-Encoding").is_some() {
        return Err(ControlError::new("Send the body with a Content-Length", 411));
    }
    let length = match request.header("Content-Length") {
        Some(length) => length.parse::<u64>().map_err(|_| ControlError::bad("Invalid Content-Length"))?,
        None => 0,
    };
    let length = usize::try_from(length).ok().filter(|length| *length <= MAX_BODY);
    let length = length.ok_or_else(|| ControlError::new("Request body is too large", 413))?;
    let mut body = data.split_off(end + 4);
    while body.len() < length {
        let read = read_by(stream, &mut chunk, deadline)?;
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(length);
    request.body = body;
    Ok(request)
}

/// One read from `stream` that gives up at `deadline`. The caller hanging up mid-request is an
/// error too.
fn read_by(mut stream: &TcpStream, buffer: &mut [u8], deadline: Instant) -> Result<usize, ControlError> {
    let too_slow = || ControlError::new("The request took too long to arrive", 408);
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(too_slow());
    }
    stream.set_read_timeout(Some(left)).map_err(|error| ControlError::bad(error.to_string()))?;
    match stream.read(buffer) {
        Ok(0) => Err(ControlError::bad("The connection closed mid-request")),
        Ok(read) => Ok(read),
        Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Err(too_slow()),
        Err(error) => Err(ControlError::bad(error.to_string())),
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

/// Compares without stopping at the first difference, so timing does not reveal the token.
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |difference, (x, y)| difference | (x ^ y)) == 0
}

/// 32 random bytes as hex.
fn new_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn write_control_file(path: &std::path::Path, port: u16, token: &str, bridge: Option<u16>) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("Invalid data folder"))?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new().prefix("control-").suffix(".tmp").tempfile_in(dir)?;
    let info = json!({ "port": port, "token": token, "pid": std::process::id(), "bridge": bridge });
    serde_json::to_writer(&mut file, &info)?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;
    use crate::{Client, ClientError, ClientInfo, Env};

    fn register() -> Register {
        Register {
            client: ClientInfo { name: "codex".into(), version: "1".into() },
            cwd: "C:/MyGame".into(),
            pid: 1,
            resume: None,
            game: None,
        }
    }

    #[test]
    fn calls_need_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        let server =
            ControlServer::start_at(Arc::new(Fake::default()), Notifier::default(), path.clone(), WAIT).unwrap();
        let client = Client::new(path.clone());
        assert_eq!(client.call(None, &register()).unwrap().workspace, "MyGame");
        // `import` needs no session; a host without it says so, and hangar-sync falls back.
        let import = ImportFolder { folder: "C:/MyGame/Lobby".into(), name: "Lobby".into(), studio: None };
        match client.call(None, &import) {
            Err(ClientError::Refused(error)) => assert_eq!(error.status, 404),
            other => panic!("{other:?}"),
        }

        // A bridge port served after the start is recorded, and the server still answers.
        server.set_bridge(34_872).unwrap();
        let info: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((info["bridge"].as_u64(), info["token"].as_str()), (Some(34_872), Some(server.token.as_str())));
        assert_eq!(client.call(None, &register()).unwrap().workspace, "MyGame");

        std::fs::write(&path, json!({"port": server.port, "token": "wrong"}).to_string()).unwrap();
        match client.call(None, &register()) {
            Err(ClientError::Refused(error)) => assert_eq!(error.status, 401),
            other => panic!("{other:?}"),
        }
        server.close();

        // A control file left by a host that crashed: nothing listens on its port. Windows takes
        // 2 s to refuse a connection there; the client gives up sooner.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        std::fs::write(&path, json!({"port": port, "token": "stale"}).to_string()).unwrap();
        let started = Instant::now();
        assert!(matches!(client.call(None, &register()), Err(ClientError::NotRunning)));
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn oversized_bodies_and_extra_connections_are_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        let server =
            ControlServer::start_at(Arc::new(Fake::default()), Notifier::default(), path.clone(), WAIT).unwrap();
        let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).unwrap();
        let status = |mut stream: TcpStream| {
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reply = String::new();
            let _ = stream.read_to_string(&mut reply);
            reply.split(' ').nth(1).unwrap_or_default().to_string()
        };

        // Answered without waiting for a body that never comes.
        let mut huge = connect();
        huge.write_all(b"POST /call HTTP/1.1\r\nContent-Length: 999999999999\r\n\r\n").unwrap();
        assert_eq!(status(huge), "413");

        // Past the cap a connection is turned away, and once the others close calls work again.
        let idle: Vec<TcpStream> = (0..MAX_CONNECTIONS).map(|_| connect()).collect();
        assert_eq!(status(connect()), "503");
        drop(idle);
        let client = Client::new(path);
        let deadline = Instant::now() + Duration::from_secs(5);
        while client.call(None, &register()).is_err() {
            assert!(Instant::now() < deadline, "the closed connections' slots were never given back");
            thread::sleep(Duration::from_millis(50));
        }
        server.close();
    }

    #[test]
    fn approval_waits_answer_still_waiting_at_the_limit_and_wake_on_notify() {
        let dir = tempfile::tempdir().unwrap();
        let (short_path, long_path) = (dir.path().join("short.json"), dir.path().join("long.json"));
        let fake = Arc::new(Fake::default());
        let notifier = Notifier::default();
        let limit = Duration::from_millis(200);
        let short = ControlServer::start_at(fake.clone(), notifier.clone(), short_path.clone(), limit).unwrap();
        let long = ControlServer::start_at(fake.clone(), notifier.clone(), long_path.clone(), WAIT).unwrap();
        let session = Some(SessionId(1));
        let wait = WaitApproval { approval: ApprovalId(7) };

        let started = Instant::now();
        let reply = Client::new(short_path).call(session, &wait).unwrap();
        assert_eq!(reply, ActionReply::Pending { approval: ApprovalId(7) });
        assert!(started.elapsed() >= limit);

        // A decision made while the wait is held ends it at the notify, not the limit.
        let decide = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            *fake.decided.lock().unwrap() = Some(ActionReply::Done { env: Env::Live, result: json!("ok") });
            notifier.notify();
        });
        let started = Instant::now();
        let reply = Client::new(long_path).call(session, &wait).unwrap();
        assert_eq!(reply, ActionReply::Done { env: Env::Live, result: json!("ok") });
        assert!(started.elapsed() < Duration::from_secs(5));
        decide.join().unwrap();
        short.close();
        long.close();
    }
}

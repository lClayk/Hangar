//! The host's side: a token-protected HTTP server on a random 127.0.0.1 port. It speaks just the
//! HTTP/1.1 `Client` does: one `POST /call` with a Content-Length body per connection, answered,
//! then closed.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{self, Endpoint, Request};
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
        let cap = http::Cap::new(MAX_CONNECTIONS);
        let accept = http::serve(listener, closed.clone(), Endpoint::Control, cap, READ_LIMIT, move |request, _| {
            match route.answer(request) {
                Ok(body) => (200, body),
                Err(error) => (error.status, json!({ "error": error.message })),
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
    session: Option<SessionId>,
    /// Who in the session calls (see `protocol::owner`).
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
        if !request.post || request.path != "/call" {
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
        self.handler.calling(session, true);
        let _ended = Ended(&*self.handler, session);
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

/// Tells the handler a session's call ended (`Handler::calling`) when dropped, also when the call
/// failed or panicked.
struct Ended<'a>(&'a dyn Handler, SessionId);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.calling(self.1, false);
    }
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
    use std::io::{Read, Write};
    use std::thread;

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

        // The control API only accepts the exact /call path, even with a valid token.
        let mut absolute = connect();
        write!(absolute, "POST http://localhost/call HTTP/1.1\r\nAuthorization: Bearer {}\r\n\r\n", server.token)
            .unwrap();
        assert_eq!(status(absolute), "404");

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

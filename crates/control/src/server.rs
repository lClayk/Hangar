//! The host's side: a token-protected HTTP server on a random 127.0.0.1 port.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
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
    server: Arc<tiny_http::Server>,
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
        let server = Arc::new(tiny_http::Server::from_listener(listener, None).map_err(io::Error::other)?);
        let token = new_token()?;
        let route = Arc::new(Route { handler, notifier, token: token.clone(), wait });
        // A thread per call: held approval waits and slow calls (opening Studio, a playtest, an
        // Open Cloud action) never keep quick ones such as register waiting. Callers are local
        // agents with the token, a handful at a time.
        let accept = server.clone();
        thread::Builder::new().name("control".into()).spawn(move || {
            while let Ok(mut request) = accept.recv() {
                let route = route.clone();
                thread::spawn(move || {
                    // A panicking handler fails its call, not the server.
                    let answered = panic::catch_unwind(AssertUnwindSafe(|| route.answer(&mut request)));
                    let (status, body) = match answered {
                        Ok(Ok(reply)) => (200, reply),
                        Ok(Err(error)) => (error.status, json!({ "error": error.message })),
                        Err(_) => (500, json!({ "error": "Internal error" })),
                    };
                    reply(request, status, &body);
                });
            }
        })?;
        write_control_file(&path, port, &token, bridge)?;
        Ok(ControlServer { port, token, path, server })
    }

    /// Stops serving (calls in progress still finish), then removes control.json unless another
    /// host has taken it over since.
    pub fn close(self) {
        self.server.unblock();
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
    fn answer(&self, request: &mut tiny_http::Request) -> Result<Value, ControlError> {
        if header(request, "Origin").is_some() {
            return Err(ControlError::new("Browser requests are not allowed", 403));
        }
        let supplied = header(request, "Authorization").unwrap_or_default();
        if !same_bytes(supplied.strip_prefix("Bearer ").unwrap_or(supplied).as_bytes(), self.token.as_bytes()) {
            return Err(ControlError::new("Missing or invalid token", 401));
        }
        if *request.method() != tiny_http::Method::Post || request.url() != "/call" {
            return Err(ControlError::new("Unknown route", 404));
        }
        let envelope: Envelope =
            serde_json::from_slice(&body(request)?).map_err(|error| ControlError::bad(error.to_string()))?;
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

/// The request's body, at most MAX_BODY bytes.
fn body(request: &mut tiny_http::Request) -> Result<Vec<u8>, ControlError> {
    if request.body_length().is_some_and(|length| length > MAX_BODY) {
        return Err(ControlError::new("Request body is too large", 413));
    }
    let mut data = Vec::new();
    request
        .as_reader()
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|error| ControlError::bad(error.to_string()))?;
    if data.len() > MAX_BODY {
        return Err(ControlError::new("Request body is too large", 413));
    }
    Ok(data)
}

/// Sends the whole reply in one write; split writes stall on Nagle plus delayed ACKs.
fn reply(request: tiny_http::Request, status: u16, body: &Value) {
    let data = body.to_string();
    let reason = tiny_http::StatusCode(status).default_reason_phrase();
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    );
    let mut writer = request.into_writer();
    let _ = writer.write_all((head + &data).as_bytes()).and_then(|()| writer.flush());
}

fn header<'a>(request: &'a tiny_http::Request, name: &'static str) -> Option<&'a str> {
    request.headers().iter().find(|header| header.field.equiv(name)).map(|header| header.value.as_str())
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

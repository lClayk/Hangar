//! The bridge port: a tokenless HTTP server on 127.0.0.1 that Hangar's bridge plugin in Studio polls,
//! BRIDGE_PORT unless the host picks another. Ported from Rojo Manager's auto-connect server, on its
//! own port so both apps run side by side. Everything arriving here is untrusted: any local program
//! can send it.
//!
//! - POST /activate     whether a token from a place file is one the host issued (once each)
//! - POST /serves       whether an Edit Studio connects on its own as it loads (see `Host::connects_studios`),
//!   or a playtest's server starts its bridge: when its Edit Studio's is connected here
//! - POST /bridge/<id>  a bridge's poll; held until a command or a sync for it, or BRIDGE_HOLD
//! - POST /wake/<id>    what a bridge reports changed: end its held poll now, so its next one says so
//! - POST /output       new lines of Studio's Output
//! - POST /changes/<id> edits made in a bridge's Studio, written back to files (see docs/sync.md)
//! - POST /upload/<id>  a command's large result (an export, a render), kept until taken
//! - POST /removed/<id> copies of instances Rojo is removing from a bridge's Studio, for a backup
//! - POST /selection/<id> what is selected in a bridge's Studio, when it changes
//! - POST /resolve/<id> the widget's Use files or Keep Studio, for every divergence of its Studio
//! - POST /disconnect/<id> the widget's Disconnect: forget the bridge now
//! - POST /open/<id>    a synced script the user opened in a bridge's Studio, opened in their editor
//!   instead when the host does (see `Host::open_script`); 404 when it does not
//! - GET  /keep-cursor  whether the playtest asking keeps the user's cursor (see `Host::keep_cursor`), for
//!   bridges before WAKE_BRIDGE; a newer playtest server reads it from its poll answers

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{Connection, Keep, Server};

/// The bridge's default port, the Hangar app's and hangar-sync serve's alike, so one plugin finds
/// whichever runs. Rojo Manager's is 34871.
pub const BRIDGE_PORT: u16 = 34881;
/// Requests that carry little: Output, a selection, a token.
const MAX_BODY: usize = 1024 * 1024;
/// Studio's changes can carry models of what was added; the bridge splits batches larger than this.
/// A poll can as well: a command's result, such as a long script's source or a find and replace
/// across many scripts.
const MAX_CHANGES_BODY: usize = 32 * 1024 * 1024;
/// Connections served at once, each on a thread of its own that ends with it: every polling bridge
/// (each Edit Studio, and its playtest's server; clients never poll) holds one while its poll is
/// held, and other posts hold one for a moment. Past it a connection is answered 503, and the
/// bridge asks again a few seconds later.
const MAX_CONNECTIONS: usize = 256;
/// How long a request may take to arrive, head and body: a connection that stalls (half-open, or
/// a body that never comes) is answered 408 then, so it never holds its thread for good.
const READ_LIMIT: Duration = Duration::from_secs(30);
const WRITE_LIMIT: Duration = Duration::from_secs(30);
const MAX_HEAD: usize = 16 * 1024;
/// The most of a refused body read and thrown away, so its client still reads the refusal.
const MAX_DRAINED: u64 = 4 * MAX_CHANGES_BODY as u64;

/// The DataModel a bridge runs in: Edit mode, a playtest's server, or a playtest's client. A client
/// cannot make HTTP requests: it never polls, and its Output arrives through its server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Context {
    #[default]
    Edit,
    Server,
    Client,
}

/// A line's MessageType, least severe first; the bridge sends it lowercase, as core names it.
pub use hangar_core::Level;

/// A bridge's poll: its DataModel, its place (an unpublished place by its file name), what it says
/// of itself, the result of the command the previous poll handed it, seconds since something last
/// happened in its Studio, and how Hangar sync went (see docs/sync.md).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Poll {
    pub place_id: u64,
    #[serde(default)]
    pub place_name: Option<String>,
    #[serde(default)]
    pub context: Context,
    /// Bridges before 4 call it `rojo`.
    #[serde(default, alias = "rojo", deserialize_with = "Reported::effective")]
    pub status: Reported,
    #[serde(default)]
    pub result: Option<CommandResult>,
    #[serde(default)]
    pub idle: Option<u64>,
    /// The last revision it applied since its last hydrate.
    #[serde(default)]
    pub synced: Option<u64>,
    /// Why the last sync or hydrate it was handed failed; that sync was undone.
    #[serde(default)]
    pub sync_error: Option<String>,
    /// Why its map can no longer be trusted, so it must match the tree again: Hangar's answer to
    /// its edits was lost, or an undo took back a Hangar sync step (bridge 20).
    #[serde(default)]
    pub rematch: Option<String>,
    /// How the last hydrate matched.
    #[serde(default)]
    pub hydrated: Option<Hydrated>,
    /// Where the last hydrate found Studio and files apart (bridge 5).
    #[serde(default)]
    pub diverged: Option<Diverged>,
    /// Its GameId: the universe of a published place (bridge 6).
    #[serde(default)]
    pub game_id: Option<u64>,
    /// Team Create: the user whose Studio holds the sync lock, when it is not this one (bridge 6).
    #[serde(default)]
    pub locked_by: Option<String>,
    /// Edit mode: the keepCursor of the last answer it took (bridge 16).
    #[serde(default)]
    pub keep_cursor: Option<bool>,
}

/// What is selected in a bridge's Studio: the ids of synced instances, and the paths of others.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct Selection {
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub others: Vec<String>,
}

/// Where a hydrate found Studio and files apart: scripts whose Source differs, Hangar's instances
/// Studio lacks, and Studio-only instances where files own the children.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
pub struct Diverged {
    #[serde(default)]
    pub differs: Vec<String>,
    #[serde(default)]
    pub details: Vec<Difference>,
    #[serde(default)]
    pub missing: Vec<String>,
    #[serde(default)]
    pub extra: Vec<Extra>,
    /// A list stopped at the bridge's cap, so more remain than it names (bridge 20): Hangar matches
    /// the Studio again once the listed ones are resolved.
    #[serde(default)]
    pub capped: bool,
}

/// One example per differing instance. Studio omits text, source and attribute values.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Difference {
    pub id: String,
    pub property: String,
    pub studio: Option<String>,
}

/// A Studio-only instance, by the key the bridge gave it until its next hydrate.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Extra {
    pub key: String,
    pub parent: String,
    pub name: String,
    pub class_name: String,
}

/// Edits made in a bridge's Studio: the last revision it applied, and the changes (see
/// `hangar_sync::Change::from_json`), checked one by one.
#[derive(Debug, Deserialize)]
pub(crate) struct Changes {
    #[serde(default)]
    pub synced: Option<u64>,
    pub changes: Vec<Value>,
}

/// What a bridge says of itself: its version, the playtest its Studio runs, and other sync tools there.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reported {
    /// Its version, as `effective_version` counts it once read from a poll.
    #[serde(default)]
    pub bridge: Option<u32>,
    /// Its build id (bridge 21; see BRIDGE_BUILD).
    #[serde(default)]
    pub build: Option<String>,
    /// It said BRIDGE_VERSION but is another build of it, so `bridge` counts it as one older.
    #[serde(skip)]
    pub older_build: bool,
    /// The playtest an Edit bridge started, "play", "run" or "multi", or "studio" for one the user
    /// started in Studio (bridge 20).
    #[serde(default)]
    pub playtest: Option<String>,
    /// That playtest's players; a playtest server's bridge reports how many are in it now (bridge 20).
    #[serde(default)]
    pub players: Option<u64>,
    /// Why the playtest an Edit bridge was last asked to start did not start (bridge 20).
    #[serde(default)]
    pub playtest_error: Option<String>,
    /// Where Rojo stands in its Studio, when its plugin has HangarRojo (bridge 13).
    #[serde(default)]
    pub rojo: Option<RojoLink>,
    /// Another tool that wrote to its Studio in the last minutes (bridge 13).
    #[serde(default)]
    pub other_sync: Option<SyncTool>,
}

impl Reported {
    /// Read what a bridge says, with its version as the one it counts as: another build of
    /// BRIDGE_VERSION than this Hangar's takes only what the version before it takes.
    fn effective<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let mut reported = Self::deserialize(from)?;
        let (said, build) = (reported.bridge, reported.build.as_deref());
        reported.bridge = said.map(|version| crate::plugin::effective_version(version, build));
        reported.older_build = reported.bridge != said;
        Ok(reported)
    }

    /// The version it said, for what every build of a version does (see `Server::studio_only`).
    pub fn said(&self) -> Option<u32> {
        self.bridge.map(|version| version + u32::from(self.older_build))
    }

    /// The bridge it runs, as a message names it: "bridge 20", or "an older build of bridge 21",
    /// never the version it counts as while its plugin says another.
    pub fn runs(&self) -> String {
        match (self.bridge.unwrap_or(0), self.said()) {
            (_, Some(said)) if self.older_build => format!("an older build of bridge {said}"),
            (0, _) => "bridge 0 (too old to report one)".into(),
            (version, _) => format!("bridge {version}"),
        }
    }
}

/// A sync tool the bridge recognizes by its steps in Studio's undo history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncTool {
    Rojo,
    Argon,
}

pub use hangar_core::RojoState;

/// Where Rojo stands in a Studio, as HangarRojo says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RojoLink {
    pub state: RojoState,
    /// The server its session is with.
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub error: Option<String>,
    /// What accepting its first sync would do, while it waits for that (HangarRojo 3).
    #[serde(default, deserialize_with = "hangar_core::RojoPending::lenient")]
    pub pending: Option<hangar_core::RojoPending>,
}

/// Instances Rojo removed from a Studio that were only there, copied just before (bridge 15).
#[derive(Debug, Deserialize)]
pub struct Removed {
    /// Their full names ("Workspace.Map"), and those that could not be copied.
    pub paths: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<String>,
    /// The copies, as a base64 binary model; or why there are none.
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// A hydrate's outcome, in subtrees: Hangar's nodes it matched and lacks, and Studio-only children
/// of matched instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Hydrated {
    pub matched: u64,
    pub missing: u64,
    pub extra: u64,
}

/// A bridge asking whether to connect as it loads. Bridges before playtests asked send no context.
#[derive(Debug, Default, Deserialize)]
struct Serves {
    #[serde(default, rename = "placeId")]
    place_id: u64,
    #[serde(default)]
    context: Context,
}

/// A bridge asking to activate with the token it found in its place file.
#[derive(Debug, Deserialize)]
struct Activate {
    token: String,
}

/// A synced script the user opened in a bridge's Studio, by its Hangar id.
#[derive(Debug, Deserialize)]
struct OpenScript {
    id: String,
}

/// The widget's pick for every divergence of its Studio.
#[derive(Debug, Deserialize)]
struct Resolve {
    keep: Keep,
}

/// A command's outcome: its return value, or the error message when not `ok`.
#[derive(Debug, Deserialize)]
pub struct CommandResult {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub value: Value,
}

/// New lines of Studio's Output, as a bridge in one DataModel sends them.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputBatch {
    pub place_id: u64,
    #[serde(default)]
    pub place_name: Option<String>,
    pub context: Context,
    pub lines: Vec<ReportedLine>,
}

#[derive(Debug, Deserialize)]
pub struct ReportedLine {
    pub text: String,
    pub kind: Level,
}

/// The running bridge port; dropping it stops serving (requests in progress still finish).
pub(crate) struct BridgePort {
    port: u16,
    closed: Arc<AtomicBool>,
}

impl Drop for BridgePort {
    /// Stops accepting without waiting: a connection of its own wakes the accept loop, which sees
    /// the flag and lets the port go.
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
    }
}

/// One of the MAX_CONNECTIONS a connection holds, given back when dropped, however its thread ends.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// A slot, or None while all MAX_CONNECTIONS are taken.
    fn take(live: &Arc<AtomicUsize>) -> Option<Slot> {
        let slot = Slot(Arc::clone(live));
        (live.fetch_add(1, Ordering::SeqCst) < MAX_CONNECTIONS).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serve the bridges on 127.0.0.1:`port`. Fails when another program holds the port.
pub(crate) fn serve(engine: Arc<Server>, port: u16) -> io::Result<BridgePort> {
    serve_within(engine, port, READ_LIMIT)
}

/// `serve`, giving each request `read_limit` to arrive.
fn serve_within(engine: Arc<Server>, port: u16, read_limit: Duration) -> io::Result<BridgePort> {
    // std sets no SO_REUSEADDR on Windows, so binding a taken port fails here.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let closed = Arc::new(AtomicBool::new(false));
    let (stop, live) = (Arc::clone(&closed), Arc::new(AtomicUsize::new(0)));
    thread::Builder::new().name("bridge port".into()).spawn(move || {
        for stream in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else {
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            let Some(slot) = Slot::take(&live) else {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                reply(&stream, 503, &json!({ "error": "Hangar is answering too many requests; try again" }));
                continue;
            };
            let engine = Arc::clone(&engine);
            let _ = thread::Builder::new().name("bridge".into()).spawn(move || {
                let _slot = slot;
                serve_request(&engine, port, &stream, Instant::now() + read_limit);
            });
        }
    })?;
    Ok(BridgePort { port, closed })
}

/// A request as read off its connection.
struct Request {
    post: bool,
    path: String,
    headers: Vec<(String, String)>,
    /// Its Content-Length, when it gave one.
    length: Option<usize>,
    body: Vec<u8>,
    /// The client's address, for `Connection`.
    peer: Option<SocketAddr>,
}

impl Request {
    /// Header `name`'s value, the name matched ignoring case.
    fn header(&self, name: &str) -> Option<&str> {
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

/// Reads one request off `stream` by `deadline`, answers it, and closes the connection.
fn serve_request(engine: &Arc<Server>, port: u16, stream: &TcpStream, deadline: Instant) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(WRITE_LIMIT));
    match read_request(stream, deadline) {
        Ok(request) => {
            // A panicking handler fails its request, not the port.
            let answered = panic::catch_unwind(AssertUnwindSafe(|| route(engine, port, &request, stream)));
            let (status, body) = answered.unwrap_or_else(|_| (500, json!({ "error": "Internal error" })));
            reply(stream, status, &body);
        }
        Err(refused) => {
            reply(stream, refused.status, &json!({ "error": refused.error }));
            drain(stream, refused.unread.min(MAX_DRAINED), deadline);
        }
    }
}

/// The most a route's body may hold.
fn body_limit(route: &str) -> usize {
    match route {
        "changes" | "upload" | "removed" | "bridge" => MAX_CHANGES_BODY,
        _ => MAX_BODY,
    }
}

/// Reads one request off `stream` by `deadline`: its head, then a body of its Content-Length, at
/// most what its route takes (see `body_limit`), refused 413 before any of it is read.
fn read_request(mut stream: &TcpStream, deadline: Instant) -> Result<Request, Refused> {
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
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut start = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (start.next().unwrap_or_default(), start.next().unwrap_or_default());
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    let peer = stream.peer_addr().ok();
    let path = request_path(target).to_string();
    let mut request = Request { post: method == "POST", path, headers, length: None, body: Vec::new(), peer };
    if request.header("Transfer-Encoding").is_some() {
        return Err(Refused::new(411, "Send the body with a Content-Length"));
    }
    let length = match request.header("Content-Length") {
        Some(length) => length.parse::<u64>().map_err(|_| Refused::new(400, "Invalid Content-Length"))?,
        None => 0,
    };
    let route = request.path.trim_matches('/').split('/').next().unwrap_or_default();
    let Some(length) = usize::try_from(length).ok().filter(|length| *length <= body_limit(route)) else {
        let mut refused = Refused::new(413, "Request body is too large");
        refused.unread = length.saturating_sub((data.len() - end - 4) as u64);
        return Err(refused);
    };
    request.length = request.header("Content-Length").map(|_| length);
    let mut body = data.split_off(end + 4);
    if body.len() < length && request.header("Expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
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

/// Whether the client closed its end of `stream`, or the connection broke: the Studio of a held
/// poll gave up on it, crashed or closed. Looks without waiting or taking anything.
fn closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let closed = match stream.peek(&mut [0; 1]) {
        Ok(read) => read == 0,
        Err(error) => !matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted),
    };
    let _ = stream.set_nonblocking(false);
    closed
}

fn route(engine: &Arc<Server>, port: u16, request: &Request, stream: &TcpStream) -> (u16, Value) {
    // Browsers send an Origin; a web page must not reach Studio through here.
    if request.header("Origin").is_some() {
        return (404, json!({}));
    }
    let post = request.post;
    let url = request.path.trim_matches('/');
    let (route, rest) = url.split_once('/').unwrap_or((url, ""));
    let id = rest.bytes().all(|b| b.is_ascii_digit()).then(|| rest.parse::<u64>().ok()).flatten();
    let connection: Option<Connection> = request.peer.map(|client| (client.port(), port));
    let bad = |error: String| (400, json!({ "error": error }));
    match (post, route, id) {
        (true, "changes", Some(id)) => match parse::<Changes>(request) {
            Ok(changes) => (200, engine.studio_changes(id, changes)),
            Err(error) => bad(error),
        },
        (true, "upload", Some(id)) => match parse::<Value>(request) {
            Ok(upload) => {
                engine.upload(id, upload);
                (200, json!({}))
            }
            Err(error) => bad(error),
        },
        (true, "removed", Some(id)) => match parse::<Removed>(request) {
            Ok(removed) => {
                engine.host().rojo_removed(id, removed);
                (200, json!({}))
            }
            Err(error) => bad(error),
        },
        (true, "selection", Some(id)) => match parse::<Selection>(request) {
            Ok(selection) => {
                engine.report_selection(id, selection);
                (200, json!({}))
            }
            Err(error) => bad(error),
        },
        (true, "bridge", Some(id)) => match parse::<Poll>(request) {
            Ok(poll) => (200, engine.poll_bridge_while(id, poll, connection, &|| closed(stream))),
            Err(error) => bad(error),
        },
        (true, "resolve", Some(id)) => match parse::<Resolve>(request) {
            Ok(resolve) => match engine.resolve_bridge(id, resolve.keep) {
                Ok(message) => (200, json!({ "ok": true, "message": message })),
                Err(error) => (200, json!({ "ok": false, "message": error })),
            },
            Err(error) => bad(error),
        },
        (true, "disconnect", Some(id)) => {
            engine.disconnect(id);
            (200, json!({}))
        }
        (true, "wake", Some(id)) => {
            engine.wake(id);
            (200, json!({}))
        }
        (true, "open", Some(id)) => match parse::<OpenScript>(request) {
            Ok(open) if engine.open_script(id, &open.id) => (200, json!({})),
            Ok(_) => (404, json!({})),
            Err(error) => bad(error),
        },
        (true, "activate", None) if rest.is_empty() => match parse::<Activate>(request) {
            Ok(activate) => (200, json!({ "ok": engine.host().activate(&activate.token) })),
            Err(error) => bad(error),
        },
        // A playtest copies its place, so nothing in it says whether its Edit Studio is connected:
        // an Edit bridge of the same place (any unpublished one for an unpublished place) is.
        (true, "serves", None) if rest.is_empty() => {
            let serves = match parse::<Serves>(request).unwrap_or_default() {
                Serves { context: Context::Server, place_id } => {
                    engine.studios().iter().any(|studio| studio.place_id == place_id)
                }
                _ => engine.host().connects_studios(),
            };
            (200, json!({ "serves": serves }))
        }
        (true, "output", None) if rest.is_empty() => match parse::<OutputBatch>(request) {
            Ok(batch) => {
                engine.report_output(batch, connection);
                (200, json!({}))
            }
            Err(error) => bad(error),
        },
        (false, "keep-cursor", None) if rest.is_empty() => {
            (200, json!({ "keep": engine.host().keep_cursor(connection) }))
        }
        _ => (404, json!({})),
    }
}

/// The request's JSON body as `T` (its size was checked as it was read, see `body_limit`).
fn parse<T: serde::de::DeserializeOwned>(request: &Request) -> Result<T, String> {
    if request.length.is_none() {
        return Err("Pass a Content-Length".into());
    }
    serde_json::from_slice(&request.body).map_err(|e| e.to_string())
}

/// Sends the whole reply in one write (split writes stall on Nagle plus delayed ACKs), then ends
/// the connection's sending side.
fn reply(mut stream: &TcpStream, status: u16, body: &Value) {
    let data = body.to_string();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends `request` raw to the port and reads the reply's status line.
    fn status_of(port: u16, request: &[u8]) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let _ = stream.write_all(request);
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        String::from_utf8_lossy(&reply).lines().next().unwrap_or_default().to_string()
    }

    struct Nobody;

    impl crate::engine::Host for Nobody {
        fn name(&self) -> String {
            "test".into()
        }
        fn emit(&self, _: crate::engine::Event) {}
        fn route(&self, _: u64, _: &Poll, _: Option<Connection>) -> crate::engine::Route {
            crate::engine::Route::default()
        }
        fn route_output(&self, _: &OutputBatch, _: Option<Connection>) -> crate::engine::Route {
            crate::engine::Route::default()
        }
    }

    #[test]
    fn a_stalled_request_is_dropped_at_its_limit_and_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Server::new(dir.path().to_path_buf(), Nobody);
        let port = serve_within(engine, 0, Duration::from_millis(300)).unwrap();
        // Half-open: a head that never ends, and a body that never comes.
        let mut half = TcpStream::connect((Ipv4Addr::LOCALHOST, port.port)).unwrap();
        half.write_all(b"POST /output HTTP/1.1\r\n").unwrap();
        let stalled = b"POST /output HTTP/1.1\r\nContent-Length: 100\r\n\r\n{\"pla";
        let started = Instant::now();
        assert_eq!(status_of(port.port, b"GET /nope HTTP/1.1\r\n\r\n"), "HTTP/1.1 404 Not Found");
        assert_eq!(status_of(port.port, stalled), "HTTP/1.1 408 Request Timeout");
        assert!(started.elapsed() < Duration::from_secs(5));
        // A body larger than its route takes is refused before it is read, and the client still
        // reads why while it sends the rest.
        let mut large = format!("POST /output HTTP/1.1\r\nContent-Length: {}\r\n\r\n", 2 * MAX_BODY).into_bytes();
        large.resize(large.len() + 2 * MAX_BODY, b' ');
        assert_eq!(status_of(port.port, &large), "HTTP/1.1 413 Content Too Large");
        drop(half);
    }
}

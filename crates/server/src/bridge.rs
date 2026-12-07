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
use std::net::{Ipv4Addr, TcpListener};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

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
/// Workers answer requests one at a time, and a held poll keeps its worker for up to BRIDGE_HOLD, so
/// every polling bridge (each Edit Studio, and its playtest's server; clients never poll) holds one.
/// The pool starts with SPARE_WORKERS, grows by one whenever the last waiting worker takes a request,
/// and a worker that finishes while more than SPARE_WORKERS others wait stops: at rest, one per
/// polling bridge and a few spare. Past MAX_WORKERS (32 Studios with playtests), other requests wait
/// for a poll to end.
const SPARE_WORKERS: usize = 4;
const MAX_WORKERS: usize = 64;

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
    pub missing: Vec<String>,
    #[serde(default)]
    pub extra: Vec<Extra>,
    /// A list stopped at the bridge's cap, so more remain than it names (bridge 20): Hangar matches
    /// the Studio again once the listed ones are resolved.
    #[serde(default)]
    pub capped: bool,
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
    server: Arc<tiny_http::Server>,
}

impl Drop for BridgePort {
    /// Idle workers stop at once and busy ones after their request, without waiting here. Each
    /// unblock stays queued until a worker takes it, so one started meanwhile stops too.
    fn drop(&mut self) {
        for _ in 0..MAX_WORKERS {
            self.server.unblock();
        }
    }
}

/// The bridge port's workers: how many run, and how many wait for a request.
struct Pool {
    server: Arc<tiny_http::Server>,
    engine: Arc<Server>,
    port: u16,
    workers: AtomicUsize,
    waiting: AtomicUsize,
}

impl Pool {
    /// Start one more worker, unless MAX_WORKERS run.
    fn grow(self: &Arc<Self>) -> io::Result<()> {
        let room = |n: usize| (n < MAX_WORKERS).then_some(n + 1);
        if self.workers.fetch_update(Ordering::SeqCst, Ordering::SeqCst, room).is_err() {
            return Ok(());
        }
        let pool = Arc::clone(self);
        match thread::Builder::new().name("bridge".into()).spawn(move || pool.work()) {
            Ok(_) => Ok(()),
            Err(error) => {
                self.workers.fetch_sub(1, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    fn work(self: Arc<Self>) {
        loop {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            let request = self.server.recv();
            if self.waiting.fetch_sub(1, Ordering::SeqCst) == 1 && request.is_ok() {
                // The last waiting worker took this one: another waits for the next.
                let _ = self.grow();
            }
            let Ok(mut request) = request else { break };
            // A panicking handler fails its request, not the worker.
            let answered = panic::catch_unwind(AssertUnwindSafe(|| route(&self.engine, self.port, &mut request)));
            let (status, body) = answered.unwrap_or_else(|_| (500, json!({ "error": "Internal error" })));
            reply(request, status, &body);
            if self.waiting.load(Ordering::SeqCst) > SPARE_WORKERS {
                break;
            }
        }
        self.workers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serve the bridges on 127.0.0.1:`port`. Fails when another program holds the port.
pub(crate) fn serve(engine: Arc<Server>, port: u16) -> io::Result<BridgePort> {
    // std sets no SO_REUSEADDR on Windows, so binding a taken port fails here.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let server = Arc::new(tiny_http::Server::from_listener(listener, None).map_err(io::Error::other)?);
    let pool = Arc::new(Pool {
        server: Arc::clone(&server),
        engine,
        port,
        workers: AtomicUsize::new(0),
        waiting: AtomicUsize::new(0),
    });
    for _ in 0..SPARE_WORKERS {
        pool.grow()?;
    }
    Ok(BridgePort { server })
}

fn route(engine: &Arc<Server>, port: u16, request: &mut tiny_http::Request) -> (u16, Value) {
    // Browsers send an Origin; a web page must not reach Studio through here.
    if header(request, "Origin").is_some() {
        return (404, json!({}));
    }
    let post = *request.method() == tiny_http::Method::Post;
    let url = request_path(request).trim_matches('/').to_string();
    let (route, rest) = url.split_once('/').unwrap_or((url.as_str(), ""));
    let id = rest.bytes().all(|b| b.is_ascii_digit()).then(|| rest.parse::<u64>().ok()).flatten();
    let connection: Option<Connection> = request.remote_addr().map(|client| (client.port(), port));
    match (post, route, id) {
        (true, "changes", Some(id)) => match parse::<Changes>(request, MAX_CHANGES_BODY) {
            Ok(changes) => (200, engine.studio_changes(id, changes)),
            Err(refused) => refused.answer(),
        },
        (true, "upload", Some(id)) => match parse::<Value>(request, MAX_CHANGES_BODY) {
            Ok(upload) => {
                engine.upload(id, upload);
                (200, json!({}))
            }
            Err(refused) => refused.answer(),
        },
        (true, "removed", Some(id)) => match parse::<Removed>(request, MAX_CHANGES_BODY) {
            Ok(removed) => {
                engine.host().rojo_removed(id, removed);
                (200, json!({}))
            }
            Err(refused) => refused.answer(),
        },
        (true, "selection", Some(id)) => match parse::<Selection>(request, MAX_BODY) {
            Ok(selection) => {
                engine.report_selection(id, selection);
                (200, json!({}))
            }
            Err(refused) => refused.answer(),
        },
        (true, "bridge", Some(id)) => match parse::<Poll>(request, MAX_CHANGES_BODY) {
            Ok(poll) => (200, engine.poll_bridge(id, poll, connection)),
            Err(refused) => refused.answer(),
        },
        (true, "resolve", Some(id)) => match parse::<Resolve>(request, MAX_BODY) {
            Ok(resolve) => match engine.resolve_bridge(id, resolve.keep) {
                Ok(message) => (200, json!({ "ok": true, "message": message })),
                Err(error) => (200, json!({ "ok": false, "message": error })),
            },
            Err(refused) => refused.answer(),
        },
        (true, "disconnect", Some(id)) => {
            engine.disconnect(id);
            (200, json!({}))
        }
        (true, "wake", Some(id)) => {
            engine.wake(id);
            (200, json!({}))
        }
        (true, "open", Some(id)) => match parse::<OpenScript>(request, MAX_BODY) {
            Ok(open) if engine.open_script(id, &open.id) => (200, json!({})),
            Ok(_) => (404, json!({})),
            Err(refused) => refused.answer(),
        },
        (true, "activate", None) if rest.is_empty() => match parse::<Activate>(request, MAX_BODY) {
            Ok(activate) => (200, json!({ "ok": engine.host().activate(&activate.token) })),
            Err(refused) => refused.answer(),
        },
        // A playtest copies its place, so nothing in it says whether its Edit Studio is connected:
        // an Edit bridge of the same place (any unpublished one for an unpublished place) is.
        (true, "serves", None) if rest.is_empty() => {
            let serves = match parse::<Serves>(request, MAX_BODY).unwrap_or_default() {
                Serves { context: Context::Server, place_id } => {
                    engine.studios().iter().any(|studio| studio.place_id == place_id)
                }
                _ => engine.host().connects_studios(),
            };
            (200, json!({ "serves": serves }))
        }
        (true, "output", None) if rest.is_empty() => match parse::<OutputBatch>(request, MAX_BODY) {
            Ok(batch) => {
                engine.report_output(batch, connection);
                (200, json!({}))
            }
            Err(refused) => refused.answer(),
        },
        (false, "keep-cursor", None) if rest.is_empty() => {
            (200, json!({ "keep": engine.host().keep_cursor(connection) }))
        }
        _ => (404, json!({})),
    }
}

/// The request's JSON body as `T`; at most `max` bytes.
/// Why a request's body was refused: larger than its route takes, or not what it takes.
enum Refused {
    TooLarge,
    Bad(String),
}

impl Refused {
    /// The answer: 413 for a body too large, so the bridge knows to send less, else 400.
    fn answer(self) -> (u16, Value) {
        match self {
            Refused::TooLarge => (413, json!({ "error": "Request body is too large" })),
            Refused::Bad(error) => (400, json!({ "error": error })),
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(request: &mut tiny_http::Request, max: usize) -> Result<T, Refused> {
    let length = header(request, "Content-Length").and_then(|length| length.trim().parse::<usize>().ok());
    let length = length.ok_or_else(|| Refused::Bad("Pass a Content-Length".into()))?;
    if length > max {
        return Err(Refused::TooLarge);
    }
    let mut data = Vec::new();
    request.as_reader().take(length as u64).read_to_end(&mut data).map_err(|e| Refused::Bad(e.to_string()))?;
    serde_json::from_slice(&data).map_err(|e| Refused::Bad(e.to_string()))
}

/// Send the whole reply in one write; split writes stall on Nagle plus delayed ACKs.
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

/// The request's path; HTTP/1.1 servers must also accept the absolute form a client may send.
fn request_path(request: &tiny_http::Request) -> &str {
    let url = request.url();
    match url.split_once("://") {
        Some((_, rest)) if !url.starts_with('/') => rest.find('/').map_or("", |slash| &rest[slash..]),
        _ => url,
    }
}

fn header<'a>(request: &'a tiny_http::Request, name: &'static str) -> Option<&'a str> {
    request.headers().iter().find(|header| header.field.equiv(name)).map(|header| header.value.as_str())
}

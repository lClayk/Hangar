//! The bridge port: a tokenless HTTP server on localhost that Hangar's bridge plugin in Studio polls,
//! BRIDGE_PORT unless the host picks another. Ported from Rojo Manager's auto-connect server, on its
//! own port so both apps run side by side. Everything arriving here is untrusted: any local program
//! can send it. `hangar-sync serve --address` also opens it to other machines (see `Opened`), but
//! only to requests that carry its pairing code.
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

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hangar_control::http::{self, Endpoint, Request};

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

/// A bridge's poll: its DataModel, its place (an unpublished one named by its file, a published
/// one by its name, which older bridges leave out), what it says
/// of itself, the result of the command the previous poll handed it, seconds since something last
/// happened in its Studio, and how Hangar sync went (see docs/sync.md).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Poll {
    pub place_id: u64,
    pub place_name: Option<String>,
    #[serde(default)]
    pub context: Context,
    /// Bridges before 4 call it `rojo`.
    #[serde(default, alias = "rojo", deserialize_with = "Reported::effective")]
    pub status: Reported,
    pub result: Option<CommandResult>,
    /// From a bridge that runs several commands at once (a playtest's server, bridge 25): every result
    /// since its last poll, and the ids of the commands it still runs.
    #[serde(default)]
    pub results: Vec<CommandResult>,
    pub running: Option<Vec<u64>>,
    pub idle: Option<u64>,
    /// The last revision it applied since its last hydrate.
    pub synced: Option<u64>,
    /// Why the last sync or hydrate it was handed failed; that sync was undone.
    pub sync_error: Option<String>,
    /// Why its map can no longer be trusted, so it must match the tree again: Hangar's answer to
    /// its edits was lost, or an undo took back a Hangar sync step (bridge 20).
    pub rematch: Option<String>,
    /// How the last hydrate matched.
    pub hydrated: Option<Hydrated>,
    /// Where the last hydrate found Studio and files apart (bridge 5).
    pub diverged: Option<Diverged>,
    /// Its GameId: the universe of a published place (bridge 6).
    pub game_id: Option<u64>,
    /// Team Create: the user whose Studio holds the sync lock, when it is not this one (bridge 6).
    pub locked_by: Option<String>,
    /// Edit mode: the keepCursor of the last answer it took (bridge 16).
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
    pub synced: Option<u64>,
    pub changes: Vec<Value>,
}

/// What a bridge says of itself: its version, the playtest its Studio runs, and other sync tools there.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reported {
    /// Its version, as `effective_version` counts it once read from a poll.
    pub bridge: Option<u32>,
    /// Its build id (bridge 21; see BRIDGE_BUILD).
    pub build: Option<String>,
    /// It said BRIDGE_VERSION but is another build of it, so `bridge` counts it as one older.
    #[serde(skip)]
    pub older_build: bool,
    /// The playtest an Edit bridge started, "play", "run" or "multi", or "studio" for one the user
    /// started in Studio (bridge 20).
    pub playtest: Option<String>,
    /// That playtest's players; a playtest server's bridge reports how many are in it now (bridge 20).
    pub players: Option<u64>,
    /// Why the playtest an Edit bridge was last asked to start did not start (bridge 20).
    pub playtest_error: Option<String>,
    /// Where Rojo stands in its Studio, when its plugin has HangarRojo (bridge 13).
    pub rojo: Option<RojoLink>,
    /// Another tool that wrote to its Studio in the last minutes (bridge 13).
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
    pub port: Option<u16>,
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
    pub data: Option<String>,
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
    /// Where it listens: 127.0.0.1, and [::1] unless the machine has no IPv6, and where `Opened`
    /// names.
    addresses: Vec<SocketAddr>,
    closed: Arc<AtomicBool>,
}

impl Drop for BridgePort {
    /// Stops accepting without waiting: a connection of its own wakes each accept loop, which sees
    /// the flag and lets the port go.
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        for address in &self.addresses {
            // Windows connects nowhere at 0.0.0.0.
            let mut address = *address;
            if address.ip().is_unspecified() {
                address.set_ip(Ipv4Addr::LOCALHOST.into());
            }
            let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        }
    }
}

/// The bridge port opened to other machines, as `rojo serve --address` opens Rojo's: Studio in a VM,
/// on another computer, or outside a container. A bridge's requests read and write the project, so
/// a request from anywhere but this machine needs `code`, the pairing code serve prints, in its
/// `Hangar-Code` header; a page in a browser cannot send one.
#[derive(Debug, Clone)]
pub struct Opened {
    /// Where to listen besides localhost: an address of this machine, or 0.0.0.0 for all of them.
    pub address: Ipv4Addr,
    pub code: String,
}

/// The letters a pairing code takes: none that read alike (0 and O, 1 and I).
const CODE_LETTERS: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

impl Opened {
    /// Open the port at `address` with a new pairing code of 10 letters (50 bits).
    pub fn new(address: Ipv4Addr) -> io::Result<Opened> {
        let mut bytes = [0u8; 10];
        getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        let code = bytes.iter().map(|byte| CODE_LETTERS[usize::from(byte % 32)] as char).collect();
        Ok(Opened { address, code })
    }

    /// Whether a request from `peer` may reach the bridges: any from this machine, others only with
    /// the code, typed in any case.
    fn admits(&self, peer: Option<IpAddr>, given: Option<&str>) -> bool {
        if peer.is_some_and(|peer| peer.is_loopback()) {
            return true;
        }
        let given = given.unwrap_or_default().trim().to_ascii_uppercase();
        // Compared without stopping at the first difference, so timing does not reveal it.
        given.len() == self.code.len()
            && given.bytes().zip(self.code.bytes()).fold(0, |difference, (a, b)| difference | (a ^ b)) == 0
    }
}

/// Serve the bridges on `port` at 127.0.0.1 and [::1], and where `opened` says. Fails when another
/// program holds the port.
pub(crate) fn serve(engine: Arc<Server>, port: u16, opened: Option<Opened>) -> io::Result<BridgePort> {
    serve_within(engine, port, READ_LIMIT, opened)
}

/// `serve`, giving each request `read_limit` to arrive.
///
/// The bridge reaches Hangar at localhost, since Studio refuses HttpService requests to an IP
/// address. Studio tries localhost's IPv6 address first and waits 200 ms before IPv4, so the port
/// listens on both. A machine without IPv6 gets IPv4 alone.
fn serve_within(
    engine: Arc<Server>,
    port: u16,
    read_limit: Duration,
    opened: Option<Opened>,
) -> io::Result<BridgePort> {
    // std sets no SO_REUSEADDR on Windows, so binding a taken port fails here. 0.0.0.0 takes
    // 127.0.0.1 in, and on Linux could not listen beside it.
    let everywhere = opened.as_ref().is_some_and(|opened| opened.address.is_unspecified());
    let v4 = TcpListener::bind((if everywhere { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST }, port))?;
    let port = v4.local_addr()?.port();
    let v6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
        Ok(listener) => Some(listener),
        // Another program there would get every Studio's requests.
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
        Err(_) => None,
    };
    let elsewhere = opened.as_ref().map(|opened| opened.address).filter(|address| !address.is_unspecified());
    let elsewhere =
        elsewhere.filter(|address| !address.is_loopback()).map(|address| TcpListener::bind((address, port)));
    let elsewhere = elsewhere.transpose()?;
    let opened = opened.map(Arc::new);
    let endpoint = Endpoint::Studio { body_limit, max_drained: MAX_DRAINED };
    // Made first, so a listener that fails to start stops the one already serving as it drops.
    let mut served = BridgePort { addresses: Vec::new(), closed: Arc::new(AtomicBool::new(false)) };
    // One cap for both listeners.
    let cap = http::Cap::new(MAX_CONNECTIONS);
    for listener in std::iter::once(v4).chain(v6).chain(elsewhere) {
        let address = listener.local_addr()?;
        let engine = Arc::clone(&engine);
        let closed = served.closed.clone();
        let opened = opened.clone();
        http::serve(listener, closed, endpoint, cap.clone(), read_limit, move |request, stream| {
            let peer = stream.peer_addr().ok().map(|peer| peer.ip());
            // Only localhost listens without `Opened`, but a peer never checked is never let in.
            if !opened.as_deref().map_or(peer.is_some_and(|peer| peer.is_loopback()), |opened| {
                opened.admits(peer, request.header("Hangar-Code"))
            }) {
                return (403, json!({ "error": REFUSED_CODE }));
            }
            route(&engine, port, request, stream).unwrap_or_else(|error| (400, json!({ "error": error })))
        })?;
        served.addresses.push(address);
    }
    Ok(served)
}

const REFUSED_CODE: &str =
    "Hangar refused this Studio: it is on another machine, and its pairing code is missing or wrong.";

/// The most a route's body may hold.
fn body_limit(route: &str) -> usize {
    match route {
        "changes" | "upload" | "removed" | "bridge" => MAX_CHANGES_BODY,
        _ => MAX_BODY,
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

fn route(engine: &Arc<Server>, port: u16, request: &Request, stream: &TcpStream) -> Result<(u16, Value), String> {
    // Browsers send an Origin; a web page must not reach Studio through here.
    if request.header("Origin").is_some() {
        return Ok((404, json!({})));
    }
    let post = request.post;
    let url = request.path.trim_matches('/');
    let (route, rest) = url.split_once('/').unwrap_or((url, ""));
    let id = rest.bytes().all(|b| b.is_ascii_digit()).then(|| rest.parse::<u64>().ok()).flatten();
    let connection: Option<Connection> = stream.peer_addr().ok().map(|client| (client.port(), port));
    Ok(match (post, route, id) {
        (true, "changes", Some(id)) => (200, engine.studio_changes(id, parse(request)?)),
        (true, "upload", Some(id)) => {
            engine.upload(id, parse(request)?);
            (200, json!({}))
        }
        (true, "removed", Some(id)) => {
            engine.host().rojo_removed(id, parse(request)?);
            (200, json!({}))
        }
        (true, "selection", Some(id)) => {
            engine.report_selection(id, parse(request)?);
            (200, json!({}))
        }
        (true, "bridge", Some(id)) => {
            (200, engine.poll_bridge_while(id, parse(request)?, connection, &|| closed(stream)))
        }
        (true, "resolve", Some(id)) => match engine.resolve_bridge(id, parse::<Resolve>(request)?.keep) {
            Ok(message) => (200, json!({ "ok": true, "message": message })),
            Err(error) => (200, json!({ "ok": false, "message": error })),
        },
        (true, "disconnect", Some(id)) => {
            engine.disconnect(id);
            (200, json!({}))
        }
        (true, "wake", Some(id)) => {
            engine.wake(id);
            (200, json!({}))
        }
        (true, "open", Some(id)) => {
            let opened = engine.open_script(id, &parse::<OpenScript>(request)?.id);
            (if opened { 200 } else { 404 }, json!({}))
        }
        (true, "activate", None) if rest.is_empty() => {
            let token = parse::<Activate>(request)?.token;
            (200, json!({ "ok": engine.host().activate(&token) }))
        }
        // A playtest copies its place, so nothing in it says whether its Edit Studio is connected:
        // an Edit bridge of the same place (any unpublished one for an unpublished place) is.
        (true, "serves", None) if rest.is_empty() => {
            let serves = match parse::<Serves>(request).unwrap_or_default() {
                Serves { context: Context::Server, place_id } => {
                    engine.studios().iter().any(|studio| studio.place_id == place_id)
                }
                Serves { place_id, .. } => engine.connects(place_id),
            };
            (200, json!({ "serves": serves }))
        }
        (true, "output", None) if rest.is_empty() => {
            engine.report_output(parse(request)?, connection);
            (200, json!({}))
        }
        (false, "keep-cursor", None) if rest.is_empty() => {
            (200, json!({ "keep": engine.host().keep_cursor(connection) }))
        }
        _ => (404, json!({})),
    })
}

/// The request's JSON body as `T` (its size was checked as it was read, see `body_limit`).
fn parse<T: serde::de::DeserializeOwned>(request: &Request) -> Result<T, String> {
    if request.length.is_none() {
        return Err("Pass a Content-Length".into());
    }
    serde_json::from_slice(&request.body).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::time::Instant;

    /// Sends `request` raw to the port and reads the reply's status line.
    fn status_of(port: u16, request: &[u8]) -> String {
        status_at(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), request)
    }

    fn status_at(address: SocketAddr, request: &[u8]) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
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
    fn studio_accepts_absolute_targets_but_never_a_browser_origin() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Server::new(dir.path().to_path_buf(), Nobody);
        let served = serve_within(engine, 0, READ_LIMIT, None).unwrap();
        let port = served.addresses[0].port();
        let get =
            |extra| status_of(port, format!("GET http://localhost/keep-cursor HTTP/1.1\r\n{extra}\r\n").as_bytes());
        assert_eq!(get(""), "HTTP/1.1 200 OK");
        assert_eq!(get("Origin: https://example.com\r\n"), "HTTP/1.1 404 Not Found");
        assert_eq!(status_of(port, b"POST /output HTTP/1.1\r\nContent-Length: 1\r\n\r\n{"), "HTTP/1.1 400 Bad Request");
    }

    #[test]
    fn another_machine_reaches_an_opened_port_only_with_its_pairing_code() {
        let opened = Opened::new(Ipv4Addr::UNSPECIFIED).unwrap();
        assert_eq!(opened.code.len(), 10);
        assert!(opened.code.bytes().all(|letter| CODE_LETTERS.contains(&letter)));
        let other = Some(IpAddr::from([192, 168, 1, 5]));
        assert!(opened.admits(Some(Ipv4Addr::LOCALHOST.into()), None));
        assert!(opened.admits(Some(Ipv6Addr::LOCALHOST.into()), None));
        assert!(!opened.admits(other, None));
        assert!(!opened.admits(other, Some("2345678923")));
        assert!(!opened.admits(None, Some("")));
        assert!(opened.admits(other, Some(&format!(" {} ", opened.code.to_lowercase()))));
    }

    #[test]
    fn a_port_opened_everywhere_still_answers_localhost_and_lets_go_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Server::new(dir.path().to_path_buf(), Nobody);
        let opened = Opened::new(Ipv4Addr::UNSPECIFIED).unwrap();
        let served = serve_within(Arc::clone(&engine), 0, READ_LIMIT, Some(opened)).unwrap();
        let port = served.addresses[0].port();
        assert!(served.addresses[0].ip().is_unspecified());
        assert_eq!(status_of(port, b"GET /keep-cursor HTTP/1.1\r\n\r\n"), "HTTP/1.1 200 OK");
        drop(served);
        let again = (0..50).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            serve_within(Arc::clone(&engine), port, READ_LIMIT, None).ok()
        });
        assert!(again.is_some(), "the port was let go");
    }

    /// Studio reaches localhost at [::1] first, and waits 200 ms before IPv4 when nothing is there.
    #[test]
    fn the_port_answers_on_both_loopback_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Server::new(dir.path().to_path_buf(), Nobody);
        let served = serve_within(engine, 0, READ_LIMIT, None).unwrap();
        let port = served.addresses[0].port();
        // Hosts without IPv6 (some CI containers) serve IPv4 alone.
        if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
            return;
        }
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
        assert_eq!(status_at(v6, b"GET /keep-cursor HTTP/1.1\r\n\r\n"), "HTTP/1.1 200 OK");
        assert_eq!(status_of(port, b"GET /keep-cursor HTTP/1.1\r\n\r\n"), "HTTP/1.1 200 OK");
    }

    #[test]
    fn a_stalled_request_is_dropped_at_its_limit_and_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Server::new(dir.path().to_path_buf(), Nobody);
        let served = serve_within(engine, 0, Duration::from_millis(300), None).unwrap();
        let port = served.addresses[0].port();
        // Half-open: a head that never ends, and a body that never comes.
        let mut half = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        half.write_all(b"POST /output HTTP/1.1\r\n").unwrap();
        let stalled = b"POST /output HTTP/1.1\r\nContent-Length: 100\r\n\r\n{\"pla";
        let started = Instant::now();
        assert_eq!(status_of(port, b"GET /nope HTTP/1.1\r\n\r\n"), "HTTP/1.1 404 Not Found");
        assert_eq!(status_of(port, stalled), "HTTP/1.1 408 Request Timeout");
        assert!(started.elapsed() < Duration::from_secs(5));
        // A body larger than its route takes is refused before it is read, and the client still
        // reads why while it sends the rest.
        let mut large = format!("POST /output HTTP/1.1\r\nContent-Length: {}\r\n\r\n", 2 * MAX_BODY).into_bytes();
        large.resize(large.len() + 2 * MAX_BODY, b' ');
        assert_eq!(status_of(port, &large), "HTTP/1.1 413 Content Too Large");
        drop(half);
    }
}

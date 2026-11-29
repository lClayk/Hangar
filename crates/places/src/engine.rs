//! The engine: targets (places and lanes), their Rojo servers and logs, the Studio windows Hangar
//! opens for them, and the bridges reporting from those windows. Every method can be called from any
//! thread; changes are reported through the event callback, never while a lock is held.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bridge::{self, BridgePort, Context, Level, OutputBatch, Poll};
use crate::link::Link;
use crate::procs::{self, Job};
use crate::{install, studio_process};

/// Servers take the first free port from here. Rojo Manager numbers its projects up from 34872.
pub const FIRST_PORT: u16 = 34900;
/// The longest idle close: a week.
pub const MAX_IDLE_CLOSE: u32 = 7 * 24 * 60;
/// Log lines kept per target.
const LOG_CAP: usize = 2000;
/// Output lines kept per target, and characters kept per line.
const OUTPUT_CAP: usize = 2000;
const OUTPUT_TEXT: usize = 2000;
/// A bridge polls every few seconds; one silent this long has unloaded with its Studio.
const BRIDGE_TTL: Duration = Duration::from_secs(15);
/// How long a bridge's poll waits for a command before the bridge reports again.
const BRIDGE_HOLD: Duration = Duration::from_secs(5);
/// How long agent Luau may run in Studio.
const LUAU_TIMEOUT: Duration = Duration::from_secs(60);
/// How long other bridge commands may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a new playtest's server has to report; a multiplayer one starts a Studio of its own.
const PLAYTEST_TIMEOUT: Duration = Duration::from_secs(75);
/// How long a new server has to start listening.
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a new Studio has to load and its bridge to report.
const REPORT_TIMEOUT: Duration = Duration::from_secs(180);
/// How long open_studio then waits for Rojo to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(40);
/// The longest unpublished place name kept from a bridge; Hangar's place files are much shorter.
const MAX_PLACE_NAME: usize = 255;

/// A place, or one of its lanes. Place names must be unique across workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TargetId {
    pub place: String,
    pub lane: Option<String>,
}

impl TargetId {
    pub fn place(place: &str) -> TargetId {
        TargetId { place: place.into(), lane: None }
    }

    pub fn lane(place: &str, lane: &str) -> TargetId {
        TargetId { place: place.into(), lane: Some(lane.into()) }
    }
}

impl fmt::Display for TargetId {
    /// "Lobby", or "Lobby/fix-door" for a lane.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.lane {
            Some(lane) => write!(f, "{}/{lane}", self.place),
            None => f.write_str(&self.place),
        }
    }
}

/// What a target opens in Studio: its published place, or a place file Hangar builds from its files
/// with `rojo build`. Lanes always build their own file, so each has a Studio of its own. A bridge
/// names an unpublished place by its file name, so file names are unique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StudioPlace {
    Published { place_id: u64, universe_id: u64 },
    Local { file: String },
}

impl StudioPlace {
    /// Whether this is the place a bridge reports: its PlaceId, and its file name when that is 0.
    fn matches(&self, place_id: u64, place_name: Option<&str>) -> bool {
        match self {
            StudioPlace::Published { place_id: id, .. } => *id == place_id,
            StudioPlace::Local { file } => place_id == 0 && place_name == Some(file.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerState {
    Off,
    /// `rojo serve` runs but does not answer on its port yet.
    Starting,
    /// Answering, with no Studio connected.
    Serving,
    /// Answering, with a Studio's Rojo connected.
    Connected,
}

/// A running server's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Listening,
}

impl ServerState {
    /// A target's state from its server's phase and whether a live bridge reports Rojo connected to
    /// its port. A bridge can still report a server that is gone or not answering yet.
    pub(crate) fn of(phase: Option<Phase>, connected: bool) -> ServerState {
        match phase {
            None => ServerState::Off,
            Some(Phase::Starting) => ServerState::Starting,
            Some(Phase::Listening) if connected => ServerState::Connected,
            Some(Phase::Listening) => ServerState::Serving,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StudioState {
    Closed,
    /// Hangar opened it and its bridge has not reported yet.
    Starting,
    Shown,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Playtest {
    /// A solo playtest with a player (Play).
    Play,
    /// The server only, no player (Run).
    Run,
    /// A local server and this many clients, each a Studio process of its own (1 to 8).
    Multiplayer(u8),
}

/// Everything about one target the window and agents show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The Rojo project folder: the place's own, or the lane's inside the session's working copy.
    pub folder: PathBuf,
    pub place: StudioPlace,
    /// The server's port, kept once picked.
    pub port: Option<u16>,
    pub server: ServerState,
    pub studio: StudioState,
    /// Rojo in its Studio waits for its first sync to be accepted or aborted (`answer_sync`).
    pub confirming: bool,
    pub playtest: Option<Playtest>,
    /// Minutes of nothing happening in its Studio after which Hangar closes it.
    pub idle_close: Option<u32>,
    /// The version of the bridge loaded in its Studio, once it reports.
    pub bridge: Option<u32>,
}

/// One line of a target's Rojo output, numbered within the target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub text: String,
}

/// One line of Studio's Output, numbered across all targets so a reader can ask for newer ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputLine {
    pub seq: u64,
    /// When Hangar received it.
    pub at: SystemTime,
    pub level: Level,
    pub context: Context,
    pub text: String,
}

/// The newest Output lines a reader asked for, oldest first, and the `since` for its next read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputPage {
    pub lines: Vec<OutputLine>,
    pub next: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Something in this target's `status` changed.
    Changed(TargetId),
    Log {
        target: TargetId,
        line: LogLine,
    },
    Output {
        target: TargetId,
        line: OutputLine,
    },
    /// A short message for the user, such as a crashed server or an idle Studio closed.
    Notice(String),
}

/// A Studio Hangar opened for a target; `pid` is None when Windows did not name its process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Opened {
    pid: Option<u32>,
    hidden: bool,
}

struct Server {
    child: Child,
    job: Option<Job>,
    phase: Phase,
    /// Tells this server from a later one of the same target.
    id: u64,
}

impl Server {
    /// End rojo and everything it started.
    fn end(mut self) {
        match &self.job {
            Some(job) => job.terminate(),
            None => {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
    }
}

struct Target {
    folder: PathBuf,
    project_file: String,
    place: StudioPlace,
    port: Option<u16>,
    server: Option<Server>,
    logs: VecDeque<LogLine>,
    log_seq: u64,
    output: VecDeque<OutputLine>,
    idle_close: Option<u32>,
    opened: Option<Opened>,
}

/// What a bridge last said.
struct Bridge {
    context: Context,
    /// The server its Rojo is connected to, or 0.
    port: u16,
    /// Rojo's status as the bridge describes it, with the playtest it runs.
    rojo: Value,
    seen: Instant,
    /// Its Studio process, found once through the poll's connection.
    pid: Option<u32>,
    target: Option<TargetId>,
    /// When something last happened in its Studio.
    active: Instant,
    hidden: bool,
    /// Being closed for being idle.
    closing: bool,
}

impl Bridge {
    /// What the window shows of it.
    fn shown(&self) -> (u16, bool, Option<&str>, Option<&str>, Option<&TargetId>) {
        let text = |key: &str| self.rojo.get(key).and_then(Value::as_str);
        (self.port, self.hidden, text("status"), text("playtest"), self.target.as_ref())
    }
}

#[derive(Default)]
struct State {
    targets: BTreeMap<TargetId, Target>,
    /// Each bridge's last poll, by the random id it picked when it loaded.
    bridges: HashMap<u64, Bridge>,
    /// Studio processes a thread waits on to exit.
    watched: HashSet<u32>,
    /// Studios opened before Hangar last restarted, until their target is added again.
    restored: HashMap<TargetId, Opened>,
    /// One-time tokens in the place files of Studios Hangar opens, by when they were issued.
    tokens: HashMap<String, Instant>,
    output_seq: u64,
    server_seq: u64,
    bridge_port: Option<BridgePort>,
    closing: bool,
}

impl State {
    /// The target whose place a bridge reports; the one Hangar opened in that process first.
    fn resolve(&self, place_id: u64, place_name: Option<&str>, pid: Option<u32>) -> Option<TargetId> {
        let mut matching = self.targets.iter().filter(|(_, t)| t.place.matches(place_id, place_name));
        let first = matching.clone().next().map(|(id, _)| id.clone());
        let opened = matching.find(|(_, t)| pid.is_some() && t.opened.is_some_and(|o| o.pid == pid));
        opened.map(|(id, _)| id.clone()).or(first)
    }

    /// The live bridge in a target's Studio, in `context`.
    fn bridge(&self, id: &TargetId, context: Context, link: &Link) -> Option<(u64, &Bridge)> {
        let mut found: Vec<(u64, &Bridge)> = self
            .bridges
            .iter()
            .filter(|(bridge, b)| live(**bridge, b, link) && b.context == context && b.target.as_ref() == Some(id))
            .map(|(bridge, b)| (*bridge, b))
            .collect();
        found.sort_by_key(|(_, b)| std::cmp::Reverse(b.seen));
        found.into_iter().next()
    }

    fn status(&self, id: &TargetId, link: &Link) -> Option<Status> {
        let target = self.targets.get(id)?;
        let edit = self.bridge(id, Context::Edit, link).map(|(_, b)| b);
        let phase = target.server.as_ref().map(|server| server.phase);
        let connected = target.port.is_some_and(|port| {
            self.bridges
                .iter()
                .any(|(bridge, b)| live(*bridge, b, link) && b.context == Context::Edit && b.port == port)
        });
        let studio = match (edit, target.opened) {
            (Some(bridge), _) if bridge.hidden => StudioState::Hidden,
            (Some(_), _) => StudioState::Shown,
            (None, Some(_)) => StudioState::Starting,
            (None, None) => StudioState::Closed,
        };
        let rojo = |key: &str| edit.and_then(|b| b.rojo.get(key)?.as_str().map(str::to_string));
        Some(Status {
            folder: target.folder.clone(),
            place: target.place.clone(),
            port: target.port,
            server: ServerState::of(phase, connected),
            studio,
            confirming: rojo("status").as_deref() == Some("Confirming"),
            playtest: match rojo("playtest").as_deref() {
                Some("play") => Some(Playtest::Play),
                Some("run") => Some(Playtest::Run),
                Some("multi") => {
                    let players = edit.and_then(|b| b.rojo.get("players")?.as_u64()).unwrap_or(0);
                    Some(Playtest::Multiplayer(players.min(u64::from(u8::MAX)) as u8))
                }
                _ => None,
            },
            idle_close: target.idle_close,
            bridge: edit.and_then(|b| b.rojo.get("bridge")?.as_u64()).and_then(|v| u32::try_from(v).ok()),
        })
    }

    fn target(&mut self, id: &TargetId) -> Result<&mut Target, String> {
        self.targets.get_mut(id).ok_or_else(|| missing(id))
    }

    /// The target of the Edit-mode bridge in one of `owners`, the Studio processes a playtest's
    /// DataModel may belong to (see `owners`).
    fn target_of(&self, owners: &[u32]) -> Option<TargetId> {
        let edit =
            self.bridges.values().find(|b| b.context == Context::Edit && b.pid.is_some_and(|p| owners.contains(&p)));
        edit.and_then(|b| b.target.clone())
    }
}

/// The Studio processes whose Edit-mode bridge a DataModel in `pid` belongs to: its own (a solo
/// playtest runs in its Studio's process), and for a multiplayer playtest's server or client, the
/// Studio that started it. Looked up outside the engine's lock.
fn owners(pid: Option<u32>) -> Vec<u32> {
    let Some(pid) = pid else { return Vec::new() };
    let mut owners = vec![pid, studio_process::root(pid)];
    owners.extend(procs::parent_process(pid));
    owners
}

/// A bridge polled recently, or is running a command it was handed.
fn live(id: u64, bridge: &Bridge, link: &Link) -> bool {
    bridge.seen.elapsed() < BRIDGE_TTL || link.busy(id)
}

fn missing(id: &TargetId) -> String {
    format!("No place or lane named {id}")
}

/// The first port from `first` up that `taken` does not hold.
pub(crate) fn pick_port(first: u16, taken: impl Fn(u16) -> bool) -> Option<u16> {
    (first..=u16::MAX).find(|port| !taken(*port))
}

/// Rojo prints colors; logs show plain text.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.clone().next() == Some('[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

/// FNV-1a, for short stable names derived from paths.
fn short_hash(text: &str) -> String {
    let hash = text.bytes().fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    format!("{hash:08x}")
}

/// `name` with only letters, digits and dashes, at most 40 characters.
fn file_stem(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(40).collect()
}

/// The place file Hangar builds for a target's folder: "<name>-<8 hex>.rbxl", the shape the bridge
/// recognizes, the same for the same folder every time.
fn local_file(name: &str, folder: &Path) -> String {
    let key = folder.to_string_lossy().to_lowercase().replace('/', "\\");
    format!("{}-{}.rbxl", file_stem(name), short_hash(key.trim_end_matches('\\')))
}

/// The Rojo project file in `folder`: default.project.json, else the first *.project.json.
fn project_file(folder: &Path) -> Result<String, String> {
    let mut files: Vec<String> = std::fs::read_dir(folder)
        .map_err(|e| format!("Could not read {}: {e}", folder.display()))?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".project.json"))
        .collect();
    files.sort();
    match files.iter().any(|name| name == "default.project.json") {
        true => Ok("default.project.json".into()),
        false => files.into_iter().next().ok_or_else(|| format!("{} has no Rojo project file", folder.display())),
    }
}

/// 128 random bits as hex, from the OS-seeded keys std's hash maps use.
fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let half = || {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos());
        hasher.finish()
    };
    format!("{:016x}{:016x}", half(), half())
}

/// The Creator Hub's Edit in Studio link.
fn launch_uri(place_id: u64, universe_id: u64) -> String {
    format!("roblox-studio:1+launchmode:edit+task:EditPlace+placeId:{place_id}+universeId:{universe_id}")
}

/// A Studio Hangar opened, kept in studios.json so a restart of Hangar can still close it.
#[derive(Serialize, Deserialize)]
struct SavedStudio {
    target: TargetId,
    pid: u32,
    hidden: bool,
}

pub struct Engine {
    data_dir: PathBuf,
    state: Mutex<State>,
    emit: Box<dyn Fn(Event) + Send + Sync>,
    /// Counts changes, so `wait_until` can sleep until the next one.
    changes: (Mutex<u64>, Condvar),
    /// Commands on their way to the bridges.
    link: Link,
}

impl Engine {
    /// An engine keeping its files (place files, studios.json) in `data_dir`. Nothing runs
    /// until asked; call `listen` to serve the bridges.
    pub fn new(data_dir: PathBuf, emit: impl Fn(Event) + Send + Sync + 'static) -> Arc<Engine> {
        #[cfg(windows)]
        crate::studio_sound::set_data_dir(&data_dir);
        let saved: Vec<SavedStudio> = std::fs::read(data_dir.join("studios.json"))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        let restored = saved
            .into_iter()
            .filter(|studio| procs::is_studio(studio.pid))
            .map(|studio| (studio.target, Opened { pid: Some(studio.pid), hidden: studio.hidden }))
            .collect();
        Arc::new(Engine {
            data_dir,
            state: Mutex::new(State { restored, ..State::default() }),
            emit: Box::new(emit),
            changes: (Mutex::new(0), Condvar::new()),
            link: Link::default(),
        })
    }

    /// Serve the bridges on BRIDGE_PORT, or HANGAR_BRIDGE_PORT. Fails when another program holds it.
    pub fn listen(self: &Arc<Self>) -> std::io::Result<()> {
        let port = bridge::serve(Arc::clone(self), bridge::port())?;
        self.lock().bridge_port = Some(port);
        Ok(())
    }

    /// Stop serving the bridges and stop every server. Studios stay open; studios.json lets the next
    /// start close them.
    pub fn shutdown(&self) {
        let (servers, port) = {
            let mut state = self.lock();
            state.closing = true;
            let servers: Vec<Server> = state.targets.values_mut().filter_map(|t| t.server.take()).collect();
            (servers, state.bridge_port.take())
        };
        drop(port);
        servers.into_iter().for_each(Server::end);
    }

    /// Mute hidden Studios, or stop muting them. On by default.
    pub fn set_mute_hidden(&self, on: bool) {
        #[cfg(windows)]
        crate::studio_sound::set_enabled(on);
        #[cfg(not(windows))]
        let _ = on;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn changed(&self, id: &TargetId) {
        *self.changes.0.lock().unwrap_or_else(|p| p.into_inner()) += 1;
        self.changes.1.notify_all();
        (self.emit)(Event::Changed(id.clone()));
    }

    fn notice(&self, message: String) {
        (self.emit)(Event::Notice(message));
    }

    /// Block until `done` holds or `timeout` passes; false on timeout. Checks after each change and
    /// at least every 250 ms. Costs nothing while no one waits.
    fn wait_until(&self, timeout: Duration, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = *self.changes.0.lock().unwrap_or_else(|p| p.into_inner());
            if done() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let guard = self.changes.0.lock().unwrap_or_else(|p| p.into_inner());
            let slice = (deadline - now).min(Duration::from_millis(250));
            let _ = self.changes.1.wait_timeout_while(guard, slice, |count| *count == seen);
        }
    }

    fn log(&self, id: &TargetId, text: &str) {
        let text = strip_ansi(text.trim_end());
        let line = {
            let mut state = self.lock();
            let Some(target) = state.targets.get_mut(id) else { return };
            target.log_seq += 1;
            let line = LogLine { seq: target.log_seq, text };
            if target.logs.len() == LOG_CAP {
                target.logs.pop_front();
            }
            target.logs.push_back(line.clone());
            line
        };
        (self.emit)(Event::Log { target: id.clone(), line });
    }

    // ------------------------------------------------------------- targets

    /// Add a place syncing from the Rojo project in `folder`. `published` is its (place ID, universe
    /// ID) to open in Studio; without it Studio opens a place file built from `folder`.
    pub fn add_place(&self, place: &str, folder: &Path, published: Option<(u64, u64)>) -> Result<TargetId, String> {
        if place.trim().is_empty() {
            return Err("Name the place".into());
        }
        let project_file = project_file(folder)?;
        let id = TargetId::place(place);
        let studio_place = match published {
            Some((place_id, universe_id)) => StudioPlace::Published { place_id, universe_id },
            None => StudioPlace::Local { file: local_file(place, folder) },
        };
        {
            let mut state = self.lock();
            if state.targets.contains_key(&id) {
                return Err(format!("{place} is already added"));
            }
            let opened = state.restored.remove(&id);
            state.targets.insert(id.clone(), Target::new(folder.to_path_buf(), project_file, studio_place, opened));
        }
        self.changed(&id);
        Ok(id)
    }

    /// Stop the place's server, close the Studio Hangar opened for it, and forget it. Its folder
    /// stays.
    pub fn remove_place(&self, place: &str) -> Result<(), String> {
        self.forget(&TargetId::place(place))
    }

    /// Add a lane of `place`: a target syncing from `folder`, the place's project folder inside an
    /// agent session's working copy, with a place file of its own so it gets a Studio of its own. A
    /// lane already added is kept. `serve` or `open_studio` start it.
    pub fn add_lane(&self, place: &str, lane: &str, folder: &Path) -> Result<TargetId, String> {
        let id = TargetId::lane(place, lane);
        if self.lock().targets.contains_key(&id) {
            return Ok(id);
        }
        let project_file = project_file(folder)?;
        let studio_place = StudioPlace::Local { file: local_file(&format!("{place}-{lane}"), folder) };
        {
            let mut state = self.lock();
            let opened = state.restored.remove(&id);
            state
                .targets
                .entry(id.clone())
                .or_insert_with(|| Target::new(folder.into(), project_file, studio_place, opened));
        }
        self.changed(&id);
        Ok(id)
    }

    /// Stop the lane's server, close the Studio Hangar opened for it, and forget it. Its folder stays.
    pub fn remove_lane(&self, place: &str, lane: &str) -> Result<(), String> {
        self.forget(&TargetId::lane(place, lane))
    }

    /// Close the target's Studio and stop its server, then drop it with its place file.
    fn forget(&self, id: &TargetId) -> Result<(), String> {
        self.close_studio(id).or_else(|error| if self.studio_open(id) { Err(error) } else { Ok(()) })?;
        self.stop(id);
        let target = self.lock().targets.remove(id).ok_or_else(|| missing(id))?;
        if let StudioPlace::Local { file } = &target.place {
            let path = self.data_dir.join("places").join(file);
            let _ = std::fs::remove_file(format!("{}.lock", path.display()));
            let _ = std::fs::remove_file(path);
        }
        self.changed(id);
        Ok(())
    }

    /// Every place and lane, places first.
    pub fn targets(&self) -> Vec<TargetId> {
        self.lock().targets.keys().cloned().collect()
    }

    pub fn status(&self, id: &TargetId) -> Option<Status> {
        self.lock().status(id, &self.link)
    }

    /// The target's recent Rojo output, oldest first.
    pub fn logs(&self, id: &TargetId) -> Vec<LogLine> {
        self.lock().targets.get(id).map(|t| t.logs.iter().cloned().collect()).unwrap_or_default()
    }

    // ------------------------------------------------------------- servers

    /// Run `rojo serve` for the target on a free port and wait until it answers there (30 s at most).
    /// Answers its port; a server already running is kept. Blocks, so call it off the UI thread.
    pub fn serve(self: &Arc<Self>, id: &TargetId) -> Result<u16, String> {
        let running = {
            let mut state = self.lock();
            if state.closing {
                return Err("Hangar is closing".into());
            }
            let target = state.target(id)?;
            target.server.as_ref().zip(target.port).map(|(server, port)| (port, server.id))
        };
        let (port, server) = match running {
            Some(running) => running,
            None => self.spawn_server(id)?,
        };
        self.wait_listening(id, server, port)
    }

    /// Spawn the server in a kill-on-close job and read its output on a thread of its own.
    fn spawn_server(self: &Arc<Self>, id: &TargetId) -> Result<(u16, u64), String> {
        let rojo = install::find_tool("rojo").ok_or("Rojo is not installed. Install it with Rokit.")?;
        let listening = procs::listeners().unwrap_or_default();
        let (port, server, reader, project) = {
            let mut state = self.lock();
            let taken: HashSet<u16> =
                state.targets.iter().filter(|(other, _)| *other != id).filter_map(|(_, t)| t.port).collect();
            state.server_seq += 1;
            let server_id = state.server_seq;
            let target = state.target(id)?;
            if let (Some(server), Some(port)) = (&target.server, target.port) {
                return Ok((port, server.id)); // started by another caller meanwhile
            }
            let port = match target.port {
                Some(port) if !listening.contains_key(&port) => port,
                _ => pick_port(FIRST_PORT, |port| taken.contains(&port) || listening.contains_key(&port))
                    .ok_or("No free port for Rojo")?,
            };
            let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
            let mut command = Command::new(&rojo);
            command
                .arg("serve")
                .arg(target.folder.join(&target.project_file))
                .arg("--port")
                .arg(port.to_string())
                .current_dir(&target.folder)
                .stdin(Stdio::null())
                .stdout(writer.try_clone().map_err(|e| e.to_string())?)
                .stderr(writer);
            let (child, job) = Job::spawn(&mut command).map_err(|e| format!("Could not run Rojo: {e}"))?;
            drop(command); // closes our copies of the pipe's write end, so reading ends with rojo
            target.server = Some(Server { child, job, phase: Phase::Starting, id: server_id });
            target.port = Some(port);
            (port, server_id, reader, target.project_file.clone())
        };
        self.log(id, &format!("$ rojo serve {project} --port {port}"));
        self.changed(id);
        let engine = Arc::clone(self);
        let id = id.clone();
        std::thread::spawn(move || engine.read_server(&id, server, reader));
        Ok((port, server))
    }

    /// Log a server's output until it ends; an end nobody asked for is a crash.
    fn read_server(&self, id: &TargetId, server: u64, output: std::io::PipeReader) {
        let mut reader = BufReader::new(output);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            let text = String::from_utf8_lossy(&line);
            if !text.trim().is_empty() {
                self.log(id, &text);
            }
            line.clear();
        }
        let ended = {
            let mut state = self.lock();
            let target = state.targets.get_mut(id);
            let ours = target.as_ref().is_some_and(|t| t.server.as_ref().is_some_and(|s| s.id == server));
            if ours { target.and_then(|t| t.server.take()) } else { None }
        };
        let Some(mut ended) = ended else { return }; // stopped on purpose
        let code = ended.child.wait().ok().and_then(|status| status.code());
        let shown = code.map_or("unknown".to_string(), |code| code.to_string());
        self.log(id, &format!("[rojo exited with code {shown}]"));
        self.changed(id);
        self.notice(format!("{id}: Rojo stopped unexpectedly (code {shown}). See its log."));
    }

    /// Wait for the server `server` to answer on its port; Starting becomes Serving then.
    fn wait_listening(&self, id: &TargetId, server: u64, port: u16) -> Result<u16, String> {
        let deadline = Instant::now() + START_TIMEOUT;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        loop {
            let phase = {
                let state = self.lock();
                let server = state.targets.get(id).and_then(|t| t.server.as_ref()).filter(|s| s.id == server);
                server.map(|server| server.phase)
            };
            match phase {
                None => {
                    let last = self.logs(id).into_iter().rev().find(|line| !line.text.starts_with('['));
                    let detail = last.map_or_else(|| "no output".into(), |line| line.text);
                    return Err(format!("Rojo stopped before serving {id}: {detail}"));
                }
                Some(Phase::Listening) => return Ok(port),
                Some(Phase::Starting) => {}
            }
            if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
                if let Some(server) = self.lock().targets.get_mut(id).and_then(|t| t.server.as_mut()) {
                    server.phase = Phase::Listening;
                }
                self.changed(id);
                return Ok(port);
            }
            if Instant::now() >= deadline {
                self.stop(id);
                return Err(format!("Rojo did not start serving {id} within 30 seconds. See its log."));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Stop the target's server and everything it started. Rojo in a Studio connected to it is
    /// disconnected first, so it is not left in an error.
    pub fn stop(&self, id: &TargetId) {
        let connected = {
            let state = self.lock();
            let port = state.targets.get(id).and_then(|t| t.server.as_ref().and(t.port));
            let link = &self.link;
            port.and_then(|port| {
                state.bridges.iter().find(|(bridge, b)| live(**bridge, b, link) && b.port == port).map(|(b, _)| *b)
            })
        };
        if let Some(bridge) = connected {
            let _ = self.link.run(bridge, "disconnect", json!({}), Duration::from_secs(5));
        }
        let server = self.lock().targets.get_mut(id).and_then(|t| t.server.take());
        if let Some(server) = server {
            server.end();
            self.log(id, "[stopped]");
            self.changed(id);
        }
    }

    // ------------------------------------------------------------- Studio

    /// Open the target's place in Studio, shown or hidden, starting its server first so the bridge
    /// connects Rojo at once. A Studio already open is only shown or hidden. Waits for the bridge to
    /// report (3 minutes at most), then for Rojo to connect or ask to confirm its first sync.
    pub fn open_studio(self: &Arc<Self>, id: &TargetId, hidden: bool) -> Result<Status, String> {
        if self.studio_open(id) {
            self.set_hidden(id, hidden)?;
            return self.status(id).ok_or_else(|| missing(id));
        }
        self.serve(id)?;
        let (place, folder, project_file) = {
            let mut state = self.lock();
            let target = state.target(id)?;
            (target.place.clone(), target.folder.clone(), target.project_file.clone())
        };
        let link = match &place {
            StudioPlace::Published { place_id, universe_id } => launch_uri(*place_id, *universe_id),
            StudioPlace::Local { file } => {
                let path = self.data_dir.join("places").join(file);
                if !path.is_file() {
                    self.build_place(id, &folder, &project_file, &path)?;
                }
                // The bridge activates only in Studios Hangar opened: it finds this token on load.
                let token = self.issue_token();
                install::stamp_token(&path, &token, bridge::port())
                    .map_err(|e| format!("Could not prepare {id}'s place: {e}"))?;
                // A lock left by a Studio closed by force keeps Studio from opening the file. A
                // running Studio holds its lock open, so only a stale one goes.
                let _ = std::fs::remove_file(format!("{}.lock", path.display()));
                path.to_string_lossy().into_owned()
            }
        };
        let pid = studio_process::open(&link, hidden).map_err(|e| format!("Could not open Roblox Studio: {e}"))?;
        self.lock().target(id)?.opened = Some(Opened { pid, hidden });
        self.save_studios();
        if let Some(pid) = pid {
            self.watch_exit(pid);
        }
        self.changed(id);
        let reported = self.wait_until(REPORT_TIMEOUT, || self.lock().bridge(id, Context::Edit, &self.link).is_some());
        if !reported {
            // Something there, such as a dialog, may need the user.
            if let Some(pid) = pid.filter(|pid| hidden && procs::is_studio(*pid)) {
                let _ = studio_process::set_hidden(pid, false);
                if let Some(opened) = self.lock().targets.get_mut(id).and_then(|t| t.opened.as_mut()) {
                    opened.hidden = false;
                }
                self.changed(id);
            }
            let fix = match place {
                StudioPlace::Published { .. } => "Click Hangar in its toolbar to connect it",
                StudioPlace::Local { .. } => "Install the bridge, then try again",
            };
            return Err(format!(
                "Studio opened for {id}, but Hangar's bridge did not report from it within 3 minutes. {fix}."
            ));
        }
        self.wait_until(CONNECT_TIMEOUT, || {
            self.status(id).is_some_and(|status| status.server == ServerState::Connected || status.confirming)
        });
        self.status(id).ok_or_else(|| missing(id))
    }

    /// A new one-time token for a Studio about to open, good until it has had time to load.
    fn issue_token(&self) -> String {
        let token = new_token();
        let mut state = self.lock();
        state.tokens.retain(|_, issued| issued.elapsed() < REPORT_TIMEOUT);
        state.tokens.insert(token.clone(), Instant::now());
        token
    }

    /// Whether a bridge's token is one Hangar issued for a Studio it opened. Each is accepted once.
    pub(crate) fn activate(&self, token: &str) -> bool {
        self.lock().tokens.remove(token).is_some_and(|issued| issued.elapsed() < REPORT_TIMEOUT)
    }

    /// Build the target's place file with `rojo build`.
    fn build_place(&self, id: &TargetId, folder: &Path, project_file: &str, path: &Path) -> Result<(), String> {
        let rojo = install::find_tool("rojo").ok_or("Rojo is not installed. Install it with Rokit.")?;
        let places = path.parent().ok_or("Invalid place folder")?;
        std::fs::create_dir_all(places).map_err(|e| format!("Could not make {}: {e}", places.display()))?;
        let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        self.log(id, &format!("$ rojo build {project_file} --output {file}"));
        let mut command = Command::new(rojo);
        command
            .arg("build")
            .arg(folder.join(project_file))
            .arg("--output")
            .arg(path)
            .current_dir(folder)
            .stdin(Stdio::null());
        procs::no_window(&mut command);
        let output = command.output().map_err(|e| format!("Could not run Rojo: {e}"))?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            self.log(id, line);
        }
        if output.status.success() && path.is_file() {
            return Ok(());
        }
        let _ = std::fs::remove_file(path); // a half-written file would be opened next time
        let last = text.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("no output");
        Err(format!("Could not build {id}'s place: {}", strip_ansi(last)))
    }

    /// Whether the target has a Studio: one whose bridge reports, or one Hangar opened that is loading.
    fn studio_open(&self, id: &TargetId) -> bool {
        let state = self.lock();
        state.bridge(id, Context::Edit, &self.link).is_some()
            || state.targets.get(id).is_some_and(|t| t.opened.is_some())
    }

    /// The target's Studio: its edit bridge, if one reports, and its process.
    fn studio(&self, id: &TargetId) -> Result<(Option<u64>, Option<u32>), String> {
        let state = self.lock();
        let opened = state.targets.get(id).ok_or_else(|| missing(id))?.opened;
        match state.bridge(id, Context::Edit, &self.link) {
            Some((bridge, b)) => Ok((Some(bridge), b.pid.or(opened.and_then(|o| o.pid)))),
            None if opened.is_some() => Ok((None, opened.and_then(|o| o.pid))),
            None => Err(format!("No Studio is open for {id}")),
        }
    }

    /// Hide or show the target's Studio, with the playtest windows it started.
    pub fn set_hidden(&self, id: &TargetId, hidden: bool) -> Result<(), String> {
        let (_, pid) = self.studio(id)?;
        let pid = pid.ok_or("The Studio process was not found")?;
        studio_process::set_hidden(pid, hidden)?;
        {
            let mut state = self.lock();
            for bridge in state.bridges.values_mut().filter(|b| b.pid == Some(pid)) {
                bridge.hidden = hidden;
                bridge.active = Instant::now();
            }
            if let Some(opened) = state.targets.get_mut(id).and_then(|t| t.opened.as_mut()) {
                opened.hidden = hidden;
            }
        }
        self.save_studios();
        self.changed(id);
        Ok(())
    }

    /// Whether Hangar opened `pid` for this target: the process it launched, or that one's child.
    fn opened_by_us(&self, id: &TargetId, pid: u32) -> bool {
        let opened = self.lock().targets.get(id).and_then(|t| t.opened.and_then(|o| o.pid));
        opened.is_some_and(|launched| {
            procs::is_studio(pid) && (launched == pid || procs::parent_process(pid) == Some(launched))
        })
    }

    /// Close the target's Studio by force, disconnecting Rojo first. Only a Studio Hangar opened is
    /// closed; unsaved changes there are lost.
    pub fn close_studio(&self, id: &TargetId) -> Result<(), String> {
        let (bridge, pid) = self.studio(id)?;
        let Some(pid) = pid else {
            // Opened without a known process, and its bridge never reported: nothing to close.
            if let Some(target) = self.lock().targets.get_mut(id) {
                target.opened = None;
            }
            self.changed(id);
            return Ok(());
        };
        if !self.opened_by_us(id, pid) {
            return Err(format!("{id}'s Studio was not opened by Hangar, so it stays open. Close it in Studio."));
        }
        if let Some(bridge) = bridge {
            let _ = self.link.run(bridge, "disconnect", json!({}), Duration::from_secs(5));
        }
        procs::kill_process(pid).map_err(|e| format!("Could not close Studio (process {pid}): {e}"))?;
        self.forget_studio(pid);
        Ok(())
    }

    /// Drop what is known of a Studio process that closed, and say so.
    fn forget_studio(&self, pid: u32) {
        let affected: Vec<TargetId> = {
            let mut state = self.lock();
            let mut affected: Vec<TargetId> = Vec::new();
            state.bridges.retain(|_, b| {
                let gone = b.pid == Some(pid);
                if gone && let Some(target) = &b.target {
                    affected.push(target.clone());
                }
                !gone
            });
            for (id, target) in &mut state.targets {
                if target.opened.is_some_and(|o| o.pid == Some(pid)) {
                    target.opened = None;
                    affected.push(id.clone());
                }
            }
            affected
        };
        self.save_studios();
        let unique: HashSet<TargetId> = affected.into_iter().collect();
        for id in unique {
            self.changed(&id);
        }
    }

    /// Close the target's Studio after `minutes` with nothing happening in it; None turns that off.
    pub fn set_idle_close(&self, id: &TargetId, minutes: Option<u32>) -> Result<(), String> {
        if minutes.is_some_and(|minutes| minutes == 0 || minutes > MAX_IDLE_CLOSE) {
            return Err(format!("Idle close takes 1 to {MAX_IDLE_CLOSE} minutes"));
        }
        {
            let mut state = self.lock();
            state.target(id)?.idle_close = minutes;
            let now = Instant::now();
            for bridge in state.bridges.values_mut().filter(|b| b.target.as_ref() == Some(id)) {
                bridge.active = now;
            }
        }
        self.changed(id);
        Ok(())
    }

    /// Wait on a Studio process Hangar knows, so its closing shows at once without polling.
    fn watch_exit(self: &Arc<Self>, pid: u32) {
        if !cfg!(windows) || !self.lock().watched.insert(pid) {
            return;
        }
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            procs::wait_exit(pid);
            // A process Windows would not let us wait on still runs; it stays watched, unchecked.
            if procs::is_studio(pid) {
                return;
            }
            engine.lock().watched.remove(&pid);
            engine.forget_studio(pid);
        });
    }

    /// Write the Studios Hangar opened, so the next start can still close them.
    fn save_studios(&self) {
        let saved: Vec<SavedStudio> = {
            let state = self.lock();
            let opened = state.targets.iter().filter_map(|(id, t)| Some((id, t.opened?)));
            let all = opened.chain(state.restored.iter().map(|(id, opened)| (id, *opened)));
            all.filter_map(|(id, o)| Some(SavedStudio { target: id.clone(), pid: o.pid?, hidden: o.hidden })).collect()
        };
        let path = self.data_dir.join("studios.json");
        let _ = match saved.is_empty() {
            true => std::fs::remove_file(path),
            false => serde_json::to_vec(&saved).map_err(std::io::Error::other).and_then(|data| {
                std::fs::create_dir_all(&self.data_dir)?;
                std::fs::write(path, data)
            }),
        };
    }

    // ------------------------------------------------------------- Studio tools

    fn edit_bridge(&self, id: &TargetId) -> Result<u64, String> {
        let state = self.lock();
        let found = state.bridge(id, Context::Edit, &self.link).map(|(bridge, _)| bridge);
        found.ok_or_else(|| format!("No Studio with Hangar's bridge is open for {id}"))
    }

    /// Run a command in the target's Studio and wait for its result; it counts as activity there.
    fn command(&self, id: &TargetId, action: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let bridge = self.edit_bridge(id)?;
        if let Some(bridge) = self.lock().bridges.get_mut(&bridge) {
            bridge.active = Instant::now();
        }
        self.link.run(bridge, action, args, timeout)
    }

    /// The bridge in the server of the playtest running in the target's Studio.
    fn server_bridge(&self, id: &TargetId) -> Result<u64, String> {
        let state = self.lock();
        let found = state.bridge(id, Context::Server, &self.link).map(|(bridge, _)| bridge);
        found.ok_or_else(|| format!("No playtest is running in {id}'s Studio"))
    }

    /// Run Luau in the target's Studio with plugin permissions: in Edit mode, or in a running
    /// playtest's server. Answers {"success", "returnValue", "output"}: what it returned and printed.
    pub fn run_luau(&self, id: &TargetId, code: &str, context: Context) -> Result<Value, String> {
        let args = json!({ "code": code });
        match context {
            Context::Edit => self.command(id, "luau", args, LUAU_TIMEOUT),
            Context::Server => self.link.run(self.server_bridge(id)?, "luau", args, LUAU_TIMEOUT),
            Context::Client => Err("Luau runs in Edit mode or in a playtest's server, not in a client".into()),
        }
    }

    /// Start a playtest in the target's Studio. Returns once its server's bridge reports, so Luau
    /// can run there.
    pub fn start_playtest(&self, id: &TargetId, mode: Playtest) -> Result<(), String> {
        let args = match mode {
            Playtest::Play => json!({ "mode": "play" }),
            Playtest::Run => json!({ "mode": "run" }),
            Playtest::Multiplayer(players) => json!({ "mode": "multi", "players": players }),
        };
        self.command(id, "playtest", args, COMMAND_TIMEOUT)?;
        let started = self.wait_until(PLAYTEST_TIMEOUT, || self.server_bridge(id).is_ok());
        started.then_some(()).ok_or_else(|| {
            format!("The playtest in {id}'s Studio started, but its server did not report within 75 seconds")
        })
    }

    /// End the playtest running in the target's Studio, through the bridge in its server. Returns
    /// once its Studio reports the playtest over.
    pub fn stop_playtest(&self, id: &TargetId) -> Result<(), String> {
        let server = self.server_bridge(id)?;
        self.link.run(server, "stop", json!({}), COMMAND_TIMEOUT)?;
        // It is ending; a playtest started next must not find it while it still counts as live.
        self.lock().bridges.remove(&server);
        let stopped = self.wait_until(COMMAND_TIMEOUT, || self.status(id).is_some_and(|s| s.playtest.is_none()));
        stopped.then_some(()).ok_or_else(|| format!("The playtest in {id}'s Studio did not stop"))
    }

    /// Accept or abort the first sync Rojo waits on in the target's Studio.
    pub fn answer_sync(&self, id: &TargetId, accept: bool) -> Result<(), String> {
        let action = if accept { "accept" } else { "abort" };
        self.command(id, action, json!({}), COMMAND_TIMEOUT).map(|_| ())
    }

    /// The target's Studio Output, oldest first: the newest `count` lines after `since` that are at
    /// least as severe as `level`, and `next`, the `since` for the next read.
    pub fn output(&self, id: &TargetId, since: u64, level: Level, count: usize) -> Result<OutputPage, String> {
        let state = self.lock();
        let target = state.targets.get(id).ok_or_else(|| missing(id))?;
        let lines: Vec<&OutputLine> =
            target.output.iter().filter(|line| line.seq > since && line.level >= level).collect();
        let next = target.output.back().map_or(since, |line| line.seq.max(since));
        let lines = lines[lines.len().saturating_sub(count)..].iter().map(|line| (*line).clone()).collect();
        Ok(OutputPage { lines, next })
    }

    // ------------------------------------------------------------- the bridge port

    /// A bridge's poll: record what it says, then hold it for its next command. Answers {"port",
    /// "accept", "command"}: the server to connect Rojo to and whether to accept its first sync.
    pub(crate) fn poll_bridge(self: &Arc<Self>, id: u64, mut poll: Poll, connection: Option<(u16, u16)>) -> Value {
        let result = poll.result.take().map(|result| {
            let outcome = match result.ok {
                true => Ok(result.value),
                false => Err(result.value.as_str().unwrap_or("The command failed in Studio").to_string()),
            };
            (result.id, outcome)
        });
        let offer = self.report_bridge(id, poll, connection);
        let command = self.link.poll(id, result, BRIDGE_HOLD);
        json!({
            "port": offer.map(|(port, _)| port),
            "accept": offer.is_some_and(|(_, accept)| accept),
            "command": command,
        })
    }

    /// The Studio process at the other end of a bridge port connection.
    fn connection_studio(connection: Option<(u16, u16)>) -> Option<u32> {
        let (client, server) = connection?;
        procs::connection_owner(client, server).filter(|pid| procs::is_studio(*pid))
    }

    /// Record a bridge's poll. Answers the server its Rojo should connect to, with whether to accept
    /// the first sync: always for Hangar's own place files, never for a published place, whose
    /// Studio-only instances that sync would remove.
    pub(crate) fn report_bridge(
        self: &Arc<Self>,
        id: u64,
        poll: Poll,
        connection: Option<(u16, u16)>,
    ) -> Option<(u16, bool)> {
        let known = self.lock().bridges.get(&id).and_then(|b| b.pid);
        let pid = known.or_else(|| Self::connection_studio(connection));
        let hidden = pid.and_then(studio_process::hidden).unwrap_or(false);
        if let Some(pid) = pid.filter(|_| hidden) {
            studio_process::watch(pid); // again after a restart of Hangar
        }
        let foreground = pid.is_some_and(studio_process::foreground);
        let owners = if poll.context == Context::Edit { Vec::new() } else { owners(pid) };
        let place_name = poll.place_name.filter(|name| poll.place_id == 0 && name.len() <= MAX_PLACE_NAME);
        let now = Instant::now();
        let (changed, offer, idle) = {
            let mut state = self.lock();
            let link = &self.link;
            let mut changed: HashSet<TargetId> = HashSet::new();
            state.bridges.retain(|bridge, b| {
                let keep = live(*bridge, b, link);
                if !keep && let Some(target) = &b.target {
                    changed.insert(target.clone());
                }
                keep
            });
            let target = match poll.context {
                Context::Edit => state.resolve(poll.place_id, place_name.as_deref(), pid),
                Context::Server | Context::Client => {
                    state.target_of(&owners).or_else(|| state.resolve(poll.place_id, place_name.as_deref(), pid))
                }
            };
            let before = state.bridges.get(&id);
            let reported = poll.idle.and_then(|idle| now.checked_sub(Duration::from_secs(idle)));
            let active = match (foreground, before.map(|b| b.active), reported) {
                (true, _, _) => now,
                (false, Some(before), Some(reported)) => before.max(reported),
                (false, before, reported) => before.or(reported).unwrap_or(now),
            };
            let closing = before.is_some_and(|b| b.closing);
            let minutes = target.as_ref().and_then(|t| state.targets.get(t)).and_then(|t| t.idle_close);
            // A Studio running a command is in use, however long ago its last one came.
            let idle = minutes.filter(|minutes| {
                poll.context == Context::Edit
                    && poll.idle.is_some()
                    && !closing
                    && !link.busy(id)
                    && active.elapsed() >= Duration::from_secs(u64::from(*minutes) * 60)
            });
            let bridge = Bridge {
                context: poll.context,
                port: poll.port,
                rojo: poll.rojo,
                seen: now,
                pid,
                target: target.clone(),
                active,
                hidden,
                closing: closing || idle.is_some(),
            };
            if before.map(Bridge::shown) != Some(bridge.shown()) {
                changed.extend(before.and_then(|b| b.target.clone()));
                changed.extend(target.clone());
            }
            state.bridges.insert(id, bridge);
            let offer = target.as_ref().filter(|_| poll.context == Context::Edit && idle.is_none()).and_then(|t| {
                let target = state.targets.get(t)?;
                let listening = target.server.as_ref().is_some_and(|server| server.phase == Phase::Listening);
                let accept = matches!(target.place, StudioPlace::Local { .. });
                listening.then_some((target.port?, accept))
            });
            (changed, offer, idle.zip(target))
        };
        if let Some(pid) = pid {
            self.watch_exit(pid);
        }
        for target in &changed {
            self.changed(target);
        }
        if let Some((minutes, target)) = idle {
            let engine = Arc::clone(self);
            std::thread::spawn(move || engine.close_idle(&target, id, minutes));
        }
        offer
    }

    /// Close an idle Studio. One Hangar did not open stays, and stays marked so this runs once.
    fn close_idle(&self, id: &TargetId, bridge: u64, minutes: u32) {
        match self.close_studio(id) {
            Ok(()) => self.notice(format!("{id}: closed its Studio after {minutes} min idle")),
            Err(error) => {
                if let Some(bridge) = self.lock().bridges.get_mut(&bridge) {
                    bridge.active = Instant::now(); // try again after another idle period
                    bridge.closing = false;
                }
                self.notice(format!("{id}: its Studio is idle but was not closed: {error}"));
            }
        }
    }

    /// Keep a batch of Studio's Output under the target whose Studio printed it.
    pub(crate) fn report_output(&self, batch: OutputBatch, connection: Option<(u16, u16)>) {
        let pid = Self::connection_studio(connection);
        let owners = owners(pid);
        let lines = {
            let mut guard = self.lock();
            let state = &mut *guard;
            let name = batch.place_name.filter(|name| batch.place_id == 0 && name.len() <= MAX_PLACE_NAME);
            let by_process = state.target_of(&owners);
            let Some(id) = by_process.or_else(|| state.resolve(batch.place_id, name.as_deref(), pid)) else { return };
            // A Studio that prints is in use, such as one running a playtest.
            let now = Instant::now();
            for bridge in state.bridges.values_mut().filter(|b| b.target.as_ref() == Some(&id)) {
                bridge.active = now;
            }
            let Some(target) = state.targets.get_mut(&id) else { return };
            let mut added = Vec::new();
            for line in batch.lines {
                let mut text = line.text;
                if let Some((end, _)) = text.char_indices().nth(OUTPUT_TEXT) {
                    text.truncate(end);
                }
                state.output_seq += 1;
                let line = OutputLine {
                    seq: state.output_seq,
                    at: SystemTime::now(),
                    level: line.kind,
                    context: batch.context,
                    text,
                };
                if target.output.len() == OUTPUT_CAP {
                    target.output.pop_front();
                }
                target.output.push_back(line.clone());
                added.push(line);
            }
            added.into_iter().map(move |line| Event::Output { target: id.clone(), line }).collect::<Vec<_>>()
        };
        for event in lines {
            (self.emit)(event);
        }
    }

    /// Whether a playtest asking runs in a hidden Studio, so its client keeps the user's cursor free.
    pub(crate) fn keep_cursor(&self, connection: Option<(u16, u16)>) -> bool {
        // A multiplayer playtest's server is its own process; the Studio that started it decides.
        let root = Self::connection_studio(connection).map(studio_process::root);
        root.is_some_and(|root| studio_process::hidden(root) == Some(true))
    }
}

impl Target {
    fn new(folder: PathBuf, project_file: String, place: StudioPlace, opened: Option<Opened>) -> Target {
        Target {
            folder,
            project_file,
            place,
            port: None,
            server: None,
            logs: VecDeque::new(),
            log_seq: 0,
            output: VecDeque::new(),
            idle_close: None,
            opened,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::ReportedLine;

    #[test]
    fn ports_skip_those_taken() {
        let taken = [34900, 34901, 34903];
        assert_eq!(pick_port(34900, |port| taken.contains(&port)), Some(34902));
        assert_eq!(pick_port(u16::MAX, |_| true), None);
    }

    #[test]
    fn a_server_is_connected_only_while_it_answers_and_a_bridge_reports_it() {
        assert_eq!(ServerState::of(None, true), ServerState::Off);
        assert_eq!(ServerState::of(Some(Phase::Starting), true), ServerState::Starting);
        assert_eq!(ServerState::of(Some(Phase::Listening), false), ServerState::Serving);
        assert_eq!(ServerState::of(Some(Phase::Listening), true), ServerState::Connected);
    }

    #[test]
    fn place_files_have_the_name_the_bridge_recognizes_and_stay_the_same() {
        let file = local_file("My Game/lane 1", Path::new(r"C:\Games\MyGame\"));
        assert_eq!(file, local_file("My Game/lane 1", Path::new("c:/games/mygame")));
        let (stem, suffix) = file.strip_suffix(".rbxl").unwrap().rsplit_once('-').unwrap();
        assert_eq!(stem, "My_Game_lane_1");
        assert!(suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(file, local_file("My Game/lane 1", Path::new(r"C:\Games\Other")));
    }

    fn poll(place_id: u64, place_name: Option<&str>, context: Context, port: u16) -> Poll {
        Poll {
            place_id,
            place_name: place_name.map(str::to_string),
            context,
            port,
            rojo: json!({ "status": "Connected" }),
            ..Poll::default()
        }
    }

    fn batch(place_id: u64, place_name: Option<&str>, lines: &[(&str, Level)]) -> OutputBatch {
        OutputBatch {
            place_id,
            place_name: place_name.map(str::to_string),
            context: Context::Edit,
            lines: lines.iter().map(|(text, kind)| ReportedLine { text: text.to_string(), kind: *kind }).collect(),
        }
    }

    #[test]
    fn bridges_and_output_reach_the_place_or_lane_whose_place_they_report() {
        let dir = tempfile::tempdir().unwrap();
        let (place, lane_folder) = (dir.path().join("lobby"), dir.path().join("lane"));
        for folder in [&place, &lane_folder] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("default.project.json"), "{}").unwrap();
        }
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let lobby = engine.add_place("Lobby", &place, Some((123456, 654321))).unwrap();
        let lane = TargetId::lane("Lobby", "fix-door");
        let file = local_file("Lobby-fix-door", &lane_folder);
        engine.lock().targets.insert(
            lane.clone(),
            Target::new(
                lane_folder.clone(),
                "default.project.json".into(),
                StudioPlace::Local { file: file.clone() },
                None,
            ),
        );

        assert_eq!(engine.report_bridge(1, poll(0, Some(&file), Context::Edit, 0), None), None, "nothing serves yet");
        let lane_status = engine.status(&lane).unwrap();
        assert_eq!((lane_status.studio, lane_status.server), (StudioState::Shown, ServerState::Off));
        assert_eq!(engine.status(&lobby).unwrap().studio, StudioState::Closed);
        assert_eq!(engine.edit_bridge(&lane), Ok(1));
        assert!(engine.edit_bridge(&lobby).is_err());

        // A place file of the same name under a published ID, or another file, is not the lane's.
        engine.report_bridge(2, poll(0, Some("Other-00000000.rbxl"), Context::Edit, 0), None);
        engine.report_bridge(3, poll(123456, None, Context::Edit, 0), None);
        assert_eq!(engine.edit_bridge(&lobby), Ok(3));

        engine.report_output(batch(0, Some(&file), &[("hello", Level::Output), ("oops", Level::Error)]), None);
        engine.report_output(batch(123456, None, &[("lobby line", Level::Info)]), None);
        let page = engine.output(&lane, 0, Level::Output, 10).unwrap();
        assert_eq!(page.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["hello", "oops"]);
        let errors = engine.output(&lane, 0, Level::Warning, 10).unwrap();
        assert_eq!(errors.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["oops"]);
        assert!(engine.output(&lane, page.next, Level::Output, 10).unwrap().lines.is_empty());
        assert_eq!(engine.output(&lobby, 0, Level::Output, 10).unwrap().lines.len(), 1);

        // A multiplayer playtest and the bridge version show in the lane's status.
        let rojo = json!({ "status": "Connected", "bridge": 3, "playtest": "multi", "players": 3 });
        engine.report_bridge(1, Poll { rojo, ..poll(0, Some(&file), Context::Edit, 0) }, None);
        let lane_status = engine.status(&lane).unwrap();
        assert_eq!((lane_status.playtest, lane_status.bridge), (Some(Playtest::Multiplayer(3)), Some(3)));
    }

    #[test]
    fn idle_close_takes_a_week_at_most() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("game.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let id = engine.add_place("Lobby", dir.path(), None).unwrap();
        assert!(engine.set_idle_close(&id, Some(0)).is_err());
        assert!(engine.set_idle_close(&id, Some(MAX_IDLE_CLOSE + 1)).is_err());
        engine.set_idle_close(&id, Some(30)).unwrap();
        assert_eq!(engine.status(&id).unwrap().idle_close, Some(30));
        assert_eq!(engine.lock().targets[&id].project_file, "game.project.json");
    }

    #[test]
    fn a_token_activates_one_studio_once_until_it_expires() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let (token, other) = (engine.issue_token(), engine.issue_token());
        assert_ne!(token, other);
        assert!(!engine.activate("not-issued"));
        assert!(engine.activate(&token));
        assert!(!engine.activate(&token));
        let issued = Instant::now().checked_sub(REPORT_TIMEOUT).unwrap();
        engine.lock().tokens.insert(other.clone(), issued);
        assert!(!engine.activate(&other));
    }
}

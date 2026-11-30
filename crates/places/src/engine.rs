//! The engine: targets (places and lanes), their sync and logs, the Studio windows Hangar opens for
//! them, and the bridges reporting from those windows. Every method can be called from any thread;
//! changes are reported through the event callback, never while a lock is held.
//!
//! A target syncs in its place's mode. Hangar mode holds a `hangar_sync::Tree` and a watcher, and
//! sends each change as a patch to every Studio of the target through the bridge's poll (see
//! docs/sync.md). With two-way sync on (the default), edits made in its Studios come back through
//! POST /changes and are written to the files (`studio_changes`), journaled in the data folder.
//! Rojo, Argon and Custom run that tool's server in a kill-on-close job; its own plugin connects.
//! None syncs nothing.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub use hangar_core::{Divergence, DivergenceKind, Keep};
use hangar_core::{OpenStudio, Selected, SyncMode, SyncState, SyncStatus};
use hangar_sync::{Change, FileAction, FileError, ImportRoot, Patch, Tree, Watcher, WriteBack};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::bridge::{self, BridgePort, Changes, Context, Diverged, Level, OutputBatch, Poll, Reported, Selection};
use crate::link::Link;
use crate::procs::{self, Job};
use crate::{install, studio_process};

/// Tool servers take the first free port from here. Rojo Manager numbers its projects up from 34872.
pub const FIRST_PORT: u16 = 34900;
/// The longest idle close: a week.
pub const MAX_IDLE_CLOSE: u32 = 7 * 24 * 60;
/// Log lines kept per target, and shown in its status.
const LOG_CAP: usize = 2000;
const LOG_SHOWN: usize = 4;
/// Output lines kept per target, and characters kept per line.
const OUTPUT_CAP: usize = 2000;
const OUTPUT_TEXT: usize = 2000;
/// A bridge polls every few seconds; one silent this long has unloaded with its Studio.
const BRIDGE_TTL: Duration = Duration::from_secs(15);
/// How long a bridge's poll waits for a command or a sync before the bridge reports again.
const BRIDGE_HOLD: Duration = Duration::from_secs(5);
/// How long agent Luau may run in Studio.
const LUAU_TIMEOUT: Duration = Duration::from_secs(60);
/// How long other bridge commands may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a new playtest's server has to report; a multiplayer one starts a Studio of its own.
const PLAYTEST_TIMEOUT: Duration = Duration::from_secs(75);
/// How long a new tool server has to start listening.
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a new Studio has to load and its bridge to report.
const REPORT_TIMEOUT: Duration = Duration::from_secs(180);
/// How long open_studio then waits for a Hangar-synced Studio to catch up.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(40);
/// The longest unpublished place name kept from a bridge; Hangar's place files are much shorter.
const MAX_PLACE_NAME: usize = 255;
/// The most selected instances kept from a bridge.
const MAX_SELECTED: usize = 50;
/// Patches kept per target for Studios catching up; one further behind matches the tree again.
const PATCHES_KEPT: usize = 256;
/// How long the sync barrier waits for every Studio to apply the latest change.
const SYNC_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a file just written has to reach the watcher before the barrier flushes it. The OS
/// reports a write within milliseconds; this covers a write that finished right before the call.
const SETTLE: Duration = Duration::from_millis(30);
/// The first bridge version that applies Hangar sync.
pub const SYNC_BRIDGE: u32 = 4;
/// The first bridge version that sends Studio's edits back (two-way sync).
pub const WRITEBACK_BRIDGE: u32 = 5;
/// The first bridge version that syncs into a playtest's server, imports, selects and renders.
pub const PLAYTEST_BRIDGE: u32 = 6;
/// How long an export or a render may take in Studio.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(60);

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

/// What a target opens in Studio: its published place, or a place file Hangar builds from its files.
/// Lanes always build their own file, so each has a Studio of its own. A bridge names an unpublished
/// place by its file name, so file names are unique.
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

/// A running tool server's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Listening,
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
    pub mode: SyncMode,
    pub sync: SyncStatus,
    /// Hangar sync: each Studio of the target, and the revision it applied.
    pub studios: Vec<StudioSync>,
    pub studio: StudioState,
    pub playtest: Option<Playtest>,
    /// Minutes of nothing happening in its Studio after which Hangar closes it.
    pub idle_close: Option<u32>,
    /// The version of the bridge loaded in its Studio, once it reports.
    pub bridge: Option<u32>,
    /// Two-way sync: edits made in its Studio are written to its files. On by default.
    pub writeback: bool,
    /// Protected: file changes never reach its Studio (a live place); Studio's edits still come
    /// back. Divergences there can only keep Studio.
    pub protected: bool,
    /// File changes also reach the server of a playtest running in its Studio.
    pub playtest_sync: bool,
}

/// What Hangar wrote for one batch of edits made in a Studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StudioWrite {
    /// One line per file, relative to the target's folder: "wrote src/shared/Util.luau",
    /// "created src/shared/Ui/Hud.client.luau", "deleted ...", "moved a to b".
    pub files: Vec<String>,
    /// Changes not written, with why: "Workspace/Baseplate: it is declared in
    /// default.project.json; change it there".
    pub skipped: Vec<String>,
}

/// One Studio of a Hangar-synced target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StudioSync {
    pub pid: Option<u32>,
    /// The revision it last applied, or matched with a hydrate; None until known.
    pub applied: Option<u64>,
    /// Why it cannot sync, worded to follow "Studio ": an old bridge, or a change it failed to apply.
    pub problem: Option<String>,
}

/// One line of a target's sync log, numbered within the target.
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
        /// Set on the first line logged for a batch of edits made in a Studio: what Hangar wrote
        /// and what it did not.
        wrote: Option<StudioWrite>,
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

/// A tool's server process.
struct Server {
    child: Child,
    job: Option<Job>,
    phase: Phase,
    /// Tells this server from a later one of the same target.
    id: u64,
}

impl Server {
    /// End the tool and everything it started.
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

/// Hangar sync for one target: its tree and the watcher that refreshes it. The tree has a lock of
/// its own, so a refresh or a place file build never holds up the engine. Never take it while
/// holding the engine's lock: the watcher's thread takes the engine's lock after the tree's.
struct HangarSync {
    tree: Mutex<Tree>,
    /// Set right after the tree is in place; changes before that still refresh the tree.
    watcher: OnceLock<Watcher>,
    /// sourcemap.json beside the project file, and what Hangar last wrote there.
    sourcemap: (PathBuf, Mutex<String>),
}

impl HangarSync {
    fn tree(&self) -> MutexGuard<'_, Tree> {
        self.tree.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Write the sourcemap when it changed. Hangar's own write never reaches the tree.
    fn write_sourcemap(&self, map: &Value) -> Result<(), String> {
        let text = map.to_string();
        let mut last = self.sourcemap.1.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *last == text {
            return Ok(());
        }
        if let Some(watcher) = self.watcher.get() {
            watcher.ignore_next_write(&self.sourcemap.0);
        }
        std::fs::write(&self.sourcemap.0, &text).map_err(|e| format!("Could not write sourcemap.json: {e}"))?;
        *last = text;
        Ok(())
    }
}

struct Target {
    folder: PathBuf,
    project_file: String,
    place: StudioPlace,
    mode: SyncMode,
    /// The tool server's port, kept once picked.
    port: Option<u16>,
    server: Option<Server>,
    /// Hangar mode, while it syncs.
    hangar: Option<Arc<HangarSync>>,
    /// Hangar sync: the tree's revision, the patches that led to it (newest last), and the files
    /// it could not load.
    revision: u64,
    patches: VecDeque<Queued>,
    file_errors: Vec<String>,
    /// Two-way sync: write edits made in its Studios to its files.
    writeback: bool,
    /// Never send file changes to its Studios (see `Status::protected`).
    protected: bool,
    /// Send file changes to the server of a playtest in its Studio too.
    playtest_sync: bool,
    /// The revision of the place file built for the Studio Hangar is opening; that Studio's first
    /// poll takes it, so it starts at that revision without a hydrate.
    fresh: Option<u64>,
    logs: VecDeque<LogLine>,
    log_seq: u64,
    output: VecDeque<OutputLine>,
    idle_close: Option<u32>,
    opened: Option<Opened>,
}

impl Target {
    fn syncing(&self) -> bool {
        self.server.is_some() || self.hangar.is_some()
    }
}

/// One revision of a target's tree, kept for Studios catching up.
struct Queued {
    revision: u64,
    /// The bridge's `sync` message.
    patch: Value,
    /// The bridge whose Studio made this change (writeback): it already has it.
    origin: Option<u64>,
    /// Ids it updated or removed: a Studio's edit to one of them, made before it applied this,
    /// loses to the file.
    touched: HashSet<String>,
}

impl Queued {
    fn new(patch: &Patch, origin: Option<u64>) -> Queued {
        let touched = patch.updated.iter().map(|u| u.id.clone()).chain(patch.removed.iter().cloned()).collect();
        Queued { revision: patch.revision, patch: patch.to_json(), origin, touched }
    }

    /// The `sync` message for `bridge`: the patch, or for the Studio that made it, only its revision.
    fn for_bridge(&self, bridge: u64) -> Value {
        match self.origin == Some(bridge) {
            true => json!({ "revision": self.revision, "removed": [], "added": [], "updated": [] }),
            false => self.patch.clone(),
        }
    }
}

/// What a bridge last said.
struct Bridge {
    context: Context,
    status: Reported,
    seen: Instant,
    /// Its Studio process, found once through the poll's connection.
    pid: Option<u32>,
    target: Option<TargetId>,
    /// When something last happened in its Studio.
    active: Instant,
    hidden: bool,
    /// Being closed for being idle.
    closing: bool,
    sync: Applied,
    /// Where its last hydrate found Studio and files apart, until resolved.
    diverged: Vec<Divergence>,
    /// Its place: PlaceId, GameId, and name (a place file's for an unpublished place).
    place: (u64, u64, String),
    /// Team Create: the user whose Studio holds the sync lock, when it is not this one.
    locked_by: Option<String>,
    /// What is selected in its Studio, as last reported.
    selection: Vec<Selected>,
}

impl Bridge {
    /// Whether it applies Hangar sync: an Edit-mode bridge new enough, not locked out by another
    /// Studio in Team Create.
    fn syncs(&self) -> bool {
        self.context == Context::Edit
            && self.status.bridge.is_some_and(|v| v >= SYNC_BRIDGE)
            && self.locked_by.is_none()
    }

    /// Whether it takes file changes for `target`: an Edit-mode bridge that syncs, or a playtest
    /// server's new enough bridge when the target has playtest sync on.
    fn takes_sync(&self, target: &Target) -> bool {
        self.syncs()
            || (self.context == Context::Server
                && target.playtest_sync
                && self.status.bridge.is_some_and(|v| v >= PLAYTEST_BRIDGE))
    }

    /// Whether it sends its Studio's edits back: an Edit-mode bridge new enough.
    fn writes(&self) -> bool {
        self.syncs() && self.status.bridge.is_some_and(|v| v >= WRITEBACK_BRIDGE)
    }

    /// What the window shows of it.
    #[allow(clippy::type_complexity)]
    fn shown(&self) -> (bool, &Reported, Option<&TargetId>, &Applied, &[Divergence], &Option<String>) {
        (self.hidden, &self.status, self.target.as_ref(), &self.sync, &self.diverged, &self.locked_by)
    }
}

/// Where Hangar sync stands in one Studio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Applied {
    /// The revision its map and instances are at: the last it reported, or where a place file or a
    /// hydrate put it. None: unknown, so the next poll sends a hydrate.
    at: Option<u64>,
    /// The revision of the last patch handed to it.
    sent: Option<u64>,
    /// The revision it failed to apply and why, until it applies a later one.
    error: Option<(u64, String)>,
    /// Whether it has the ids whose Studio-only children Studio owns: from its hydrate, or sent
    /// once to a Studio that opened Hangar's place file (bridge 5).
    owned_sent: bool,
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
    /// What a bridge last posted to /upload (an export, a render), until taken.
    uploads: HashMap<u64, Value>,
}

impl State {
    /// The target whose place a bridge reports; the one Hangar opened in that process first.
    fn resolve(&self, place_id: u64, place_name: Option<&str>, pid: Option<u32>) -> Option<TargetId> {
        let mut matching = self.targets.iter().filter(|(_, t)| t.place.matches(place_id, place_name));
        let first = matching.clone().next().map(|(id, _)| id.clone());
        let opened = matching.find(|(_, t)| pid.is_some() && t.opened.is_some_and(|o| o.pid == pid));
        opened.map(|(id, _)| id.clone()).or(first)
    }

    /// The live bridges of a target in `context`, the most recent first.
    fn bridges_of(&self, id: &TargetId, context: Context, link: &Link) -> Vec<(u64, &Bridge)> {
        let mut found: Vec<(u64, &Bridge)> = self
            .bridges
            .iter()
            .filter(|(bridge, b)| live(**bridge, b, link) && b.context == context && b.target.as_ref() == Some(id))
            .map(|(bridge, b)| (*bridge, b))
            .collect();
        found.sort_by_key(|(_, b)| std::cmp::Reverse(b.seen));
        found
    }

    /// The live bridge in a target's Studio, in `context`.
    fn bridge(&self, id: &TargetId, context: Context, link: &Link) -> Option<(u64, &Bridge)> {
        self.bridges_of(id, context, link).into_iter().next()
    }

    fn status(&self, id: &TargetId, link: &Link, journal: Option<PathBuf>) -> Option<Status> {
        let target = self.targets.get(id)?;
        let all = self.bridges_of(id, Context::Edit, link);
        let locked_by = all.iter().find_map(|(_, b)| b.locked_by.clone());
        let selection = all.first().map(|(_, b)| b.selection.clone()).unwrap_or_default();
        // A Studio locked out in Team Create does not sync, so it is not one of the target's.
        let edits: Vec<(u64, &Bridge)> = all.iter().copied().filter(|(_, b)| b.locked_by.is_none()).collect();
        let edit = edits.first().map(|(_, b)| *b);
        let studio = match (edit, target.opened) {
            (Some(bridge), _) if bridge.hidden => StudioState::Hidden,
            (Some(_), _) => StudioState::Shown,
            (None, Some(_)) => StudioState::Starting,
            (None, None) => StudioState::Closed,
        };
        let studios: Vec<StudioSync> = match target.hangar {
            Some(_) => edits.iter().map(|(_, b)| studio_sync(b, target.revision)).collect(),
            None => Vec::new(),
        };
        let problem = studios.iter().find_map(|s| s.problem.clone());
        let state = match (&target.mode, &target.server, &target.hangar) {
            (SyncMode::None, ..) => SyncState::Off,
            (_, _, Some(_)) if problem.is_some() => SyncState::Error,
            (_, _, Some(_)) if !studios.is_empty() && studios.iter().all(|s| s.applied == Some(target.revision)) => {
                SyncState::Connected
            }
            (_, _, Some(_)) => SyncState::Serving,
            (_, Some(server), _) if server.phase == Phase::Starting => SyncState::Starting,
            (_, Some(_), _) => SyncState::Serving,
            _ => SyncState::Off,
        };
        let shown = target.logs.len().saturating_sub(LOG_SHOWN);
        let edit = edit.or(all.first().map(|(_, b)| *b));
        let reported = edit.map(|b| &b.status);
        let diverged = edits.iter().flat_map(|(_, b)| b.diverged.iter().cloned()).collect();
        let hangar = target.hangar.is_some();
        let one_way = hangar && target.writeback && edits.iter().any(|(_, b)| b.syncs() && !b.writes());
        Some(Status {
            folder: target.folder.clone(),
            place: target.place.clone(),
            mode: target.mode.clone(),
            sync: SyncStatus {
                state,
                port: target.server.as_ref().and(target.port),
                revision: target.revision,
                problem: problem.map(|problem| format!("Studio {problem}")),
                errors: target.file_errors.clone(),
                log: target.logs.iter().skip(shown).map(|line| line.text.clone()).collect(),
                one_way,
                diverged,
                journal: journal.filter(|_| hangar),
                locked_by,
                selection,
            },
            studios,
            studio,
            playtest: match reported.and_then(|r| r.playtest.as_deref()) {
                Some("play") => Some(Playtest::Play),
                Some("run") => Some(Playtest::Run),
                Some("multi") => {
                    let players = reported.and_then(|r| r.players).unwrap_or(0);
                    Some(Playtest::Multiplayer(players.min(u64::from(u8::MAX)) as u8))
                }
                _ => None,
            },
            idle_close: target.idle_close,
            bridge: reported.and_then(|r| r.bridge),
            writeback: target.writeback,
            protected: target.protected,
            playtest_sync: target.playtest_sync,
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

    /// The bridges that take the target's file changes: its Studios', and with playtest sync on,
    /// its playtest's server.
    fn syncing_bridges(&self, id: &TargetId, link: &Link) -> Vec<u64> {
        let Some(target) = self.targets.get(id) else { return Vec::new() };
        let taking = |(bridge, b): (&u64, &Bridge)| {
            (live(*bridge, b, link) && b.target.as_ref() == Some(id) && b.takes_sync(target)).then_some(*bridge)
        };
        self.bridges.iter().filter_map(taking).collect()
    }
}

/// One Studio's Hangar sync, as the window and agents see it.
fn studio_sync(bridge: &Bridge, revision: u64) -> StudioSync {
    let problem = match (bridge.status.bridge, &bridge.sync.error) {
        (Some(version), _) if version < SYNC_BRIDGE => Some(format!(
            "runs Hangar bridge {version}, which cannot sync files. Update the bridge in Settings > Agents, then \
             reopen the Studio."
        )),
        (None, _) => Some("runs an old Hangar bridge, which cannot sync files. Update it in Settings > Agents.".into()),
        (_, Some((failed, error))) => Some(format!("could not apply revision {failed}: {error}")),
        _ => None,
    };
    StudioSync { pid: bridge.pid, applied: bridge.sync.at.filter(|at| *at <= revision), problem }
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

/// Tools print colors; logs show plain text.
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

/// The place file (rbxl) the Rojo project in `folder` builds, in process and without any token, for
/// publishing or for an agent.
pub fn place_file(folder: &Path) -> Result<Vec<u8>, String> {
    Tree::open(&folder.join(project_file(folder)?))?.place_file(&[])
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

/// The command that serves `project` on `port` in a tool's mode, as the log shows it, and whether
/// the tool listens on that port (a custom command without `{port}` may not).
fn serve_command(mode: &SyncMode, folder: &Path, project: &str, port: u16) -> Result<(Command, String, bool), String> {
    let tool = |name: &str, label: &str, repo: &str| {
        let exe = install::find_tool(name)
            .ok_or_else(|| format!("{label} is not installed. Install it with Rokit: rokit add --global {repo}"))?;
        let mut command = Command::new(exe);
        command.arg("serve").arg(folder.join(project)).arg("--port").arg(port.to_string());
        Ok::<_, String>((command, format!("{name} serve {project} --port {port}"), true))
    };
    match mode {
        SyncMode::Rojo => tool("rojo", "Rojo", "rojo-rbx/rojo"),
        SyncMode::Argon => tool("argon", "Argon", "argon-rbx/argon"),
        SyncMode::Custom { command } if !command.trim().is_empty() => {
            let path = folder.join(project);
            let line =
                command.replace("{project}", &format!("\"{}\"", path.display())).replace("{port}", &port.to_string());
            #[cfg(windows)]
            let shell = {
                use std::os::windows::process::CommandExt;
                let mut shell = Command::new("cmd");
                shell.arg("/S").arg("/C").raw_arg(format!("\"{line}\""));
                shell
            };
            #[cfg(not(windows))]
            let shell = {
                let mut shell = Command::new("sh");
                shell.arg("-c").arg(&line);
                shell
            };
            Ok((shell, line, command.contains("{port}")))
        }
        SyncMode::Custom { .. } => Err("The custom sync command is empty. Set it in the place's settings.".into()),
        SyncMode::Hangar | SyncMode::None => Err("This sync mode runs no server".into()),
    }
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

    /// Stop serving the bridges and stop every sync. Studios stay open; studios.json lets the next
    /// start close them.
    pub fn shutdown(&self) {
        let (servers, syncs, port) = {
            let mut state = self.lock();
            state.closing = true;
            let servers: Vec<Server> = state.targets.values_mut().filter_map(|t| t.server.take()).collect();
            let syncs: Vec<Arc<HangarSync>> = state.targets.values_mut().filter_map(|t| t.hangar.take()).collect();
            (servers, syncs, state.bridge_port.take())
        };
        drop((port, syncs));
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
        self.log_with(id, text, None);
    }

    /// Log a line, with what Hangar wrote for a Studio's edits when it is about that.
    fn log_with(&self, id: &TargetId, text: &str, wrote: Option<StudioWrite>) {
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
        (self.emit)(Event::Log { target: id.clone(), line, wrote });
    }

    // ------------------------------------------------------------- targets

    /// Add a place syncing from the Rojo project in `folder` in `mode`. `published` is its (place ID,
    /// universe ID) to open in Studio; without it Studio opens a place file built from `folder`.
    pub fn add_place(
        &self,
        place: &str,
        folder: &Path,
        published: Option<(u64, u64)>,
        mode: SyncMode,
    ) -> Result<TargetId, String> {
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
            let target = Target::new(folder.to_path_buf(), project_file, studio_place, mode, opened);
            state.targets.insert(id.clone(), target);
        }
        self.changed(&id);
        Ok(id)
    }

    /// Stop the place's sync, close the Studio Hangar opened for it, and forget it. Its folder stays.
    pub fn remove_place(&self, place: &str) -> Result<(), String> {
        self.forget(&TargetId::place(place))
    }

    /// Add a lane of `place`: a target syncing from `folder`, the place's project folder inside an
    /// agent session's working copy, in its place's `mode`, with a place file of its own so it gets
    /// a Studio of its own. A lane already added is kept. `serve` or `open_studio` start it.
    pub fn add_lane(&self, place: &str, lane: &str, folder: &Path, mode: SyncMode) -> Result<TargetId, String> {
        let id = TargetId::lane(place, lane);
        if self.lock().targets.contains_key(&id) {
            return Ok(id);
        }
        let project_file = project_file(folder)?;
        let studio_place = StudioPlace::Local { file: local_file(&format!("{place}-{lane}"), folder) };
        {
            let mut state = self.lock();
            let opened = state.restored.remove(&id);
            let parent = state.targets.get(&TargetId::place(place));
            let writeback = parent.is_none_or(|p| p.writeback);
            let playtest_sync = parent.is_some_and(|p| p.playtest_sync);
            let target = state
                .targets
                .entry(id.clone())
                .or_insert_with(|| Target::new(folder.into(), project_file, studio_place, mode, opened));
            (target.writeback, target.playtest_sync) = (writeback, playtest_sync);
        }
        self.changed(&id);
        Ok(id)
    }

    /// Stop the lane's sync, close the Studio Hangar opened for it, and forget it. Its folder stays.
    pub fn remove_lane(&self, place: &str, lane: &str) -> Result<(), String> {
        self.forget(&TargetId::lane(place, lane))
    }

    /// Close the target's Studio and stop its sync, then drop it with its place file.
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

    /// Switch the target to another sync mode, restarting its sync if it ran.
    pub fn set_mode(self: &Arc<Self>, id: &TargetId, mode: SyncMode) -> Result<(), String> {
        let running = {
            let mut state = self.lock();
            let target = state.target(id)?;
            if target.mode == mode {
                return Ok(());
            }
            target.syncing()
        };
        self.stop(id);
        self.lock().target(id)?.mode = mode;
        self.changed(id);
        if running {
            self.serve(id)?;
        }
        Ok(())
    }

    /// Turn two-way sync on or off: whether edits made in the target's Studios are written to its
    /// files. For a place, its lanes follow. On by default.
    pub fn set_writeback(&self, id: &TargetId, on: bool) -> Result<(), String> {
        let affected: Vec<TargetId> = {
            let mut state = self.lock();
            state.target(id)?;
            let place = id.lane.is_none();
            let affected: Vec<TargetId> =
                state.targets.keys().filter(|t| *t == id || (place && t.place == id.place)).cloned().collect();
            for target in &affected {
                if let Some(target) = state.targets.get_mut(target) {
                    target.writeback = on;
                }
            }
            affected
        };
        for target in &affected {
            self.log(target, if on { "Two-way sync on" } else { "Two-way sync off: Studio edits stay in Studio" });
            self.changed(target);
        }
        Ok(())
    }

    /// Protect a place, or stop: protected, file changes never reach its Studio (it opens the live
    /// place); Studio's edits still come back, and divergences can only keep Studio. Lanes open
    /// place files of their own, so they are never protected.
    pub fn set_protected(&self, id: &TargetId, on: bool) -> Result<(), String> {
        if id.lane.is_some() {
            return Err("Lanes open a place file of their own; only a place is protected".into());
        }
        let bridges = {
            let mut state = self.lock();
            let target = state.target(id)?;
            if target.protected == on {
                return Ok(());
            }
            target.protected = on;
            state.syncing_bridges(id, &self.link)
        };
        bridges.into_iter().for_each(|bridge| self.link.nudge(bridge));
        let line = if on { "Protected: file changes never reach this Studio" } else { "No longer protected" };
        self.log(id, line);
        self.changed(id);
        Ok(())
    }

    /// Send file changes to the server of a playtest running in the target's Studio too, or stop.
    /// For a place, its lanes follow. Off by default.
    pub fn set_playtest_sync(&self, id: &TargetId, on: bool) -> Result<(), String> {
        let affected: Vec<TargetId> = {
            let mut state = self.lock();
            state.target(id)?;
            let place = id.lane.is_none();
            let affected: Vec<TargetId> =
                state.targets.keys().filter(|t| *t == id || (place && t.place == id.place)).cloned().collect();
            for target in &affected {
                if let Some(target) = state.targets.get_mut(target) {
                    target.playtest_sync = on;
                }
            }
            affected
        };
        for target in &affected {
            self.changed(target);
        }
        Ok(())
    }

    /// Every place and lane, places first.
    pub fn targets(&self) -> Vec<TargetId> {
        self.lock().targets.keys().cloned().collect()
    }

    pub fn status(&self, id: &TargetId) -> Option<Status> {
        let state = self.lock();
        let journal = state.targets.get(id).map(|t| self.journal(id, t));
        state.status(id, &self.link, journal)
    }

    /// The target's recent sync log, oldest first.
    pub fn logs(&self, id: &TargetId) -> Vec<LogLine> {
        self.lock().targets.get(id).map(|t| t.logs.iter().cloned().collect()).unwrap_or_default()
    }

    /// The file a synced instance comes from, by its Hangar id, while the target syncs in Hangar mode.
    pub fn owner(&self, id: &TargetId, instance: &str) -> Result<Option<PathBuf>, String> {
        let sync = self.lock().target(id)?.hangar.clone();
        let sync = sync.ok_or_else(|| format!("{id} does not sync with Hangar right now"))?;
        Ok(sync.tree().owner(instance).map(Path::to_path_buf))
    }

    // ------------------------------------------------------------- sync

    /// Start the target's sync in its mode: Hangar loads its tree and watches its files, a tool's
    /// server runs on a free port and is waited on until it answers (30 s at most). Answers the tool
    /// server's port. A sync already running is kept. Blocks, so call it off the UI thread.
    pub fn serve(self: &Arc<Self>, id: &TargetId) -> Result<Option<u16>, String> {
        let (mode, running) = {
            let mut state = self.lock();
            if state.closing {
                return Err("Hangar is closing".into());
            }
            let target = state.target(id)?;
            let running = target.server.as_ref().zip(target.port).map(|(server, port)| (port, server.id));
            (target.mode.clone(), running.ok_or(target.hangar.is_some()))
        };
        match (mode, running) {
            (SyncMode::None, _) | (SyncMode::Hangar, Err(true)) => Ok(None),
            (SyncMode::Hangar, _) => self.start_hangar(id).map(|()| None),
            (_, Ok((port, server))) => self.wait_listening(id, server, port).map(Some),
            (_, Err(_)) => {
                let (port, server, listens) = self.spawn_server(id)?;
                match listens {
                    true => self.wait_listening(id, server, port).map(Some),
                    false => Ok(Some(port)),
                }
            }
        }
    }

    /// Load the target's tree, watch its files, and write its sourcemap.
    fn start_hangar(self: &Arc<Self>, id: &TargetId) -> Result<(), String> {
        let (folder, project) = {
            let mut state = self.lock();
            let target = state.target(id)?;
            (target.folder.clone(), target.project_file.clone())
        };
        let tree = Tree::open(&folder.join(&project)).inspect_err(|error| self.log(id, error))?;
        let (roots, errors, map) = (tree.watched_roots(), tree.errors(), tree.sourcemap());
        let sourcemap = folder.join("sourcemap.json");
        let written = std::fs::read_to_string(&sourcemap).unwrap_or_default();
        let sync = Arc::new(HangarSync {
            tree: Mutex::new(tree),
            watcher: OnceLock::new(),
            sourcemap: (sourcemap, Mutex::new(written)),
        });
        let errors: Vec<String> = errors.iter().map(|e| file_error(&folder, &e.path, &e.message)).collect();
        {
            let mut guard = self.lock();
            let state = &mut *guard;
            let target = state.target(id)?;
            if target.hangar.is_some() {
                return Ok(()); // started by another caller meanwhile
            }
            target.hangar = Some(Arc::clone(&sync));
            (target.revision, target.fresh) = (0, None);
            target.patches.clear();
            target.file_errors = errors.clone();
            // Studios that synced an earlier tree match this one first.
            for bridge in state.bridges.values_mut().filter(|b| b.target.as_ref() == Some(id)) {
                bridge.sync = Applied::default();
            }
        }
        let (engine, weak_sync, target) = (Arc::downgrade(self), Arc::downgrade(&sync), id.clone());
        let watcher = Watcher::new(roots, move |paths| {
            if let (Some(engine), Some(sync)) = (engine.upgrade(), weak_sync.upgrade()) {
                engine.on_files(&target, &sync, paths);
            }
        });
        match watcher {
            Ok(watcher) => drop(sync.watcher.set(watcher)),
            Err(error) => {
                if let Some(target) = self.lock().targets.get_mut(id) {
                    target.hangar = None;
                }
                self.log(id, &error);
                return Err(error);
            }
        }
        if let Err(error) = sync.write_sourcemap(&map) {
            self.log(id, &error);
        }
        self.log(id, &format!("Hangar sync: watching {project}"));
        for error in &errors {
            self.log(id, &format!("Error: {error}"));
        }
        let bridges = self.lock().syncing_bridges(id, &self.link);
        bridges.into_iter().for_each(|bridge| self.link.nudge(bridge));
        self.changed(id);
        Ok(())
    }

    /// The watcher's batch of changed paths: refresh the tree, queue the patch for every Studio of
    /// the target, and log what changed.
    fn on_files(&self, id: &TargetId, sync: &Arc<HangarSync>, paths: Vec<PathBuf>) {
        let (patch, errors, rebuilt) = {
            let mut tree = sync.tree();
            let patch = tree.refresh(&paths);
            let rebuilt = patch.is_some().then(|| (tree.watched_roots(), tree.sourcemap()));
            (patch, tree.errors(), rebuilt)
        };
        self.after_refresh(id, sync, patch, errors, rebuilt, None);
    }

    /// Take in a refresh of the target's tree: watch its new roots, write its sourcemap, queue the
    /// patch for its Studios (`origin`, the Studio whose edit it was, already has it), and log
    /// what changed.
    fn after_refresh(
        &self,
        id: &TargetId,
        sync: &Arc<HangarSync>,
        patch: Option<Patch>,
        errors: Vec<FileError>,
        rebuilt: Option<(Vec<PathBuf>, Value)>,
        origin: Option<u64>,
    ) {
        let mut lines = Vec::new();
        if let Some((roots, map)) = rebuilt {
            let watching = sync.watcher.get().map_or(Ok(()), |watcher| watcher.set_roots(roots));
            lines.extend(watching.err());
            lines.extend(sync.write_sourcemap(&map).err());
        }
        let (bridges, changed) = {
            let mut guard = self.lock();
            let state = &mut *guard;
            let Some(target) =
                state.targets.get_mut(id).filter(|t| t.hangar.as_ref().is_some_and(|h| Arc::ptr_eq(h, sync)))
            else {
                return; // stopped meanwhile
            };
            let errors: Vec<String> = errors.iter().map(|e| file_error(&target.folder, &e.path, &e.message)).collect();
            let fresh: Vec<String> = errors.iter().filter(|e| !target.file_errors.contains(e)).cloned().collect();
            let cleared = errors.is_empty() && !target.file_errors.is_empty();
            let changed = patch.is_some() || errors != target.file_errors;
            target.file_errors = errors;
            if let Some(patch) = &patch {
                lines.push(format!(
                    "Revision {}: {} removed, {} added, {} updated",
                    patch.revision,
                    patch.removed.len(),
                    patch.added.len(),
                    patch.updated.len()
                ));
                target.revision = patch.revision;
                target.patches.push_back(Queued::new(patch, origin));
                if target.patches.len() > PATCHES_KEPT {
                    target.patches.pop_front();
                }
            }
            lines.extend(fresh.into_iter().map(|error| format!("Error: {error}")));
            if cleared {
                lines.push("Every file loads again".into());
            }
            (state.syncing_bridges(id, &self.link), changed)
        };
        bridges.into_iter().for_each(|bridge| self.link.nudge(bridge));
        for line in lines {
            self.log(id, &line);
        }
        if changed {
            self.changed(id);
        }
    }

    /// What a bridge's poll answer carries for Hangar sync, all of it to send at once: `hydrate`
    /// (the tree to match) for a Studio whose map is unknown or too far behind, else `sync`, the
    /// next patch it lacks; and `owned` (see `Tree::owned`) once, for a Studio that opened Hangar's
    /// place file and sends its edits back.
    fn sync_answer(&self, bridge: u64) -> Map<String, Value> {
        let mut answer = Map::new();
        let (sync, hydrate) = {
            let mut guard = self.lock();
            let state = &mut *guard;
            let Some(b) = state.bridges.get(&bridge) else { return answer };
            let Some(target) = b.target.as_ref().and_then(|t| state.targets.get(t)) else { return answer };
            if !b.takes_sync(target) {
                return answer;
            }
            let Some(sync) = target.hangar.clone() else { return answer };
            let owned = b.writes() && !b.sync.owned_sent;
            let next = match b.sync.at {
                // A protected target's Studios are matched, never sent file changes.
                Some(_) if target.protected => Ok(None),
                Some(at) if at >= target.revision => Ok(None),
                Some(at) => target.patches.iter().find(|q| q.revision == at + 1).map(Some).ok_or(()),
                None => Err(()),
            };
            match next {
                Ok(next) => {
                    let next = next.map(|q| (q.revision, q.for_bridge(bridge)));
                    if let Some((revision, patch)) = next {
                        answer.insert("sync".into(), patch);
                        if let Some(b) = state.bridges.get_mut(&bridge) {
                            b.sync.sent = Some(revision);
                        }
                    }
                    if !owned {
                        return answer;
                    }
                    (sync, false)
                }
                Err(()) => (sync, true),
            }
        };
        let (revision, tree) = {
            let tree = sync.tree();
            match hydrate {
                true => (tree.revision(), tree.hydrate()),
                false => (tree.revision(), json!(tree.owned())),
            }
        };
        let mut state = self.lock();
        let Some(b) = state.bridges.get_mut(&bridge) else { return Map::new() };
        b.sync.owned_sent = true;
        if hydrate {
            // Optimistic: a hydrate that fails leaves the old map, so the next patch fails and asks again.
            (b.sync.at, b.sync.sent) = (Some(revision), None);
            answer.insert("hydrate".into(), tree.get("children").cloned().unwrap_or_else(|| json!([])));
        } else {
            answer.insert("owned".into(), tree);
        }
        answer
    }

    /// Whether a bridge that sends its Studio's edits back should: its target syncs with Hangar
    /// with two-way sync on. None for a bridge that does not send them.
    fn writeback_for(&self, bridge: u64) -> Option<bool> {
        let state = self.lock();
        let watches =
            |b: &&Bridge| b.context == Context::Edit && b.status.bridge.is_some_and(|v| v >= WRITEBACK_BRIDGE);
        let b = state.bridges.get(&bridge).filter(watches)?;
        let target = state.targets.get(b.target.as_ref()?)?;
        // A Studio locked out in Team Create stops watching too.
        Some(target.writeback && target.hangar.is_some() && b.locked_by.is_none())
    }

    /// Edits made in a bridge's Studio (POST /changes): write them to the target's files and queue
    /// the change for its other Studios. Answers the bridge with the new ids of what it renamed,
    /// moved and added, and what was not written.
    pub(crate) fn studio_changes(&self, bridge: u64, body: Changes) -> Value {
        let refused = |why: String| json!({ "remap": [], "adopted": [], "skipped": [why] });
        let found = {
            let state = self.lock();
            let b = state.bridges.get(&bridge).filter(|b| b.writes());
            match b.and_then(|b| Some((b, b.target.clone()?))) {
                None => Err("This Studio is not syncing with Hangar".to_string()),
                Some((b, id)) => match state.targets.get(&id) {
                    Some(t) if !t.writeback => Err(format!("Two-way sync is off for {id}")),
                    Some(t) if t.hangar.is_some() => {
                        let protected = t.protected;
                        // What this Studio has not applied yet: there the files win.
                        let at = body.synced.or(b.sync.at);
                        let pending: HashSet<String> = t
                            .patches
                            .iter()
                            .filter(|q| q.origin != Some(bridge) && at.is_none_or(|at| q.revision > at))
                            .flat_map(|q| q.touched.iter().cloned())
                            .collect();
                        let differs: HashSet<String> = b
                            .diverged
                            .iter()
                            .filter(|d| d.kind == DivergenceKind::Differs)
                            .filter_map(|d| d.key.split_once(':').map(|(_, id)| id.to_string()))
                            .collect();
                        Ok((id.clone(), t.hangar.clone().expect("checked"), pending, differs, protected))
                    }
                    _ => Err(format!("{id} does not sync with Hangar right now")),
                },
            }
        };
        let (id, sync, pending, differs, protected) = match found {
            Ok(found) => found,
            Err(why) => return refused(why),
        };
        // The changes to write, with their places in what the bridge sent: it matches new ids to
        // its changes by position.
        let (mut changes, mut positions, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
        {
            let tree = sync.tree();
            let named = |id: &str| tree.instance_path(id).unwrap_or_else(|| id.to_string());
            for (index, value) in body.changes.iter().enumerate() {
                match Change::from_json(value) {
                    // An addition under a parent the files removed meanwhile fails on its own.
                    Ok(change) if !matches!(change, Change::Added { .. }) && pending.contains(change.id()) => {
                        skipped.push(match protected {
                            true => format!(
                                "{}: its file changed after this Studio matched it, and the place is protected, so                                  neither side wins on its own; reopen the Studio to match again",
                                named(change.id())
                            ),
                            false => {
                                format!("{}: its file changed meanwhile, so Studio gets the file's version", named(change.id()))
                            }
                        })
                    }
                    Ok(change) if differs.contains(change.id()) => skipped
                        .push(format!("{}: Studio and the files disagree here; resolve it first", named(change.id()))),
                    Ok(change) => {
                        changes.push(change);
                        positions.push(index);
                    }
                    Err(error) => skipped.push(format!("A change Studio sent: {error}")),
                }
            }
        }
        let mut done = self.write_changes(&id, &sync, &changes, Some(bridge), skipped.clone());
        for (change, _) in &mut done.adopted {
            *change = positions.get(*change).copied().unwrap_or(*change);
        }
        let mut reply = done.reply();
        if let Some(Value::Array(lines)) = reply.get_mut("skipped") {
            lines.splice(0..0, skipped.into_iter().map(Value::String));
        }
        reply
    }

    /// Write changes made in a Studio (`origin`, its bridge) to the target's files, refresh its
    /// tree, queue the patch for its Studios, and log what was written. `skipped` are changes
    /// refused before writing, logged with the rest.
    fn write_changes(
        &self,
        id: &TargetId,
        sync: &Arc<HangarSync>,
        changes: &[Change],
        origin: Option<u64>,
        skipped: Vec<String>,
    ) -> WriteBack {
        let Some((folder, journal)) = self.lock().targets.get(id).map(|t| (t.folder.clone(), self.journal(id, t)))
        else {
            return WriteBack::default();
        };
        let (done, errors, rebuilt) = {
            let mut tree = sync.tree();
            let watcher = sync.watcher.get();
            let done = tree.write_back(changes, Some(&journal), &|path| {
                if let Some(watcher) = watcher {
                    watcher.ignore_next_write(path);
                }
            });
            let rebuilt = done.patch.is_some().then(|| (tree.watched_roots(), tree.sourcemap()));
            (done, tree.errors(), rebuilt)
        };
        self.after_refresh(id, sync, done.patch.clone(), errors, rebuilt, origin);
        let shown = |path: &Path| path.strip_prefix(&folder).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let files: Vec<String> = done
            .files
            .iter()
            .map(|file| match &file.action {
                FileAction::Wrote => format!("wrote {}", shown(&file.path)),
                FileAction::Created => format!("created {}", shown(&file.path)),
                FileAction::Deleted => format!("deleted {}", shown(&file.path)),
                FileAction::Moved { from } => format!("moved {} to {}", shown(from), shown(&file.path)),
            })
            .collect();
        let skipped: Vec<String> =
            skipped.into_iter().chain(done.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason))).collect();
        // "Studio edit: wrote ..." then a "Not written: ..." line per skipped change; the first
        // line carries the batch.
        let lines: Vec<String> = (!files.is_empty())
            .then(|| format!("Studio edit: {}", files.join(", ")))
            .into_iter()
            .chain(skipped.iter().map(|line| format!("Not written: {line}")))
            .collect();
        let mut write = Some(StudioWrite { files, skipped });
        for line in &lines {
            self.log_with(id, line, write.take());
        }
        done
    }

    /// The journal folder for a target's writeback, in the data folder: one per target folder.
    fn journal(&self, id: &TargetId, target: &Target) -> PathBuf {
        let key = target.folder.to_string_lossy().to_lowercase().replace('/', "\\");
        let name = format!("{}-{}", file_stem(&id.to_string()), short_hash(key.trim_end_matches('\\')));
        self.data_dir.join("journal").join(name)
    }

    /// Resolve divergences (by `Divergence::key`, see `Status::diverged`) in favor of the files,
    /// pushed to Studio, or of Studio, written to the files. Blocks until Studio has done its part.
    pub fn resolve(&self, id: &TargetId, keys: &[String], keep: Keep) -> Result<String, String> {
        let (sync, mut by_bridge) = {
            let state = self.lock();
            let target = state.targets.get(id).ok_or_else(|| missing(id))?;
            let sync = target.hangar.clone().ok_or_else(|| format!("{id} does not sync with Hangar right now"))?;
            if target.protected && keep == Keep::Files {
                return Err(format!(
                    "{id} is protected: files never reach its Studio. Keep Studio, or turn protection off."
                ));
            }
            let keys: Vec<String> = match keys.is_empty() {
                // No keys: every divergence.
                true => state
                    .bridges_of(id, Context::Edit, &self.link)
                    .iter()
                    .flat_map(|(_, b)| b.diverged.iter().map(|d| d.key.clone()))
                    .collect(),
                false => keys.to_vec(),
            };
            let mut by_bridge: BTreeMap<u64, Vec<Divergence>> = BTreeMap::new();
            for key in &keys {
                let found = state
                    .bridges_of(id, Context::Edit, &self.link)
                    .into_iter()
                    .find_map(|(bridge, b)| b.diverged.iter().find(|d| d.key == *key).map(|d| (bridge, d.clone())));
                let (bridge, divergence) = found.ok_or_else(|| format!("{id} has no divergence {key}"))?;
                by_bridge.entry(bridge).or_default().push(divergence);
            }
            (sync, by_bridge)
        };
        let local = |d: &Divergence| d.key.split_once(':').map_or(String::new(), |(_, local)| local.to_string());
        let mut resolved = 0;
        for (bridge, items) in std::mem::take(&mut by_bridge) {
            let of = |kind: DivergenceKind| items.iter().filter(move |d| d.kind == kind).map(local);
            match keep {
                Keep::Files => {
                    let args = {
                        let tree = sync.tree();
                        let updated: Vec<Value> = of(DivergenceKind::Differs)
                            .filter_map(|id| Some(json!({ "id": id, "source": tree.source(&id)? })))
                            .collect();
                        let added: Vec<Value> =
                            of(DivergenceKind::FilesOnly).filter_map(|id| Some(tree.subtree(&id)?.to_json())).collect();
                        let discard: Vec<String> = of(DivergenceKind::StudioOnly).collect();
                        json!({ "keep": "files", "updated": updated, "added": added, "discard": discard })
                    };
                    self.link.run(bridge, "resolve", args, COMMAND_TIMEOUT)?;
                }
                Keep::Studio => {
                    // Off the list first, so the edits Studio sends for them are written.
                    self.drop_divergences(bridge, &items);
                    let removed: Vec<Change> = of(DivergenceKind::FilesOnly).map(|id| Change::Removed { id }).collect();
                    if !removed.is_empty() {
                        self.write_changes(id, &sync, &removed, None, Vec::new());
                    }
                    let send: Vec<String> = of(DivergenceKind::Differs).collect();
                    let extra: Vec<String> = of(DivergenceKind::StudioOnly).collect();
                    if !send.is_empty() || !extra.is_empty() {
                        let args = json!({ "keep": "studio", "send": send, "extra": extra });
                        self.link.run(bridge, "resolve", args, COMMAND_TIMEOUT)?;
                    }
                }
            }
            self.drop_divergences(bridge, &items);
            resolved += items.len();
        }
        self.changed(id);
        let side = if keep == Keep::Files { "the files" } else { "Studio" };
        Ok(format!("Resolved {resolved} in favor of {side}"))
    }

    fn drop_divergences(&self, bridge: u64, items: &[Divergence]) {
        if let Some(b) = self.lock().bridges.get_mut(&bridge) {
            b.diverged.retain(|d| !items.iter().any(|i| i.key == d.key));
        }
    }

    /// Flush the target's watcher, then wait (`timeout` at most) until every Studio of a
    /// Hangar-synced target has applied its latest revision. Errors name why one has not.
    fn sync_barrier(&self, id: &TargetId, timeout: Duration) -> Result<(), String> {
        let Some(sync) = self.lock().targets.get(id).and_then(|t| t.hangar.clone()) else { return Ok(()) };
        std::thread::sleep(SETTLE);
        if let Some(watcher) = sync.watcher.get() {
            watcher.flush();
        }
        drop(sync);
        self.wait_until(timeout, || !matches!(self.synced(id), Ok(false)));
        match self.synced(id) {
            Ok(true) => Ok(()),
            Err(problem) => Err(problem),
            Ok(false) => {
                let status = self.status(id).ok_or_else(|| missing(id))?;
                let behind = status.studios.iter().find(|s| s.applied < Some(status.sync.revision));
                let at = behind.and_then(|s| s.applied).map_or("none yet".into(), |at| at.to_string());
                Err(format!(
                    "{id}'s Studio has not applied revision {} after {} seconds (it has applied {at}). Its Output may \
                     say why.",
                    status.sync.revision,
                    timeout.as_secs()
                ))
            }
        }
    }

    /// Whether every Studio of a Hangar-synced target has applied its latest revision: Ok(true) yes
    /// (or nothing syncs), Ok(false) not yet, Err why one cannot.
    fn synced(&self, id: &TargetId) -> Result<bool, String> {
        let status = self.status(id).ok_or_else(|| missing(id))?;
        if status.protected {
            return Ok(true); // nothing is sent to wait for
        }
        if let Some(problem) = status.studios.iter().find_map(|s| s.problem.as_ref()) {
            return Err(format!("{id}'s Studio {problem}"));
        }
        Ok(status.studios.iter().all(|s| s.applied >= Some(status.sync.revision)))
    }

    /// Spawn the tool's server in a kill-on-close job and read its output on a thread of its own.
    /// Answers its port, the server's id, and whether it listens on that port.
    fn spawn_server(self: &Arc<Self>, id: &TargetId) -> Result<(u16, u64, bool), String> {
        let listening = procs::listeners().unwrap_or_default();
        let (port, server, reader, shown, listens) = {
            let mut state = self.lock();
            let taken: HashSet<u16> =
                state.targets.iter().filter(|(other, _)| *other != id).filter_map(|(_, t)| t.port).collect();
            state.server_seq += 1;
            let server_id = state.server_seq;
            let target = state.target(id)?;
            if let (Some(server), Some(port)) = (&target.server, target.port) {
                return Ok((port, server.id, true)); // started by another caller meanwhile
            }
            let port = match target.port {
                Some(port) if !listening.contains_key(&port) => port,
                _ => pick_port(FIRST_PORT, |port| taken.contains(&port) || listening.contains_key(&port))
                    .ok_or("No free port for the sync server")?,
            };
            let (mut command, shown, listens) =
                serve_command(&target.mode, &target.folder, &target.project_file, port)?;
            let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
            command
                .current_dir(&target.folder)
                .stdin(Stdio::null())
                .stdout(writer.try_clone().map_err(|e| e.to_string())?)
                .stderr(writer);
            let (child, job) = Job::spawn(&mut command).map_err(|e| format!("Could not run {shown}: {e}"))?;
            drop(command); // closes our copies of the pipe's write end, so reading ends with the tool
            let phase = if listens { Phase::Starting } else { Phase::Listening };
            target.server = Some(Server { child, job, phase, id: server_id });
            target.port = Some(port);
            (port, server_id, reader, shown, listens)
        };
        self.log(id, &format!("$ {shown}"));
        self.changed(id);
        let engine = Arc::clone(self);
        let id = id.clone();
        std::thread::spawn(move || engine.read_server(&id, server, reader));
        Ok((port, server, listens))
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
        self.log(id, &format!("[exited with code {shown}]"));
        self.changed(id);
        self.notice(format!("{id}: its sync server stopped unexpectedly (code {shown}). See its log."));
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
                    return Err(format!("The sync server stopped before serving {id}: {detail}"));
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
                return Err(format!("The sync server did not start serving {id} within 30 seconds. See its log."));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Stop the target's sync: Hangar's watcher, or the tool's server and everything it started.
    pub fn stop(&self, id: &TargetId) {
        let (server, hangar) = {
            let mut state = self.lock();
            let Some(target) = state.targets.get_mut(id) else { return };
            target.patches.clear();
            target.fresh = None;
            (target.server.take(), target.hangar.take())
        };
        if let Some(server) = server {
            server.end();
            self.log(id, "[stopped]");
        }
        if hangar.is_some() {
            self.log(id, "Hangar sync stopped");
        }
        self.changed(id);
    }

    // ------------------------------------------------------------- Studio

    /// Open the target's place in Studio, shown or hidden, starting its sync first. A Studio already
    /// open (such as one that outlived a restart of Hangar) is only shown or hidden. Waits for the
    /// bridge to report (3 minutes at most for a new Studio, 15 s for one already open), then, in
    /// Hangar mode, for the Studio to catch up.
    pub fn open_studio(self: &Arc<Self>, id: &TargetId, hidden: bool) -> Result<Status, String> {
        self.serve(id)?;
        if self.studio_open(id) {
            self.set_hidden(id, hidden)?;
            // One that outlived a restart of Hangar reconnects within a few seconds of it.
            self.wait_until(BRIDGE_TTL, || self.lock().bridge(id, Context::Edit, &self.link).is_some());
            self.wait_until(CONNECT_TIMEOUT, || !matches!(self.synced(id), Ok(false)));
            return self.status(id).ok_or_else(|| missing(id));
        }
        let place = self.lock().target(id)?.place.clone();
        let link = match &place {
            StudioPlace::Published { place_id, universe_id } => launch_uri(*place_id, *universe_id),
            StudioPlace::Local { file } => {
                let path = self.data_dir.join("places").join(file);
                // The bridge activates only in Studios Hangar opened: it finds this token on load.
                let token = self.issue_token();
                let fresh =
                    self.build_place(id, &path, &token).map_err(|e| format!("Could not build {id}'s place: {e}"))?;
                self.lock().target(id)?.fresh = fresh;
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
        self.wait_until(CONNECT_TIMEOUT, || !matches!(self.synced(id), Ok(false)));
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

    /// Build the target's place file at `path` in process, with the one-time token its bridge
    /// activates with and the bridge port that confirms it. Answers the revision a Studio opening it
    /// starts at, when the target syncs with Hangar.
    fn build_place(&self, id: &TargetId, path: &Path, token: &str) -> Result<Option<u64>, String> {
        let (sync, project) = {
            let mut state = self.lock();
            let target = state.target(id)?;
            (target.hangar.clone(), target.folder.join(&target.project_file))
        };
        let port = bridge::port().to_string();
        let attributes = [("HangarToken", token), ("HangarPort", port.as_str())];
        let (bytes, revision) = match &sync {
            Some(sync) => {
                let tree = sync.tree();
                (tree.place_file(&attributes)?, Some(tree.revision()))
            }
            None => (Tree::open(&project)?.place_file(&attributes)?, None),
        };
        let places = path.parent().ok_or("Invalid place folder")?;
        std::fs::create_dir_all(places).map_err(|e| format!("Could not make {}: {e}", places.display()))?;
        std::fs::write(path, bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        self.log(id, &format!("Built {file}"));
        Ok(revision)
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

    /// Close the target's Studio by force. Only a Studio Hangar opened is closed; unsaved changes
    /// there are lost.
    pub fn close_studio(&self, id: &TargetId) -> Result<(), String> {
        let (_, pid) = self.studio(id)?;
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

    /// Run Luau in the target's Studio with plugin permissions: in Edit mode, once every file change
    /// has synced (see `sync_barrier`), or in a running playtest's server. Answers {"success",
    /// "returnValue", "output"}: what it returned and printed.
    pub fn run_luau(&self, id: &TargetId, code: &str, context: Context) -> Result<Value, String> {
        let args = json!({ "code": code });
        match context {
            Context::Edit => {
                self.edit_bridge(id)?;
                self.sync_barrier(id, SYNC_TIMEOUT)?;
                self.command(id, "luau", args, LUAU_TIMEOUT)
            }
            Context::Server => self.link.run(self.server_bridge(id)?, "luau", args, LUAU_TIMEOUT),
            Context::Client => Err("Luau runs in Edit mode or in a playtest's server, not in a client".into()),
        }
    }

    /// Start a playtest in the target's Studio once every file change has synced. Returns once its
    /// server's bridge reports, so Luau can run there.
    pub fn start_playtest(&self, id: &TargetId, mode: Playtest) -> Result<(), String> {
        let args = match mode {
            Playtest::Play => json!({ "mode": "play" }),
            Playtest::Run => json!({ "mode": "run" }),
            Playtest::Multiplayer(players) => json!({ "mode": "multi", "players": players }),
        };
        self.edit_bridge(id)?;
        self.sync_barrier(id, SYNC_TIMEOUT)?;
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

    // ------------------------------------------------------------- Studio places

    /// Studios whose bridge is active, in Edit mode, the most recent first: what `import` reads.
    pub fn studios(&self) -> Vec<OpenStudio> {
        let state = self.lock();
        let mut found: Vec<(&u64, &Bridge)> =
            state.bridges.iter().filter(|(id, b)| live(**id, b, &self.link) && b.context == Context::Edit).collect();
        found.sort_by_key(|(_, b)| std::cmp::Reverse(b.seen));
        let open = |(id, b): (&u64, &Bridge)| OpenStudio {
            bridge: *id,
            place_id: b.place.0,
            universe_id: b.place.1,
            name: b.place.2.clone(),
            syncs: b.target.as_ref().map(TargetId::to_string),
        };
        found.into_iter().map(open).collect()
    }

    /// Fails with what to do when a bridge is older than `version`, which `what` needs.
    fn require(&self, bridge: u64, version: u32, what: &str) -> Result<(), String> {
        let state = self.lock();
        let b = state.bridges.get(&bridge).ok_or("That Studio's Hangar bridge is gone")?;
        match b.status.bridge.unwrap_or(0) {
            loaded if loaded < version => Err(format!(
                "{what} needs Hangar bridge {version}; this Studio runs {loaded}. Update the bridge in Settings > \
                 Agents, then reopen the Studio."
            )),
            _ => Ok(()),
        }
    }

    /// A bridge's large result, posted to /upload (see `run_for_upload`).
    pub(crate) fn upload(&self, bridge: u64, upload: Value) {
        self.lock().uploads.insert(bridge, upload);
    }

    /// Run a command whose result is too large for a poll: the bridge posts it to /upload, then
    /// answers the command.
    fn run_for_upload(&self, bridge: u64, action: &str, args: Value) -> Result<Value, String> {
        self.lock().uploads.remove(&bridge);
        self.link.run(bridge, action, args, EXPORT_TIMEOUT)?;
        self.lock().uploads.remove(&bridge).ok_or_else(|| "Studio did not send its result".to_string())
    }

    /// Make a Rojo project named `name` in `folder` (missing or empty) from the place open in the
    /// Studio of `bridge` (see `studios`): its containers' children, written as two-way sync
    /// would write them, and a default.project.json. Terrain and service properties stay in Studio.
    pub fn import(&self, bridge: u64, folder: &Path, name: &str) -> Result<hangar_sync::Imported, String> {
        if std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err(format!("{} is not empty; import into an empty folder", folder.display()));
        }
        self.require(bridge, PLAYTEST_BRIDGE, "Import place")?;
        let export = self.run_for_upload(bridge, "export", json!({}))?;
        let roots = export_roots(&export)?;
        hangar_sync::import(folder, name, &roots)
    }

    /// Select in the target's Studio the instances `file` makes (a script, a model file or a
    /// directory). Answers their paths in the place.
    pub fn select(&self, id: &TargetId, file: &Path) -> Result<Vec<String>, String> {
        let sync = self.lock().target(id)?.hangar.clone();
        let sync = sync.ok_or_else(|| format!("{id} does not sync with Hangar right now"))?;
        let (ids, paths): (Vec<String>, Vec<String>) = {
            let tree = sync.tree();
            tree.made_from(file).into_iter().filter_map(|i| Some((i.clone(), tree.instance_path(&i)?))).unzip()
        };
        if ids.is_empty() {
            return Err(format!("No synced instance comes from {}", file.display()));
        }
        let bridge = self.edit_bridge(id)?;
        self.require(bridge, PLAYTEST_BRIDGE, "Selecting in Studio")?;
        self.command(id, "select", json!({ "ids": ids }), COMMAND_TIMEOUT)?;
        Ok(paths)
    }

    /// Render the target's Studio viewport to a PNG in the data folder's renders (see `render`):
    /// framed on the part or model at `instance` (its path in the place, "Workspace/Map/Door"), or
    /// what the camera sees. `width` in pixels, the bridge's default when None.
    pub fn render(
        &self,
        id: &TargetId,
        instance: Option<&str>,
        width: Option<u32>,
    ) -> Result<crate::render::Rendered, String> {
        let bridge = self.edit_bridge(id)?;
        self.require(bridge, PLAYTEST_BRIDGE, "Render")?;
        let path: Option<Vec<&str>> = instance.map(|i| i.split('/').filter(|n| !n.is_empty()).collect());
        let upload = self.run_for_upload(bridge, "render", json!({ "path": path, "width": width }))?;
        let last = instance.and_then(|i| i.rsplit('/').find(|n| !n.is_empty())).unwrap_or("view");
        let name: String =
            last.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
        let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
        crate::render::save(&self.data_dir.join("renders"), &format!("{name}-{at}"), &upload)
    }

    /// What a bridge says is selected in its Studio, kept with the file each instance comes from.
    pub(crate) fn report_selection(&self, bridge: u64, selection: Selection) {
        let found = {
            let state = self.lock();
            let target = state.bridges.get(&bridge).and_then(|b| b.target.clone());
            target.and_then(|t| {
                let found = state.targets.get(&t)?;
                Some((found.hangar.clone(), found.folder.clone(), t))
            })
        };
        let Some((sync, folder, target)) = found else { return };
        let mut selected: Vec<Selected> = Vec::new();
        if let Some(sync) = sync {
            let tree = sync.tree();
            for id in selection.ids.iter().take(MAX_SELECTED) {
                let Some(instance) = tree.instance_path(id) else { continue };
                let file = tree.owner(id).map(|path| relative_to(&folder, path));
                selected.push(Selected { instance, file });
            }
        }
        let room = MAX_SELECTED.saturating_sub(selected.len());
        let others = selection.others.into_iter().take(room).filter(|path| path.len() <= MAX_PLACE_NAME);
        selected.extend(others.map(|instance| Selected { instance, file: None }));
        let changed = {
            let mut state = self.lock();
            let Some(b) = state.bridges.get_mut(&bridge) else { return };
            let changed = b.selection != selected;
            b.selection = selected;
            changed
        };
        if changed {
            self.changed(&target);
        }
    }

    /// Type check the target's files with luau-lsp (see `check`): `files` relative to its folder,
    /// none for all of it. Uses the live sourcemap while it syncs with Hangar, else one built now.
    /// Blocks while luau-lsp runs.
    pub fn check(&self, id: &TargetId, files: &[PathBuf]) -> Result<crate::check::Checked, String> {
        let (folder, project, live) = {
            let mut state = self.lock();
            let target = state.target(id)?;
            (target.folder.clone(), target.folder.join(&target.project_file), target.hangar.is_some())
        };
        let sourcemap = match live && folder.join("sourcemap.json").is_file() {
            true => folder.join("sourcemap.json"),
            false => {
                let map = Tree::open(&project)?.sourcemap();
                let key = folder.to_string_lossy().to_lowercase();
                let path = self.data_dir.join("luau-lsp").join(format!("{}-sourcemap.json", short_hash(&key)));
                std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
                std::fs::write(&path, map.to_string()).map_err(|e| format!("Could not write the sourcemap: {e}"))?;
                path
            }
        };
        let definitions = crate::check::definitions(&self.data_dir);
        let mut checked = crate::check::check(&folder, &sourcemap, definitions.as_deref().ok(), files)?;
        if let Err(error) = definitions {
            checked.note = Some(format!("{error}. {}", checked.note.unwrap_or_default()).trim().to_string());
        }
        Ok(checked)
    }

    // ------------------------------------------------------------- the bridge port

    /// A bridge's poll: record what it says, then answer at once with a sync it lacks, or hold it
    /// until its next command or sync (BRIDGE_HOLD at most). Answers {"command", "sync"|"hydrate",
    /// "owned", "writeback"}.
    pub(crate) fn poll_bridge(self: &Arc<Self>, id: u64, mut poll: Poll, connection: Option<(u16, u16)>) -> Value {
        let mut result = poll.result.take().map(|result| {
            let outcome = match result.ok {
                true => Ok(result.value),
                false => Err(result.value.as_str().unwrap_or("The command failed in Studio").to_string()),
            };
            (result.id, outcome)
        });
        self.report_bridge(id, poll, connection);
        let deadline = Instant::now() + BRIDGE_HOLD;
        loop {
            let mut answer = self.sync_answer(id);
            let urgent = !answer.is_empty();
            let hold = if urgent { Duration::ZERO } else { deadline.saturating_duration_since(Instant::now()) };
            let command = self.link.poll(id, result.take(), hold);
            // A nudge with nothing new for this bridge (another Studio's patch) holds on.
            if command.is_some() || urgent || Instant::now() >= deadline {
                answer.insert("command".into(), json!(command));
                if let Some(on) = self.writeback_for(id) {
                    answer.insert("writeback".into(), json!(on));
                }
                return Value::Object(answer);
            }
        }
    }

    /// The Studio process at the other end of a bridge port connection.
    fn connection_studio(connection: Option<(u16, u16)>) -> Option<u32> {
        let (client, server) = connection?;
        procs::connection_owner(client, server).filter(|pid| procs::is_studio(*pid))
    }

    /// Record a bridge's poll, with how Hangar sync went in its Studio.
    pub(crate) fn report_bridge(self: &Arc<Self>, id: u64, poll: Poll, connection: Option<(u16, u16)>) {
        let known = self.lock().bridges.get(&id).and_then(|b| b.pid);
        let pid = known.or_else(|| Self::connection_studio(connection));
        let hidden = pid.and_then(studio_process::hidden).unwrap_or(false);
        if let Some(pid) = pid.filter(|_| hidden) {
            studio_process::watch(pid); // again after a restart of Hangar
        }
        let foreground = pid.is_some_and(studio_process::foreground);
        let owners = if poll.context == Context::Edit { Vec::new() } else { owners(pid) };
        let place_name = poll.place_name.clone().filter(|name| poll.place_id == 0 && name.len() <= MAX_PLACE_NAME);
        // Where its hydrate found Studio and files apart, worked out before the engine's lock (the
        // tree's lock comes first).
        let diverged = poll.diverged.as_ref().filter(|_| poll.context == Context::Edit).and_then(|diverged| {
            let (sync, folder) = {
                let state = self.lock();
                let target = state.resolve(poll.place_id, place_name.as_deref(), pid)?;
                let t = state.targets.get(&target)?;
                (t.hangar.clone()?, t.folder.clone())
            };
            let tree = sync.tree();
            Some(divergences(&tree, &folder, id, diverged))
        });
        let now = Instant::now();
        let (changed, idle, logs) = {
            let mut guard = self.lock();
            let state = &mut *guard;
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
            let synced = target.as_ref().and_then(|t| state.targets.get_mut(t)).filter(|t| t.hangar.is_some());
            let syncs = synced.is_some();
            let mut logs = Vec::new();
            let sync = match (before.filter(|b| b.target == target), synced) {
                (_, None) => Applied::default(),
                (Some(before), Some(t)) => before.sync.clone().report(&poll, t.revision, &mut logs),
                // New to the engine: a Studio opening Hangar's place file starts at its revision;
                // any other (a published place, a reloaded plugin, a restarted Hangar) matches first.
                (None, Some(t)) => {
                    let opened = t.opened.is_some_and(|o| o.pid.is_none() || o.pid == pid);
                    let fresh = if poll.context == Context::Edit && opened { t.fresh.take() } else { None };
                    Applied { at: fresh, ..Applied::default() }
                }
            };
            let same = before.filter(|b| b.target == target && syncs);
            let diverged = match (diverged, poll.hydrated) {
                (Some(diverged), _) => diverged,
                (None, Some(_)) => Vec::new(),
                (None, None) => same.map(|b| b.diverged.clone()).unwrap_or_default(),
            };
            if !diverged.is_empty() && poll.hydrated.is_some() {
                logs.push(format!(
                    "Studio and the files disagree in {} places; Studio edits there are not written until each is \
                     resolved",
                    diverged.len()
                ));
            }
            let selection = before.filter(|b| b.target == target).map(|b| b.selection.clone()).unwrap_or_default();
            let name = place_name.clone().or(poll.place_name.clone()).unwrap_or_default();
            let locked_by = poll.locked_by.clone().filter(|_| poll.context == Context::Edit);
            if locked_by.is_some() && before.is_none_or(|b| b.locked_by != locked_by) {
                logs.push(format!(
                    "Team Create: {} syncs this place, so this Studio does not",
                    locked_by.as_deref().unwrap_or("")
                ));
            }
            let bridge = Bridge {
                context: poll.context,
                status: poll.status,
                seen: now,
                pid,
                target: target.clone(),
                active,
                hidden,
                closing: closing || idle.is_some(),
                sync,
                diverged,
                place: (poll.place_id, poll.game_id.unwrap_or(0), name),
                locked_by,
                selection,
            };
            let before = state.bridges.get(&id);
            if before.map(Bridge::shown) != Some(bridge.shown()) {
                changed.extend(before.and_then(|b| b.target.clone()));
                changed.extend(target.clone());
            }
            state.bridges.insert(id, bridge);
            (changed, idle.zip(target.clone()), target.map(|t| (t, logs)))
        };
        if let Some(pid) = pid {
            self.watch_exit(pid);
        }
        if let Some((target, logs)) = logs {
            for line in logs {
                self.log(&target, &line);
            }
        }
        for target in &changed {
            self.changed(target);
        }
        if let Some((minutes, target)) = idle {
            let engine = Arc::clone(self);
            std::thread::spawn(move || engine.close_idle(&target, id, minutes));
        }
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

impl Applied {
    /// Take in what a poll says of sync in a Studio already known: the revision it applied (only
    /// one of the current tree's, so once its map is known), and an error, after which it matches
    /// the tree again. Lines for the target's log go to `logs`.
    fn report(mut self, poll: &Poll, revision: u64, logs: &mut Vec<String>) -> Applied {
        if let (Some(at), Some(synced)) = (self.at, poll.synced.filter(|synced| *synced <= revision)) {
            self.at = Some(at.max(synced));
            if self.error.as_ref().is_some_and(|(failed, _)| *failed < synced) {
                self.error = None;
            }
        }
        if let Some(error) = &poll.sync_error {
            let failed = self.sent.or(self.at).unwrap_or(0);
            logs.push(format!("Studio could not apply revision {failed}: {error}"));
            // A failed patch was undone whole; match the tree again. A failed hydrate is not retried.
            if !error.starts_with("Hydrate failed") {
                self.at = None;
            }
            self.error = Some((failed, error.clone()));
        }
        if let Some(h) = poll.hydrated {
            logs.push(format!(
                "Studio matched {} instances ({} missing, {} only in Studio)",
                h.matched, h.missing, h.extra
            ));
        }
        self
    }
}

/// A hydrate's divergences as the window and agents show them, keyed `<bridge>:<id or extra key>`.
/// Ids the tree no longer has are left out.
fn divergences(tree: &Tree, folder: &Path, bridge: u64, diverged: &Diverged) -> Vec<Divergence> {
    let file = |id: &str| {
        tree.owner(id).map(|path| path.strip_prefix(folder).unwrap_or(path).to_string_lossy().replace('\\', "/"))
    };
    let known = |kind: DivergenceKind, ids: &[String]| {
        ids.iter()
            .filter_map(|id| {
                let instance = tree.instance_path(id)?;
                Some(Divergence { key: format!("{bridge}:{id}"), kind, instance, file: file(id) })
            })
            .collect::<Vec<_>>()
    };
    let mut out = known(DivergenceKind::Differs, &diverged.differs);
    out.extend(known(DivergenceKind::FilesOnly, &diverged.missing));
    out.extend(diverged.extra.iter().filter_map(|extra| {
        let parent = tree.instance_path(&extra.parent)?;
        Some(Divergence {
            key: format!("{bridge}:{}", extra.key),
            kind: DivergenceKind::StudioOnly,
            instance: if parent.is_empty() { extra.name.clone() } else { format!("{parent}/{}", extra.name) },
            file: None,
        })
    }));
    out
}

/// A file error as the window and agents show it: its path inside the target's folder.
fn file_error(folder: &Path, path: &Path, message: &str) -> String {
    format!("{}: {message}", relative_to(folder, path))
}

/// `path` inside `folder`, with forward slashes, as the window and agents show it.
fn relative_to(folder: &Path, path: &Path) -> String {
    path.strip_prefix(folder).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// The containers an export holds: `{"roots": [{"path": ["ReplicatedStorage"], "className",
/// "children": "<base64 rbxm>"}]}`. Untrusted: it came over the bridge port.
fn export_roots(export: &Value) -> Result<Vec<ImportRoot>, String> {
    use base64::Engine as _;
    let roots = export.get("roots").and_then(Value::as_array).ok_or("Studio's export has no roots")?;
    roots
        .iter()
        .map(|root| {
            let path: Vec<String> = root
                .get("path")
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let class = root.get("className").and_then(Value::as_str).unwrap_or_default().to_string();
            let fine = |name: &String| !name.is_empty() && name.len() <= 100 && !name.contains(['/', '\\']);
            if path.is_empty() || path.len() > 2 || !path.iter().all(fine) || class.is_empty() {
                return Err("Studio's export names a container Hangar does not import".to_string());
            }
            let children = match root.get("children").and_then(Value::as_str) {
                Some(b64) if !b64.is_empty() => base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| format!("{}: the model is not base64: {e}", path.join("/")))?,
                _ => Vec::new(),
            };
            Ok(ImportRoot { path, class, children })
        })
        .collect()
}

impl Target {
    fn new(
        folder: PathBuf,
        project_file: String,
        place: StudioPlace,
        mode: SyncMode,
        opened: Option<Opened>,
    ) -> Target {
        Target {
            folder,
            project_file,
            place,
            mode,
            port: None,
            server: None,
            hangar: None,
            revision: 0,
            patches: VecDeque::new(),
            file_errors: Vec::new(),
            writeback: true,
            protected: false,
            playtest_sync: false,
            fresh: None,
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
    fn place_files_have_the_name_the_bridge_recognizes_and_stay_the_same() {
        let file = local_file("My Game/lane 1", Path::new(r"C:\Games\MyGame\"));
        assert_eq!(file, local_file("My Game/lane 1", Path::new("c:/games/mygame")));
        let (stem, suffix) = file.strip_suffix(".rbxl").unwrap().rsplit_once('-').unwrap();
        assert_eq!(stem, "My_Game_lane_1");
        assert!(suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(file, local_file("My Game/lane 1", Path::new(r"C:\Games\Other")));
    }

    fn poll(place_id: u64, place_name: Option<&str>, context: Context) -> Poll {
        Poll {
            place_id,
            place_name: place_name.map(str::to_string),
            context,
            status: Reported { bridge: Some(SYNC_BRIDGE), ..Reported::default() },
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
        let lobby = engine.add_place("Lobby", &place, Some((123456, 654321)), SyncMode::Rojo).unwrap();
        let lane = TargetId::lane("Lobby", "fix-door");
        let file = local_file("Lobby-fix-door", &lane_folder);
        engine.lock().targets.insert(
            lane.clone(),
            Target::new(
                lane_folder.clone(),
                "default.project.json".into(),
                StudioPlace::Local { file: file.clone() },
                SyncMode::Rojo,
                None,
            ),
        );

        engine.report_bridge(1, poll(0, Some(&file), Context::Edit), None);
        let lane_status = engine.status(&lane).unwrap();
        assert_eq!((lane_status.studio, lane_status.sync.state), (StudioState::Shown, SyncState::Off));
        assert_eq!(engine.status(&lobby).unwrap().studio, StudioState::Closed);
        assert_eq!(engine.edit_bridge(&lane), Ok(1));
        assert!(engine.edit_bridge(&lobby).is_err());

        // A place file of the same name under a published ID, or another file, is not the lane's.
        engine.report_bridge(2, poll(0, Some("Other-00000000.rbxl"), Context::Edit), None);
        engine.report_bridge(3, poll(123456, None, Context::Edit), None);
        assert_eq!(engine.edit_bridge(&lobby), Ok(3));

        engine.report_output(batch(0, Some(&file), &[("hello", Level::Output), ("oops", Level::Error)]), None);
        engine.report_output(batch(123456, None, &[("lobby line", Level::Info)]), None);
        let page = engine.output(&lane, 0, Level::Output, 10).unwrap();
        assert_eq!(page.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["hello", "oops"]);
        let errors = engine.output(&lane, 0, Level::Warning, 10).unwrap();
        assert_eq!(errors.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["oops"]);
        assert!(engine.output(&lane, page.next, Level::Output, 10).unwrap().lines.is_empty());
        assert_eq!(engine.output(&lobby, 0, Level::Output, 10).unwrap().lines.len(), 1);

        // A multiplayer playtest and the bridge version show in the lane's status; bridges before 4
        // report them as `rojo`.
        let old: Poll = serde_json::from_value(json!({ "placeId": 0, "placeName": file, "context": "edit",
            "rojo": { "status": "Connected", "bridge": 3, "playtest": "multi", "players": 3 } }))
        .unwrap();
        engine.report_bridge(1, old, None);
        let lane_status = engine.status(&lane).unwrap();
        assert_eq!((lane_status.playtest, lane_status.bridge), (Some(Playtest::Multiplayer(3)), Some(3)));
    }

    #[test]
    fn idle_close_takes_a_week_at_most() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("game.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let id = engine.add_place("Lobby", dir.path(), None, SyncMode::None).unwrap();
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

    /// A lane syncing a one-script place with Hangar, its place file built as for a Studio opening.
    fn hangar_lane() -> (tempfile::TempDir, Arc<Engine>, TargetId, String) {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("game");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        let project = r#"{"name": "Game", "tree": {"$className": "DataModel",
            "ServerScriptService": {"$className": "ServerScriptService", "Main": {"$path": "src/main.server.luau"}}}}"#;
        std::fs::write(folder.join("default.project.json"), project).unwrap();
        std::fs::write(folder.join("src/main.server.luau"), "print(1)").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let lane = engine.add_lane("Lobby", "a1", &folder, SyncMode::Hangar).unwrap();
        engine.serve(&lane).unwrap();
        let file = match &engine.status(&lane).unwrap().place {
            StudioPlace::Local { file } => file.clone(),
            other => panic!("{other:?}"),
        };
        let fresh = engine.build_place(&lane, &dir.path().join("data/places").join(&file), "token").unwrap();
        let mut state = engine.lock();
        let target = state.targets.get_mut(&lane).unwrap();
        (target.fresh, target.opened) = (fresh, Some(Opened { pid: None, hidden: true }));
        drop(state);
        (dir, engine, lane, file)
    }

    /// Edit the lane's script and refresh as the watcher would.
    fn edit(engine: &Arc<Engine>, lane: &TargetId, source: &str) {
        let folder = engine.status(lane).unwrap().folder;
        let script = folder.join("src/main.server.luau");
        std::fs::write(&script, source).unwrap();
        let sync = engine.lock().targets[lane].hangar.clone().unwrap();
        engine.on_files(lane, &sync, vec![std::path::absolute(script).unwrap()]);
    }

    /// The `hydrate` or `sync` a bridge's answer carries.
    fn next(engine: &Arc<Engine>, bridge: u64) -> Option<(&'static str, Value)> {
        let answer = engine.sync_answer(bridge);
        ["hydrate", "sync"].into_iter().find_map(|key| Some((key, answer.get(key)?.clone())))
    }

    fn synced(place_name: &str, revision: Option<u64>) -> Poll {
        Poll { synced: revision, ..poll(0, Some(place_name), Context::Edit) }
    }

    #[test]
    fn patches_queue_for_every_studio_until_each_applies_them() {
        let (_dir, engine, lane, file) = hangar_lane();
        assert!(_dir.path().join("game/sourcemap.json").is_file(), "the sourcemap is written");
        // The Studio Hangar opened starts at its place file's revision: nothing to send.
        engine.report_bridge(1, synced(&file, None), None);
        assert_eq!(next(&engine, 1), None);
        assert_eq!(engine.synced(&lane), Ok(true));

        edit(&engine, &lane, "print(2)");
        let (kind, patch) = next(&engine, 1).unwrap();
        assert_eq!((kind, patch["revision"].as_u64()), ("sync", Some(1)));
        assert_eq!(patch["updated"][0]["source"], "print(2)");
        assert_eq!(engine.synced(&lane), Ok(false), "sent is not applied");
        assert_eq!(engine.status(&lane).unwrap().sync.state, SyncState::Serving);

        // Another Studio of the lane (a reloaded plugin) matches the tree first.
        engine.report_bridge(2, synced(&file, Some(9)), None);
        let (kind, tree) = next(&engine, 2).unwrap();
        assert_eq!(kind, "hydrate");
        assert_eq!(tree[0]["name"], "ServerScriptService");
        assert_eq!(next(&engine, 2), None, "a hydrated Studio is at the tree's revision");

        engine.report_bridge(1, synced(&file, Some(1)), None);
        assert_eq!(next(&engine, 1), None);
        assert_eq!(engine.synced(&lane), Ok(true));
        assert_eq!(engine.status(&lane).unwrap().sync.state, SyncState::Connected);

        // A patch the Studio failed to apply is reported, and the Studio matches the tree again.
        edit(&engine, &lane, "print(3)");
        assert_eq!(next(&engine, 1).unwrap().0, "sync");
        let failed = Poll { sync_error: Some("Unknown instance id".into()), ..synced(&file, Some(1)) };
        engine.report_bridge(1, failed, None);
        let error = engine.synced(&lane).unwrap_err();
        assert!(error.contains("could not apply revision 2: Unknown instance id"), "{error}");
        assert_eq!(next(&engine, 1).unwrap().0, "hydrate");
        // Its next change applies, which clears the error.
        edit(&engine, &lane, "print(4)");
        assert_eq!(next(&engine, 1).unwrap().0, "sync");
        engine.report_bridge(1, synced(&file, Some(3)), None);
        for revision in [2, 3] {
            engine.report_bridge(2, synced(&file, Some(revision - 1).filter(|r| *r > 1)), None);
            assert_eq!(next(&engine, 2).unwrap().1["revision"], revision, "it catches up one by one");
        }
        engine.report_bridge(2, synced(&file, Some(3)), None);
        assert_eq!(engine.synced(&lane), Ok(true));
    }

    #[test]
    fn the_barrier_waits_for_every_studio_and_names_why_one_cannot_sync() {
        let (_dir, engine, lane, file) = hangar_lane();
        engine.report_bridge(1, synced(&file, None), None);
        assert_eq!(engine.sync_barrier(&lane, Duration::ZERO), Ok(()));

        // An edit the watcher has not delivered yet: the barrier flushes it, then waits for Studio.
        let folder = engine.status(&lane).unwrap().folder;
        std::fs::write(folder.join("src/main.server.luau"), "print(2)").unwrap();
        let error = engine.sync_barrier(&lane, Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("has not applied revision 1"), "{error}");
        let studio = {
            let engine = Arc::clone(&engine);
            let file = file.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                engine.report_bridge(1, synced(&file, Some(1)), None);
                engine.changed(&TargetId::lane("Lobby", "a1"));
            })
        };
        assert_eq!(engine.sync_barrier(&lane, Duration::from_secs(5)), Ok(()));
        studio.join().unwrap();

        // A Studio whose bridge cannot sync fails at once, not after the timeout.
        let old = Poll { status: Reported { bridge: Some(3), ..Reported::default() }, ..synced(&file, None) };
        engine.report_bridge(2, old, None);
        let started = Instant::now();
        let error = engine.sync_barrier(&lane, Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("runs Hangar bridge 3"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// The lane's Main script id, from its tree.
    fn main_id(engine: &Arc<Engine>, lane: &TargetId) -> String {
        let sync = engine.lock().targets[lane].hangar.clone().unwrap();
        let tree = sync.tree().hydrate();
        tree["children"][0]["children"][0]["id"].as_str().unwrap().to_string()
    }

    fn writer(place_name: &str, synced: Option<u64>) -> Poll {
        let status = Reported { bridge: Some(WRITEBACK_BRIDGE), ..Reported::default() };
        Poll { status, synced, ..poll(0, Some(place_name), Context::Edit) }
    }

    fn source_change(id: &str, source: &str, synced: Option<u64>) -> Changes {
        Changes { synced, changes: vec![json!({ "kind": "source", "id": id, "source": source })] }
    }

    #[test]
    fn studio_edits_are_written_and_reach_the_other_studios_without_echoing_back() {
        let (dir, engine, lane, file) = hangar_lane();
        let script = dir.path().join("game/src/main.server.luau");
        // The Studio Hangar opened gets the owned ids once; another Studio of the lane matches the tree.
        engine.report_bridge(1, writer(&file, None), None);
        engine.report_bridge(2, writer(&file, None), None);
        let first = engine.sync_answer(1);
        assert!(first.contains_key("owned") && !first.contains_key("sync"), "{first:?}");
        assert!(engine.sync_answer(1).is_empty(), "owned goes once");
        let other = engine.sync_answer(2);
        assert!(other.contains_key("hydrate") && !other.contains_key("owned"));
        assert_eq!(engine.writeback_for(1), Some(true));

        let main = main_id(&engine, &lane);
        let reply = engine.studio_changes(1, source_change(&main, "print('studio')", None));
        assert_eq!(reply["skipped"], json!([]));
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "print('studio')");
        // The Studio that made the edit gets only its revision; the other gets the change.
        assert_eq!(
            engine.sync_answer(1).get("sync"),
            Some(&json!({ "revision": 1, "removed": [], "added": [], "updated": [] }))
        );
        assert_eq!(engine.sync_answer(2)["sync"]["updated"][0]["source"], "print('studio')");
        // The watcher sees Hangar's own write, which changes nothing more.
        std::thread::sleep(SETTLE * 3);
        engine.lock().targets[&lane].hangar.clone().unwrap().watcher.get().unwrap().flush();
        assert_eq!(engine.status(&lane).unwrap().sync.revision, 1);
        assert!(engine.logs(&lane).iter().any(|l| l.text == "Studio edit: wrote src/main.server.luau"));
        let journal = std::fs::read_dir(dir.path().join("data/journal")).unwrap().next().unwrap().unwrap().path();
        let entry = std::fs::read_dir(journal).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read_to_string(entry.join("src/main.server.luau")).unwrap(), "print(1)");

        // A file change the Studio has not applied yet wins over its edit to the same script.
        edit(&engine, &lane, "print('agent')");
        let reply = engine.studio_changes(1, source_change(&main, "print('stale')", Some(1)));
        assert!(reply["skipped"][0].as_str().unwrap().contains("its file changed meanwhile"), "{reply}");
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "print('agent')");
    }

    #[test]
    fn two_way_sync_can_be_off_and_lanes_follow_their_place() {
        let (dir, engine, lane, file) = hangar_lane();
        let folder = dir.path().join("game");
        let place = engine.add_place("Lobby", &folder, Some((123456, 654321)), SyncMode::Hangar).unwrap();
        engine.report_bridge(1, writer(&file, None), None);
        engine.set_writeback(&place, false).unwrap();
        assert!(!engine.status(&lane).unwrap().writeback, "the lane follows its place");
        assert_eq!(engine.writeback_for(1), Some(false));
        let reply = engine.studio_changes(1, source_change(&main_id(&engine, &lane), "print(9)", None));
        assert!(reply["skipped"][0].as_str().unwrap().contains("Two-way sync is off"));
        assert_eq!(std::fs::read_to_string(folder.join("src/main.server.luau")).unwrap(), "print(1)");
        // A new lane of a place with it off starts off.
        let other = engine.add_lane("Lobby", "b2", &folder, SyncMode::Hangar).unwrap();
        assert!(!engine.status(&other).unwrap().writeback);
    }

    #[test]
    fn a_divergence_is_listed_and_holds_back_studio_edits_there() {
        let (dir, engine, lane, file) = hangar_lane();
        let main = main_id(&engine, &lane);
        engine.report_bridge(1, writer(&file, None), None);
        let hydrated = Poll {
            hydrated: Some(crate::bridge::Hydrated { matched: 2, missing: 0, extra: 1 }),
            diverged: Some(Diverged {
                differs: vec![main.clone()],
                missing: Vec::new(),
                extra: vec![crate::bridge::Extra {
                    key: "x1".into(),
                    parent: engine.lock().targets[&lane].hangar.clone().unwrap().tree().hydrate()["children"][0]["id"]
                        .as_str()
                        .unwrap()
                        .into(),
                    name: "Spare".into(),
                    class_name: "Script".into(),
                }],
            }),
            ..writer(&file, None)
        };
        engine.report_bridge(1, hydrated, None);
        let diverged = engine.status(&lane).unwrap().sync.diverged;
        assert_eq!(
            diverged,
            vec![
                Divergence {
                    key: format!("1:{main}"),
                    kind: DivergenceKind::Differs,
                    instance: "ServerScriptService/Main".into(),
                    file: Some("src/main.server.luau".into()),
                },
                Divergence {
                    key: "1:x1".into(),
                    kind: DivergenceKind::StudioOnly,
                    instance: "ServerScriptService/Spare".into(),
                    file: None,
                },
            ]
        );
        let reply = engine.studio_changes(1, source_change(&main, "print('studio')", None));
        assert!(reply["skipped"][0].as_str().unwrap().contains("resolve it first"), "{reply}");
        assert_eq!(std::fs::read_to_string(dir.path().join("game/src/main.server.luau")).unwrap(), "print(1)");
        assert!(engine.resolve(&lane, &["1:nope".into()], Keep::Files).is_err());
    }

    /// A poll from a bridge 6 in `context`.
    fn bridge6(place_id: u64, place_name: Option<&str>, context: Context) -> Poll {
        let status = Reported { bridge: Some(PLAYTEST_BRIDGE), ..Reported::default() };
        Poll { status, ..poll(place_id, place_name, context) }
    }

    #[test]
    fn a_protected_place_matches_its_studio_but_never_sends_it_files() {
        let (dir, engine, _lane, _file) = hangar_lane();
        let place =
            engine.add_place("Lobby", &dir.path().join("game"), Some((123456, 654321)), SyncMode::Hangar).unwrap();
        engine.set_protected(&place, true).unwrap();
        assert!(engine.set_protected(&TargetId::lane("Lobby", "a1"), true).is_err(), "lanes are never protected");
        engine.serve(&place).unwrap();
        engine.report_bridge(1, bridge6(123456, None, Context::Edit), None);
        assert_eq!(next(&engine, 1).unwrap().0, "hydrate", "it is matched, so its edits can come back");
        let script = dir.path().join("game/src/main.server.luau");
        std::fs::write(&script, "print(2)").unwrap();
        let sync = engine.lock().targets[&place].hangar.clone().unwrap();
        engine.on_files(&place, &sync, vec![std::path::absolute(&script).unwrap()]);
        assert_eq!(engine.status(&place).unwrap().sync.revision, 1);
        assert_eq!(next(&engine, 1), None, "no file change is sent");
        assert_eq!(engine.synced(&place), Ok(true), "and nothing is waited on");
        let error = engine.resolve(&place, &[], Keep::Files).unwrap_err();
        assert!(error.contains("protected"), "{error}");
    }

    #[test]
    fn a_playtest_server_takes_file_changes_only_with_playtest_sync_on() {
        let (_dir, engine, lane, file) = hangar_lane();
        engine.report_bridge(1, writer(&file, None), None);
        engine.report_bridge(2, bridge6(0, Some(&file), Context::Server), None);
        assert!(engine.sync_answer(2).is_empty(), "off by default");
        engine.set_playtest_sync(&lane, true).unwrap();
        assert_eq!(next(&engine, 2).unwrap().0, "hydrate");
        edit(&engine, &lane, "print(2)");
        assert_eq!(next(&engine, 2).unwrap().1["updated"][0]["source"], "print(2)");
        // The playtest is not one of the lane's Studios: it never holds up the barrier.
        engine.report_bridge(1, writer(&file, Some(1)), None);
        assert_eq!(engine.synced(&lane), Ok(true));
        let old = Poll {
            status: Reported { bridge: Some(WRITEBACK_BRIDGE), ..Reported::default() },
            ..bridge6(0, Some(&file), Context::Server)
        };
        engine.report_bridge(3, old, None);
        assert!(engine.sync_answer(3).is_empty(), "an older bridge cannot sync a playtest");
    }

    #[test]
    fn in_team_create_a_studio_locked_out_does_not_sync() {
        let (_dir, engine, lane, file) = hangar_lane();
        let locked = Poll { locked_by: Some("Alex Rivera".into()), ..bridge6(0, Some(&file), Context::Edit) };
        engine.report_bridge(1, locked, None);
        assert!(engine.sync_answer(1).is_empty());
        let status = engine.status(&lane).unwrap();
        assert_eq!(status.sync.locked_by.as_deref(), Some("Alex Rivera"));
        assert!(status.studios.is_empty(), "it is not one of the lane's syncing Studios");
        assert_eq!(engine.synced(&lane), Ok(true));
        // Once it holds the lock, it syncs.
        engine.report_bridge(1, bridge6(0, Some(&file), Context::Edit), None);
        assert_eq!(engine.status(&lane).unwrap().sync.locked_by, None);
        assert_eq!(engine.status(&lane).unwrap().studios.len(), 1);
    }

    #[test]
    fn a_studio_selection_names_the_files_behind_it_and_studios_are_listed() {
        let (_dir, engine, lane, file) = hangar_lane();
        let main = main_id(&engine, &lane);
        engine.report_bridge(1, Poll { game_id: Some(654321), ..bridge6(0, Some(&file), Context::Edit) }, None);
        let selection = Selection { ids: vec![main, "gone".into()], others: vec!["Workspace/Camera".into()] };
        engine.report_selection(1, selection);
        assert_eq!(
            engine.status(&lane).unwrap().sync.selection,
            vec![
                Selected { instance: "ServerScriptService/Main".into(), file: Some("src/main.server.luau".into()) },
                Selected { instance: "Workspace/Camera".into(), file: None },
            ]
        );
        let open = engine.studios();
        assert_eq!(open.len(), 1);
        assert_eq!((open[0].bridge, open[0].universe_id, open[0].syncs.as_deref()), (1, 654321, Some("Lobby/a1")));
        assert_eq!(open[0].name, file);
    }

    #[test]
    fn exports_name_only_containers_hangar_imports() {
        let fine = json!({ "roots": [{ "path": ["StarterPlayer", "StarterPlayerScripts"],
            "className": "StarterPlayerScripts", "children": "" }] });
        assert_eq!(export_roots(&fine).unwrap()[0].path, ["StarterPlayer", "StarterPlayerScripts"]);
        for bad in [
            json!({}),
            json!({ "roots": [{ "path": ["../x"], "className": "Folder" }] }),
            json!({ "roots": [{ "path": ["A", "B", "C"], "className": "Folder" }] }),
        ] {
            assert!(export_roots(&bad).is_err(), "{bad}");
        }
    }
}

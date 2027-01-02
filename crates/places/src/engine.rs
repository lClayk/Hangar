//! The app's engine: targets (places and lanes) in their sync modes, the Studio windows Hangar
//! opens for them, and the bridges reporting from those windows. Hangar Sync itself, the bridge
//! port and the Studio tools are `hangar_server`'s, shared with the hangar-sync CLI; this adds what
//! only the app does. Every method can be called from any thread; changes are reported through the
//! event callback, never while a lock is held.
//!
//! Hangar mode syncs through the server. Rojo, Argon and Custom run that tool's server in a
//! kill-on-close job; its own plugin connects (Rojo's by itself, with HangarRojo installed), and
//! Hangar's bridge still runs Luau and playtests.
//! None syncs nothing.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use hangar_control::{FilesSynced, LuauContext, ReadOutput, Render, Rendered, RunLuau};
use hangar_core::{
    KeepCursor, OpenStudio, Pulled, RojoAction, RojoBackup, RojoDone, RojoSync, ScriptRef, StudioWrite, SyncMode,
    SyncState, SyncStatus,
};
use hangar_server::{
    BRIDGE_PORT, BRIDGE_TTL, Connection, Context, Edited, Event, Exit, Host, Keep, LogLine, MAX_PLACE_NAME,
    OutputBatch, OutputPage, Playtest, Poll, Reference, Removed, RenderError, RojoLink, RojoOffer, RojoState, Route,
    SYNC_TIMEOUT, Server, Sourcemap, StudioOnly, SyncTool, TargetId, Unchecked, Unsaved, aimed, dialect, file_stem,
    project_file, short_hash,
};
use hangar_sync::Dialect;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::procs::{self, Job};
use crate::studio_process::Opening;
use crate::unsaved::Outward;
use crate::{backups, install, pull, putback, studio_mcp, studio_process, unsaved};

/// Tool servers take the first free port from here. Rojo Manager numbers its projects up from 34872.
pub const FIRST_PORT: u16 = 34900;
/// The longest idle close: a week.
pub const MAX_IDLE_CLOSE: u32 = 7 * 24 * 60;
/// How long a new tool server has to start listening.
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a new Studio has to load and its bridge to report.
const REPORT_TIMEOUT: Duration = Duration::from_secs(180);
/// How often, and how long into that wait, its log is read for Studio refusing to open it (see
/// `studio_process::refused`), which it does within seconds.
const REFUSAL_CHECK: Duration = Duration::from_secs(2);
const REFUSAL_WINDOW: Duration = Duration::from_secs(30);
/// How long a pull waits for Rojo to connect again once its server is back.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(40);
// Opening a Studio (starting its tool server, the bridge reporting) ends before the agent's call
// gives up, so a bridge that never reports reaches the agent as open_studio's error.
const _: () = assert!(
    START_TIMEOUT.as_secs() + REPORT_TIMEOUT.as_secs() + BRIDGE_TTL.as_secs() < hangar_control::STUDIO_OPEN_SECS
);
/// A Rojo or Argon server that stops by itself is started again, at most this often in the window.
const CRASH_RESTARTS: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// How long a Studio told to fall silent after a video may still play.
#[cfg(windows)]
const FALL_SILENT: Duration = Duration::from_millis(300);
/// Held while a video has its Studio play behind other windows and while it ends that, so one that
/// starts as another of the same Studio ends keeps its sound, and the last to end always ends it.
#[cfg(windows)]
static HEARING: Mutex<()> = Mutex::new(());
/// The videos recording across calls (see `Render::record`), by their Studio's process. One that
/// stopped by itself waits here for its stop, or the next start in that Studio, which drops it.
#[cfg(windows)]
static RECORDINGS: Mutex<BTreeMap<u32, Recording>> = Mutex::new(BTreeMap::new());

/// A video recording across calls: how to stop it, the thread that records it and answers with it,
/// and whether Studio had the latest files when it began.
#[cfg(windows)]
struct Recording {
    control: Arc<crate::video::Control>,
    thread: std::thread::JoinHandle<Result<Rendered, String>>,
    files: Option<FilesSynced>,
}

/// After a video of Studio `pid` (the target's) ended: when it was the last to hear a hushed Studio
/// behind other windows, Studio falls silent again and its volume comes back; a hushed one that could
/// not be made to play is why the video is silent.
#[cfg(windows)]
fn heard(
    server: &Server,
    id: &TargetId,
    pid: u32,
    hush: Option<crate::studio_sound::Hush>,
    played: bool,
    mut rendered: Result<Rendered, String>,
) -> Result<Rendered, String> {
    let hushed = hush.is_some();
    let turn = HEARING.lock().unwrap_or_else(|p| p.into_inner());
    if played && hush.as_ref().is_some_and(crate::studio_sound::Hush::last) {
        server.hear(id, None);
        studio_process::refocus(pid);
        // It plays on for a moment, which the hush covers.
        std::thread::sleep(FALL_SILENT);
    }
    drop(hush);
    drop(turn);
    if let Ok(Rendered { video: Some(video), .. }) = &mut rendered
        && hushed
        && !played
        && video.sound == Some(hangar_control::VideoSound::Silent)
    {
        video.sound = Some(hangar_control::VideoSound::Missing(
            "Studio plays nothing behind other windows, and its Hangar plugin could not change that (an older \
             one cannot: reopen that Studio once the plugin is updated)"
                .into(),
        ));
    }
    rendered
}

/// How long the app keeps what it found of a bridge (its process) after it last reported.
const BRIDGE_KEPT: Duration = Duration::from_secs(120);

/// The port to serve the bridges on: HANGAR_BRIDGE_PORT, for a second Hangar beside the installed
/// one (Studios it opens find it through their place file), or BRIDGE_PORT.
pub fn bridge_port() -> u16 {
    std::env::var("HANGAR_BRIDGE_PORT").ok().and_then(|port| port.parse().ok()).unwrap_or(BRIDGE_PORT)
}

/// What a target opens in Studio: its published place, or a place file Hangar builds from its files.
/// Lanes always build their own file, so each has a Studio of its own. A bridge names an unpublished
/// place by its file name, so file names are unique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StudioPlace {
    Published { place_id: u64, universe_id: u64 },
    Local { file: String },
}

/// Proof that a standalone file opened in a new Edit Studio for this caller. A file name
/// alone cannot identify its window. Never persist or transfer ownership across restarts.
#[derive(Debug)]
pub struct FilePreview {
    path: PathBuf,
    bridge: u64,
    pid: u32,
}

impl FilePreview {
    pub fn bridge(&self) -> u64 {
        self.bridge
    }

    pub fn is_open(&self) -> bool {
        procs::is_studio(self.pid)
    }

    fn matches(&self, studio: &OpenStudio, pid: Option<u32>) -> bool {
        studio.bridge == self.bridge && pid == Some(self.pid) && is_file_studio(studio, &self.path)
    }
}

fn is_file_studio(studio: &OpenStudio, path: &Path) -> bool {
    studio.place_id == 0 && path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(studio.name.as_str()))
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

/// What the sync barrier found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Barrier {
    /// Every Studio of the target applied this revision, or nothing is sent to them.
    Synced(u64),
    /// A tool Hangar hears nothing from syncs the target, so this says the result is unverified.
    Unverified(String),
}

/// A running tool server's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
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

/// Everything about one target the window and agents show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The Rojo project folder: the place's own, or the lane's inside the session's working copy.
    pub folder: PathBuf,
    pub place: StudioPlace,
    pub mode: SyncMode,
    /// Its sync, with each Studio of a Hangar-synced target and the revision it applied.
    pub sync: SyncStatus,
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

/// A Studio Hangar opened for a target; `pid` is None when the system did not name its process.
/// `restored`: it was open before Hangar restarted, so what was done there then is unknown.
/// `unseen`: on Hangar's own desktop, known before it has a window to tell by (see
/// `studio_process::unseen`). `by_user`: the user showed or hid it, so agents leave it as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Opened {
    pid: Option<u32>,
    hidden: bool,
    #[serde(default)]
    restored: bool,
    #[serde(default)]
    unseen: bool,
    #[serde(default)]
    by_user: bool,
}

/// Who opens a Studio, and so whether it shows (see `Engine::open_studio`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// The user, to see it: shown, and agents leave it so. `confirmed`: they agreed that showing it
    /// ends its playtest (see `Engine::reopen`).
    User { confirmed: bool },
    /// An agent: a new one opens `hidden` or not. One already open changes only as the agent `asked`,
    /// and not when the user showed or hid it.
    Agent { hidden: bool, asked: Option<bool> },
}

/// A tool's server process.
struct ToolServer {
    child: Child,
    job: Option<Job>,
    phase: Phase,
    /// Tells this server from a later one of the same target.
    id: u64,
}

impl ToolServer {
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

struct Target {
    folder: PathBuf,
    project_file: String,
    place: StudioPlace,
    /// Another published place ID whose Studios this target serves too: a place's test place, while
    /// its own Studio opens the live one (see `set_also`).
    also: Option<u64>,
    mode: SyncMode,
    /// The tool server's port, kept once picked; a place's is kept in ports.json too.
    port: Option<u16>,
    server: Option<ToolServer>,
    /// Rojo and Argon: the project's tree while the server runs (see `keep_sourcemap`).
    sourcemap: Option<Sourcemap>,
    /// Rojo and Argon: why Hangar could not read that tree, while the server runs; its status warns.
    unmapped: Option<String>,
    /// When its server lately stopped by itself.
    crashes: Vec<Instant>,
    /// Rojo mode: copies of what Rojo removed, newest first (see `backups`).
    backups: Vec<RojoBackup>,
    /// A pull is under way.
    pulling: bool,
    idle_close: Option<u32>,
    /// Whether its agent asked for playtests in its Studio to keep the user's cursor; None when it
    /// did not say (see `KeepCursor`).
    keep_cursor: Option<bool>,
    opened: Option<Opened>,
    /// The Studio process whose Edit-mode bridge last reported for it, until that process exits
    /// (see `stalled`).
    reported: Option<u32>,
    /// Held while its Studio is opened, so a second open waits for the first instead of building
    /// its place file again or launching a second Studio.
    opening: Arc<Mutex<()>>,
    /// Held while someone decides whether its Studio shows and does it, so an agent never undoes what
    /// the user chose meanwhile (see `Opened::by_user`). Its own, as a frozen Studio holds it up.
    choosing: Arc<Mutex<()>>,
    /// Its Studio is being opened again to show it, so what agents ask of it waits (see `attend`).
    reopening: bool,
    /// How many playtests are being started there, which count as running (see `Engine::reopen`).
    starting: usize,
    /// The Studio process nothing can show that Hangar could not close when the user asked, which
    /// they may now agree to end anyway (see `close_for_user`).
    kept: Option<u32>,
}

/// What the app found of a bridge: its Studio process and window, and when it was last used.
struct Bridge {
    context: Context,
    pid: Option<u32>,
    target: Option<TargetId>,
    seen: Instant,
    /// When something last happened in its Studio.
    active: Instant,
    hidden: bool,
    /// The last revision it said it applied (see `Poll::synced`).
    synced: Option<u64>,
    closing: IdleClose,
}

/// Where idle close stands for a bridge's Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleClose {
    Waiting,
    /// Being closed for being idle.
    Closing,
    /// Closing failed when it had applied revision `synced` and was last `active`. It tries again
    /// once either moves (an edit written either way, a reconnect, someone using it), not each idle
    /// period.
    Kept {
        synced: Option<u64>,
        active: Instant,
    },
}

impl IdleClose {
    /// This state as a poll finds it, from a bridge that applied revision `synced`, its Studio last
    /// `active`.
    fn polled(self, synced: Option<u64>, active: Instant) -> IdleClose {
        match self {
            IdleClose::Kept { synced: was, active: at } if was != synced || active > at => IdleClose::Waiting,
            state => state,
        }
    }
}

#[derive(Default)]
struct State {
    targets: BTreeMap<TargetId, Target>,
    /// A burst of lane closes needs one cleanup worker and at most one pending pass.
    sweep: Option<std::thread::JoinHandle<()>>,
    sweep_requested: bool,
    bridges: HashMap<u64, Bridge>,
    /// Studio processes a thread waits on to exit.
    watched: HashSet<u32>,
    /// The parent process of each watched one, read once (see `Engine::owners`): reading it walks
    /// every process, and a bridge or its Output asks on every poll and batch.
    parents: HashMap<u32, Option<u32>>,
    /// Studios opened before Hangar last restarted, until their target is added again, and lane
    /// Studios Hangar could not close as what lives only there could not be saved.
    restored: HashMap<TargetId, Restored>,
    /// Places whose sync runs, kept in syncing.json: Hangar quitting leaves it as it was, so the
    /// next start can sync them again (see `syncing`).
    syncing: BTreeSet<TargetId>,
    /// The tool server port each place last used, kept in ports.json, so a Studio plugin set to a
    /// place's port (Argon's, a custom command's) reaches the same place after a restart.
    ports: BTreeMap<TargetId, u16>,
    /// One-time tokens in the place files of Studios Hangar opens, by when they were issued.
    tokens: HashMap<String, Instant>,
    server_seq: u64,
    closing: bool,
    /// Hangar is quitting, so it opens no more Studios (see `Engine::launch`).
    quitting: bool,
    /// The user's keep cursor setting.
    keep_cursor: KeepCursor,
    /// The user's setting to open synced scripts Studio opens in their editor (see `Host::open_script`).
    open_scripts: bool,
    /// Whether hidden Studios open on Hangar's own desktop (see `set_hidden_desktop`).
    hidden_desktop: bool,
    /// Whether every hidden Studio may rest (see `set_rest_all`).
    rest_all: bool,
}

impl State {
    /// Whether a playtest in a Studio of `target`, hidden or shown, keeps the user's cursor. An
    /// `unseen` Studio counts as shown here: Windows keeps the cursor from it, so its games may lock
    /// the mouse as they do for players.
    fn keeps_cursor(&self, target: Option<&TargetId>, hidden: bool) -> bool {
        let agent = target.and_then(|t| self.targets.get(t)).and_then(|t| t.keep_cursor);
        self.keep_cursor.keeps(agent, hidden)
    }

    /// The target whose place a bridge reports; the one Hangar opened in that process first.
    fn resolve(&self, place_id: u64, place_name: Option<&str>, pid: Option<u32>) -> Option<TargetId> {
        let serves = |t: &Target| t.place.matches(place_id, place_name) || (place_id > 0 && t.also == Some(place_id));
        let mut matching = self.targets.iter().filter(|(_, t)| serves(t));
        let first = matching.clone().next().map(|(id, _)| id.clone());
        let opened = matching.find(|(_, t)| pid.is_some() && t.opened.is_some_and(|o| o.pid == pid));
        opened.map(|(id, _)| id.clone()).or(first)
    }

    /// The target of the Edit-mode bridge in one of `owners`, the Studio processes a playtest's
    /// DataModel may belong to (see `owners`).
    fn target_of(&self, owners: &[u32]) -> Option<TargetId> {
        self.edit_bridge_of(owners).and_then(|b| b.target.clone())
    }

    /// The Edit-mode bridge in one of `owners` (see `target_of`).
    fn edit_bridge_of(&self, owners: &[u32]) -> Option<&Bridge> {
        self.bridges.values().find(|b| b.context == Context::Edit && b.pid.is_some_and(|p| owners.contains(&p)))
    }

    /// The process of a bridge's Studio when it may rest (see `Host::rest`): it is hidden and a
    /// lane's, unless all may (see `set_rest_all`), and no other tool syncs there, whose plugin would
    /// hear of a change without the bridge.
    fn rests(&self, bridge: u64) -> Option<u32> {
        let bridge = self.bridges.get(&bridge).filter(|b| b.hidden)?;
        if !self.rest_all && bridge.target.as_ref().is_none_or(|t| t.lane.is_none()) {
            return None;
        }
        let mode = bridge.target.as_ref().and_then(|t| self.targets.get(t)).map(|t| &t.mode);
        bridge.pid.filter(|_| matches!(mode, None | Some(SyncMode::Hangar | SyncMode::None)))
    }

    /// The Rojo server for the Rojo in a bridge's Studio to connect to, while it answers. In a Studio
    /// Hangar opened on a place file built from the same files, Rojo need not ask first.
    fn rojo_offer(&self, bridge: u64) -> Option<RojoOffer> {
        let bridge = self.bridges.get(&bridge)?;
        let target = self.targets.get(bridge.target.as_ref()?)?;
        let server = target.server.as_ref().filter(|s| target.mode == SyncMode::Rojo && s.phase == Phase::Listening)?;
        let opened = target.opened.is_some_and(|o| o.pid.is_none() || o.pid == bridge.pid);
        let accept = opened && matches!(target.place, StudioPlace::Local { .. });
        Some(RojoOffer { id: format!("{}-{}", server.child.id(), server.id), port: target.port?, accept })
    }

    fn target(&mut self, id: &TargetId) -> Result<&mut Target, String> {
        self.targets.get_mut(id).ok_or_else(|| missing(id))
    }
}

/// How a Studio process ended, by its exit code: one with an error code (an NTSTATUS error, such as
/// an access violation) crashed.
fn exit_of(code: Option<u32>) -> Exit {
    match code {
        Some(code) if code >= 0xC000_0000 => Exit::Crashed,
        _ => Exit::Closed,
    }
}

/// The Studio process at the other end of a bridge port connection.
fn connection_studio(connection: Option<Connection>) -> Option<u32> {
    let (client, server) = connection?;
    procs::connection_owner(client, server).filter(|pid| procs::is_studio(*pid))
}

fn missing(id: &TargetId) -> String {
    format!("No place or lane named {id}")
}

/// One of the engine's JSON files in the data folder; the default when it is missing or unreadable.
fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read(path).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
}

/// Write one of the engine's JSON files in the data folder, whole or not at all.
fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    serde_json::to_vec(value).map_err(std::io::Error::other).and_then(|data| hangar_core::write_atomic(path, &data))
}

/// The first port from `first` up that `taken` does not hold.
pub(crate) fn pick_port(first: u16, taken: impl Fn(u16) -> bool) -> Option<u16> {
    (first..=u16::MAX).find(|port| !taken(*port))
}

/// The place file Hangar builds for a target's folder: "<name>-<8 hex>.rbxl", the shape the bridge
/// recognizes, the same for the same folder every time.
fn local_file(name: &str, folder: &Path) -> String {
    let key = folder.to_string_lossy().to_lowercase().replace('/', "\\");
    format!("{}-{}.rbxl", file_stem(name), short_hash(key.trim_end_matches('\\')))
}

/// The place file of `place`'s `lane` in `folder` (see `local_file`).
fn lane_file(place: &str, lane: &str, folder: &Path) -> String {
    local_file(&format!("{place}-{lane}"), folder)
}

/// The project file a target syncs from: `saved` (a place's chosen one) when `folder` has it, else
/// the one discovery finds.
fn chosen_project(folder: &Path, saved: Option<&str>) -> Result<String, String> {
    match saved.filter(|file| folder.join(file).is_file()) {
        Some(file) => Ok(file.to_string()),
        None => project_file(folder),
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

/// The command that serves `project` on `port` in a tool's mode, as the log shows it, and whether
/// the tool listens on that port (a custom command without `{port}` may not).
fn serve_command(mode: &SyncMode, folder: &Path, project: &str, port: u16) -> Result<(Command, String, bool), String> {
    let tool = |name: &str, label: &str, repo: &str| {
        let exe = hangar_core::find_tool(name)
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

/// What Rojo's state in a Studio means for the place whose Rojo server is on `port`: the problem, and
/// the warning.
fn rojo_notes(rojo: &RojoLink, port: Option<u16>) -> (Option<String>, Option<String>) {
    let warning = match (rojo.state, rojo.port) {
        (RojoState::Error, _) => {
            let error = rojo.error.as_deref().unwrap_or("it did not say why");
            return (Some(format!("Rojo stopped in Studio: {error}")), None);
        }
        (RojoState::Connected | RojoState::Connecting | RojoState::Confirming, Some(other)) if Some(other) != port => {
            Some(format!("Rojo in Studio is connected to port {other} instead. Disconnect it there."))
        }
        (RojoState::Confirming, _) => Some(match &rojo.pending {
            Some(pending) => format!("Rojo waits for you to accept its first sync: {}.", pending.summary()),
            None => "Rojo waits for you to accept its first sync.".into(),
        }),
        (RojoState::NotConnected, _) => Some("Rojo is not connected in Studio.".into()),
        (RojoState::Connected | RojoState::Connecting, _) => None,
    };
    (None, warning)
}

/// "Lobby", or "Lobby lane" for a lane: the place's name without its workspace key ("1:").
fn label(target: &TargetId) -> String {
    let place = target.place.split_once(':').map_or(target.place.as_str(), |(_, name)| name);
    match target.lane {
        Some(_) => format!("{place} lane"),
        None => place.to_string(),
    }
}

/// Rojo as far as the place's server on `port` goes: one connected elsewhere is not connected here.
fn rojo_here(rojo: &RojoLink, port: Option<u16>) -> RojoSync {
    let elsewhere = rojo.port.is_some() && rojo.port != port && rojo.state != RojoState::Error;
    match elsewhere {
        true => RojoSync { state: Some(RojoState::NotConnected), ..RojoSync::default() },
        false => RojoSync { state: Some(rojo.state), pending: rojo.pending.clone(), ..RojoSync::default() },
    }
}

/// Where a target's backups are: "backups/1_Lobby-1a2b3c4d".
fn backups_folder(data_dir: &Path, id: &TargetId) -> PathBuf {
    let id = id.to_string();
    data_dir.join("backups").join(format!("{}-{}", file_stem(&id), short_hash(&id)))
}

/// Where the server journals a target's writeback (`Server::journal`): "journal/1_Lobby-1a2b3c4d",
/// one per target folder.
fn journal_folder(data_dir: &Path, id: &TargetId, folder: &Path) -> PathBuf {
    let key = folder.to_string_lossy().to_lowercase().replace('/', "\\");
    let name = format!("{}-{}", file_stem(&id.to_string()), short_hash(key.trim_end_matches('\\')));
    data_dir.join("journal").join(name)
}

/// Where the lane journal at `journal` keeps files two-way sync deleted, in a sentence for when the
/// lane closes; None when it keeps none. It outlives the lane (see `Engine::forget`) by KEPT_DAYS.
fn journal_kept(journal: &Path) -> Option<String> {
    if !hangar_sync::journal_holds_deletion(journal) {
        return None;
    }
    Some(format!(
        "Copies of the files two-way sync deleted or overwrote stay in its journal for {KEPT_DAYS} days: {}.",
        journal.display()
    ))
}

/// How many days the journal and Rojo backups of a place or lane Hangar no longer has stay after
/// their last change (see `sweep`).
const KEPT_DAYS: u64 = 30;

/// The journal and backups folders the places and lanes in `state` use, which `sweep` never touches.
fn held_folders(state: &State, data_dir: &Path) -> HashSet<PathBuf> {
    let targets = state.targets.iter().map(|(id, t)| (id, Some(&t.folder)));
    let restored = state.restored.iter().map(|(id, r)| (id, r.folder.as_ref()));
    let folders = targets.chain(restored).flat_map(|(id, folder)| {
        let journal = folder.map(|folder| journal_folder(data_dir, id, folder));
        journal.into_iter().chain([backups_folder(data_dir, id)])
    });
    folders.collect()
}

/// Delete `path`, a folder no place or lane used when `sweep` looked, unless one took it up since:
/// checked under the lock that adds targets, where the folder is also moved aside, so a lane added
/// the moment after starts a journal of its own instead of losing this one half deleted. Returns
/// true once the folder no longer counts against the budget for unused folders.
fn release(state: &Mutex<State>, data_dir: &Path, path: &Path) -> bool {
    let mut aside = path.as_os_str().to_owned();
    aside.push("~");
    {
        let state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if held_folders(&state, data_dir).contains(path) {
            // A lane reclaimed it. Charging it here could delete a newer backup instead.
            return true;
        }
        if std::fs::rename(path, &aside).is_err() {
            return false;
        }
    }
    std::fs::remove_dir_all(aside).is_ok()
}

/// Delete unused journals and backups untouched for KEPT_DAYS, then the oldest until
/// they fit within `budget`. Never touch a folder held at the start of the scan.
fn sweep(state: &Mutex<State>, data_dir: &Path, held: &HashSet<PathBuf>, now: SystemTime, budget: u64) {
    let parents = [data_dir.join("journal"), data_dir.join("backups")];
    let folders = parents.iter().flat_map(|parent| std::fs::read_dir(parent).into_iter().flatten().flatten());
    let mut gone: Vec<(SystemTime, PathBuf)> = folders
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| !held.contains(path))
        .map(|path| (touched(&path), path))
        .collect();
    gone.sort();
    let cutoff = now.checked_sub(Duration::from_secs(KEPT_DAYS * 24 * 60 * 60)).unwrap_or(SystemTime::UNIX_EPOCH);
    let (old, kept): (Vec<_>, Vec<_>) = gone.into_iter().partition(|(at, _)| *at < cutoff);
    for (_, path) in old {
        release(state, data_dir, &path);
    }
    let mut sized: Vec<_> = kept.into_iter().map(|(_, path)| (hangar_sync::backup_size(&path), path)).collect();
    if sized.iter().map(|(size, _)| size).sum::<u64>() <= budget {
        return;
    }
    // A lane could have reclaimed even the newest folder during the disk scan.
    // Exclude active folders before deciding whether the oldest one needs to go.
    let active = held_folders(&state.lock().unwrap_or_else(PoisonError::into_inner), data_dir);
    sized.retain(|(_, path)| !active.contains(path));
    let mut total: u64 = sized.iter().map(|(size, _)| size).sum();
    for (size, path) in sized {
        if total <= budget {
            break;
        }
        if release(state, data_dir, &path) {
            total -= size;
        }
    }
}

/// When a folder or anything directly in it last changed: a journal adds an entry folder per batch,
/// a backups folder a file per backup.
fn touched(folder: &Path) -> SystemTime {
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let inside = std::fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|entry| modified(&entry.path()));
    inside.chain(modified(folder)).max().unwrap_or(SystemTime::UNIX_EPOCH)
}

/// How long after Hangar starts the lane Studios it opened before restarting wait for their sessions
/// to come back (see `Engine::close_unclaimed_lanes`).
pub const LANE_GRACE: Duration = Duration::from_secs(120);

/// A Studio Hangar opened, kept in studios.json so a restart of Hangar can still close it.
#[derive(Serialize, Deserialize)]
struct SavedStudio {
    target: TargetId,
    pid: u32,
    hidden: bool,
    /// See `Opened`.
    #[serde(default)]
    unseen: bool,
    #[serde(default)]
    by_user: bool,
    /// A lane's folder, where what lives only in its Studio is saved before it closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<PathBuf>,
    /// Its target's sync mode, which decides whether its bridge can say what lives only there.
    /// Absent from an older file: Hangar, so a Studio that cannot answer stays open.
    #[serde(default)]
    mode: SyncMode,
}

/// A Studio Hangar opened before it restarted, or one it could not close, until its target is added
/// again (see `State::restored`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Restored {
    opened: Opened,
    /// A lane's folder (see `SavedStudio`).
    folder: Option<PathBuf>,
    mode: SyncMode,
}

/// Why no bridge answers for a lane Studio Hangar is closing (see `Engine::save_studio_only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Silent {
    /// A bridge reported from it, then stopped answering.
    Stopped,
    /// None has reported since Hangar opened it hidden, so nothing was done there.
    Unused,
    /// None has reported here: a shown Studio still loading, or one open before Hangar restarted,
    /// where work may have been done.
    Unheard,
}

/// How Hangar closes a Studio it opened (see `Engine::close`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// Save what lives only there, which no file holds (see `Engine::save_studio_only`), then end it
    /// by force, or keep it open saying why: a lane's Studio, and a place's own on a place file
    /// Hangar built, whatever syncs it (Hangar reads Rojo's and Argon's files as they do). A lane a
    /// custom sync command syncs, whose files Hangar cannot read, ends saying nothing was saved.
    Saved,
    /// Ask Studio to close as its own close button does, so it asks to save what is unsaved: a
    /// place's own Studio on its published place, whose edits only Studio saves, or on a place file
    /// a custom sync command syncs.
    Asked,
}

impl Ending {
    fn of(id: &TargetId, place: &StudioPlace, mode: &SyncMode) -> Ending {
        match (&id.lane, place, mode) {
            (None, StudioPlace::Published { .. }, _) | (None, _, SyncMode::Custom { .. }) => Ending::Asked,
            _ => Ending::Saved,
        }
    }
}

/// What closing a Studio does with an edit no file or model holds (see `Engine::save_studio_only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unwritten {
    /// Keep the Studio open, saying which: an agent can still write it to the files.
    Refuse,
    /// Save a copy of the whole place first, where nothing can show the Studio (see
    /// `studio_process::unseen`), so nobody could look after it there. Any other is kept open.
    Copy,
    /// Let it go, as an agent asks for on purpose.
    Lose,
}

/// What closing a Studio did with what lived only there (see `Engine::close`).
#[derive(Debug, Default)]
struct Saved {
    /// What it did, in sentences; None when nothing lived only there.
    said: Option<String>,
    /// What it saved as models and Terrain, which a Studio opened again on the files takes back.
    back: Option<Unsaved>,
    /// The part of `said` about the edits that are not in `back`.
    rest: Option<String>,
    /// The part of `said` about the references in `back` Hangar could not check.
    unsure: Option<String>,
}

impl Saved {
    fn said(said: String) -> Saved {
        Saved { said: Some(said), ..Saved::default() }
    }
}

/// Why Hangar left a Studio open (see `Engine::close`), and until when.
#[derive(Debug, PartialEq, Eq)]
struct NotClosed {
    error: String,
    until: Until,
}

/// What a Studio Hangar left open waits on (see `NotClosed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Until {
    /// Someone acting on what keeps it open: idle close shows a hidden one, and tries again once
    /// something changes (see `IdleClose::Kept`).
    Acted,
    /// The bridge update, which waits for every Studio to close: an older build that cannot tell
    /// (`Edited::Older`). Idle close leaves it hidden and does not try again.
    Updated,
    /// Closing it in Studio: Hangar did not open it. Idle close does not try again.
    ClosedInStudio,
}

impl From<String> for NotClosed {
    fn from(error: String) -> Self {
        NotClosed { error, until: Until::Acted }
    }
}

impl From<&str> for NotClosed {
    fn from(error: &str) -> Self {
        error.to_string().into()
    }
}

pub struct Engine {
    data_dir: PathBuf,
    /// Gives a lane the place file it builds on (see `on_lane_base`).
    lane_base: OnceLock<BaseHook>,
    /// Hangar Sync, the bridge port and the Studio tools.
    server: Arc<Server>,
    /// Shared with the sweep of unused journals (see `release`).
    state: Arc<Mutex<State>>,
    /// Held while studios.json or syncing.json is written, so an older snapshot never lands last.
    saving: Mutex<()>,
    emit: Box<dyn Fn(Event) + Send + Sync>,
    /// Runs once Hangar closed a lane's Studio by itself (see `on_saved`).
    saved: OnceLock<SavedHook>,
    /// A bridge update waits until no Studio holds work its files do not (see `update_bridge`).
    bridge_due: AtomicBool,
    /// Set while a thread tries a waiting bridge update, and `bridge_again` when bridges came or went
    /// since it began (see `try_bridge_update`).
    bridge_trying: AtomicBool,
    bridge_again: AtomicBool,
    /// When the bridge port began serving (see `studios_at_rest`).
    listening: OnceLock<Instant>,
}

/// What `Engine::update_bridge` did with an older bridge Hangar installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeUpdate {
    /// Installed this build; the message says so.
    Updated(String),
    /// A Studio runs that is not at rest or holds work its files do not, so it waits (see
    /// `Engine::update_bridge`).
    Waits,
    Failed(String),
}

/// What runs once Hangar closed a lane's Studio by itself, with its target and what closing it did
/// with what lived only there.
type SavedHook = Box<dyn Fn(&TargetId, &str) + Send + Sync>;

/// What gives a lane, by its target, the place file its Studio's file is built on: None builds
/// from its files alone, and an error keeps its Studio from opening.
type BaseHook = Box<dyn Fn(&TargetId) -> Result<Option<Vec<u8>>, String> + Send + Sync>;

/// The server's host: the app's engine, which it must not keep alive.
struct AppHost(Weak<Engine>);

impl Host for AppHost {
    fn name(&self) -> String {
        "Hangar".into()
    }

    fn label(&self, target: &TargetId) -> String {
        label(target)
    }

    fn emit(&self, event: Event) {
        if let Some(engine) = self.0.upgrade() {
            (engine.emit)(event);
        }
    }

    fn route(&self, bridge: u64, poll: &Poll, connection: Option<Connection>) -> Route {
        self.0.upgrade().map(|engine| engine.route(bridge, poll, connection)).unwrap_or_default()
    }

    fn rojo_offer(&self, bridge: u64) -> Option<RojoOffer> {
        self.0.upgrade()?.lock().rojo_offer(bridge)
    }

    fn rojo_removed(&self, bridge: u64, removed: Removed) {
        if let Some(engine) = self.0.upgrade() {
            engine.save_backup(bridge, removed);
        }
    }

    fn route_output(&self, batch: &OutputBatch, connection: Option<Connection>) -> Route {
        self.0.upgrade().map(|engine| engine.route_output(batch, connection)).unwrap_or_default()
    }

    fn activate(&self, token: &str) -> bool {
        self.0.upgrade().is_some_and(|engine| engine.activate(token))
    }

    /// Every Studio connects, so agents reach the user's Studio whether or not its place syncs.
    fn connects_studios(&self) -> bool {
        self.0.upgrade().is_some()
    }

    fn keep_cursor(&self, connection: Option<Connection>) -> bool {
        let Some(engine) = self.0.upgrade() else { return false };
        let Some(pid) = connection_studio(connection) else { return false };
        // A multiplayer playtest's server is its own process; the Studio that started it decides.
        let owners = engine.owners(Some(pid));
        let edit = engine.lock().edit_bridge_of(&owners).and_then(|b| Some((b.pid?, b.target.clone())));
        let (studio, target) = edit.unwrap_or_else(|| (studio_process::root(pid), None));
        let hidden = studio_process::hidden(studio) == Some(true) && !studio_process::unseen(studio);
        engine.lock().keeps_cursor(target.as_ref(), hidden)
    }

    fn bridge_keeps_cursor(&self, bridge: u64) -> bool {
        let Some(engine) = self.0.upgrade() else { return false };
        let state = engine.lock();
        let Some(b) = state.bridges.get(&bridge) else { return false };
        let hidden = b.hidden && !b.pid.is_some_and(studio_process::unseen);
        state.keeps_cursor(b.target.as_ref(), hidden)
    }

    fn rest(&self, bridge: u64) -> Option<Box<dyn Send>> {
        let pid = self.0.upgrade()?.lock().rests(bridge)?;
        // Its bridge's report may be a minute old: one whose window came up meanwhile is in use.
        studio_process::hidden(pid).filter(|hidden| *hidden)?;
        Some(Box::new(studio_process::rest(pid)?))
    }

    fn open_script(&self, file: &Path) -> bool {
        let Some(engine) = self.0.upgrade() else { return false };
        if !engine.lock().open_scripts {
            return false;
        }
        (engine.emit)(Event::OpenScript(file.to_path_buf()));
        true
    }

    /// The app lists every open Studio, and a bridge update that waits is tried again as bridges
    /// come and go (see `update_bridge`).
    fn bridges_changed(&self) {
        if let Some(engine) = self.0.upgrade() {
            (engine.emit)(Event::Studios);
            engine.try_bridge_update();
        }
    }
}

impl Engine {
    /// An engine keeping its files (place files, studios.json, journals) in `data_dir`. Nothing runs
    /// until asked; call `listen` to serve the bridges.
    pub fn new(data_dir: PathBuf, emit: impl Fn(Event) + Send + Sync + 'static) -> Arc<Engine> {
        #[cfg(windows)]
        crate::studio_sound::set_data_dir(&data_dir);
        let saved: Vec<SavedStudio> = read_json(&data_dir.join("studios.json"));
        let restored = saved
            .into_iter()
            .filter(|studio| procs::is_studio(studio.pid))
            .map(|studio| {
                let SavedStudio { pid, hidden, unseen, by_user, .. } = studio;
                let opened = Opened { pid: Some(pid), hidden, restored: true, unseen, by_user };
                (studio.target, Restored { opened, folder: studio.folder, mode: studio.mode })
            })
            .collect();
        let syncing = read_json(&data_dir.join("syncing.json"));
        let ports = read_json::<Vec<(TargetId, u16)>>(&data_dir.join("ports.json")).into_iter().collect();
        Arc::new_cyclic(|engine| Engine {
            server: Server::new(data_dir.clone(), AppHost(engine.clone())),
            data_dir,
            state: Arc::new(Mutex::new(State { restored, syncing, ports, ..State::default() })),
            lane_base: OnceLock::new(),
            saving: Mutex::new(()),
            emit: Box::new(emit),
            saved: OnceLock::new(),
            bridge_due: AtomicBool::new(false),
            bridge_trying: AtomicBool::new(false),
            bridge_again: AtomicBool::new(false),
            listening: OnceLock::new(),
        })
    }

    /// Install this build of the bridge over an older one Hangar installed (see `bridge_outdated`).
    /// Studio reloads a plugin whose file changes, swapping the bridge under every open Studio, so
    /// while Studios run it goes in only once each is at rest and holds nothing its files do not (see
    /// `studios_at_rest`): the reloaded bridge then starts afresh with nothing lost. Until then it
    /// waits, and is tried again as bridges come and go (`Host::bridges_changed`) or at the next
    /// start. Hosts call it as they start, before opening any Studio. None when there is nothing to
    /// update.
    pub fn update_bridge(&self) -> Option<BridgeUpdate> {
        let plugins = install::plugins_dir().filter(|plugins| install::bridge_outdated(plugins, &self.data_dir));
        let Some(plugins) = plugins else {
            self.bridge_due.store(false, Ordering::SeqCst);
            return None;
        };
        let studios = procs::studio_pids();
        if !studios.is_empty() && !self.studios_at_rest(&studios) {
            self.bridge_due.store(true, Ordering::SeqCst);
            return Some(BridgeUpdate::Waits);
        }
        self.bridge_due.store(false, Ordering::SeqCst);
        Some(match install::install_bridge(&plugins, &self.data_dir) {
            Ok(said) => BridgeUpdate::Updated(said),
            Err(error) => BridgeUpdate::Failed(error),
        })
    }

    /// Whether an update of the bridge waits (see `update_bridge`).
    pub fn bridge_update_waits(&self) -> bool {
        self.bridge_due.load(Ordering::SeqCst)
    }

    /// Whether each Studio process in `studios` runs a bridge at rest, a live Edit-mode one with no
    /// playtest and no command running (see `Server::bridges_at_rest`), whose Studio holds nothing
    /// its files do not (see `Server::holds_studio_only`). A Studio that cannot tell keeps a bridge
    /// update waiting until it closes: one the user opened on a place no file holds, or one whose
    /// bridge predates bridge 21 or is an older build of it. So does a Studio with no bridge, until
    /// every bridge had BRIDGE_TTL to connect since the port began serving; after that only one
    /// Hangar opened does, since another holds nothing of Hangar's (Studio's start page, its plugin
    /// off, a place still loading, which loads the new bridge).
    fn studios_at_rest(&self, studios: &[u32]) -> bool {
        let Some(bridges) = self.server.bridges_at_rest() else { return false };
        let settled = self.listening.get().is_some_and(|since| since.elapsed() >= BRIDGE_TTL);
        let opened: HashSet<u32> = {
            let state = self.lock();
            let lanes = state.targets.values().filter_map(|t| t.opened?.pid);
            lanes.chain(state.restored.values().filter_map(|r| r.opened.pid)).collect()
        };
        let reached = |pid: &u32| bridges.iter().any(|(_, studio)| studio == pid);
        if !studios.iter().all(|pid| reached(pid) || (settled && !opened.contains(pid))) {
            return false;
        }
        let rules = |bridge: u64| {
            let state = self.lock();
            let target = state.bridges.get(&bridge).and_then(|b| state.targets.get(b.target.as_ref()?));
            target.map_or(Dialect::Rojo, |t| dialect(&t.mode))
        };
        let quiet = bridges.iter().all(|(id, _)| self.server.holds_studio_only(*id, rules(*id)) == Ok(false));
        // A playtest or a command that began while they were asked keeps it waiting too.
        quiet && self.server.bridges_at_rest().as_ref() == Some(&bridges)
    }

    /// Try a waiting bridge update (see `update_bridge`) on a thread of its own, since it asks each
    /// Studio, telling the host once it went in or failed. One try runs at a time, and bridges that
    /// come or go during it bring one more.
    fn try_bridge_update(self: &Arc<Self>) {
        if !self.bridge_due.load(Ordering::SeqCst) {
            return;
        }
        self.bridge_again.store(true, Ordering::SeqCst);
        if self.bridge_trying.swap(true, Ordering::SeqCst) {
            return;
        }
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            while engine.bridge_again.swap(false, Ordering::SeqCst) {
                match engine.update_bridge() {
                    Some(BridgeUpdate::Updated(said)) => (engine.emit)(Event::BridgeUpdated(Ok(said))),
                    Some(BridgeUpdate::Failed(error)) => (engine.emit)(Event::BridgeUpdated(Err(error))),
                    Some(BridgeUpdate::Waits) | None => {}
                }
            }
            engine.bridge_trying.store(false, Ordering::SeqCst);
            // Bridges that changed between the last try and the line above.
            if engine.bridge_again.load(Ordering::SeqCst) {
                engine.try_bridge_update();
            }
        });
    }

    /// Sets what runs once Hangar closed a lane's Studio by itself (idle, unclaimed after a restart,
    /// on quit) and said what that did with what lived only there (see `close_studio`), such as
    /// noting it in the lane's activity. Set once; later calls are ignored.
    pub fn on_saved(&self, hook: impl Fn(&TargetId, &str) + Send + Sync + 'static) {
        let _ = self.saved.set(Box::new(hook));
    }

    /// The lane Studios Hangar opened before it restarted that no session has claimed yet (see
    /// `add_lane`), by target.
    pub fn restored_lanes(&self) -> Vec<TargetId> {
        self.lock().restored.keys().filter(|id| id.lane.is_some()).cloned().collect()
    }

    /// Serve the bridges on BRIDGE_PORT, or HANGAR_BRIDGE_PORT. Answers the port; fails when another
    /// program holds it, naming that program. May be called again after a failure.
    pub fn listen(self: &Arc<Self>) -> std::io::Result<u16> {
        let port = bridge_port();
        self.server.listen(port).map_err(|error| {
            let holder = procs::listeners().ok().and_then(|listening| listening.get(&port).copied());
            match holder.and_then(|pid| procs::process_name(pid).map(|name| (pid, name))) {
                Some((pid, name)) => {
                    std::io::Error::new(error.kind(), format!("port {port} is held by {name} (process {pid})"))
                }
                None => error,
            }
        })?;
        // A bridge that stops reporting without its Studio closing (a closed place tab, a reloaded
        // plugin) leaves once it times out, which shows in the window and fails what it was asked.
        self.server.keep_pruning();
        // Once every running Studio's bridge had time to connect, a waiting bridge update is tried
        // again, once (see `studios_at_rest`).
        if self.listening.set(Instant::now()).is_ok() {
            let engine = Arc::downgrade(self);
            std::thread::spawn(move || {
                std::thread::sleep(BRIDGE_TTL);
                if let Some(engine) = engine.upgrade() {
                    engine.try_bridge_update();
                }
            });
        }
        Ok(port)
    }

    /// Stop serving the bridges and stop every sync. For a restart (`quit` false) Studios stay as
    /// they are, in studios.json, for their sessions to come back to (see `close_unclaimed_lanes`).
    /// On quit none is left unseen: hidden Studios are unmuted first, so Windows does not start the
    /// user's next Studio muted; the place Studios Hangar hid are shown, or close where nothing can
    /// show them; and the lane Studios it opened close, each once what lives only there is saved (see
    /// `close_restored_lanes`).
    pub fn shutdown(&self, quit: bool) {
        // Before the bridges stop: saving what lives only in a lane's Studio asks its bridge.
        let closed = match quit {
            true => {
                // No Studio opens from here on, so one being opened again is closed, or not launched.
                self.lock().quitting = true;
                let ids: Vec<TargetId> = self.lock().targets.keys().cloned().collect();
                ids.iter().for_each(|id| self.between_studios(id));
                self.close_unseen_places();
                {
                    let mut state = self.lock();
                    let state = &mut *state;
                    for (id, target) in state.targets.iter_mut().filter(|(id, _)| id.lane.is_some()) {
                        if let Some(opened) = target.opened.take() {
                            let (folder, mode) = (Some(target.folder.clone()), target.mode.clone());
                            state.restored.insert(id.clone(), Restored { opened, folder, mode });
                        }
                    }
                }
                self.close_restored_lanes()
            }
            false => Vec::new(),
        };
        let servers: Vec<ToolServer> = {
            let mut state = self.lock();
            state.closing = true;
            state.targets.values_mut().filter_map(|t| t.server.take()).collect()
        };
        self.server.shutdown();
        servers.into_iter().for_each(ToolServer::end);
        // Whether or not another Hangar comes to them.
        let pids: Vec<u32> = self.lock().bridges.values().filter_map(|b| b.pid).collect();
        pids.into_iter().for_each(studio_process::wake);
        if !quit {
            return;
        }
        #[cfg(windows)]
        crate::studio_sound::release();
        // A lane Studio left open, as what lives only there could not be saved, is shown too.
        let hidden: Vec<u32> = {
            let state = self.lock();
            let ours = state.targets.values().filter_map(|t| t.opened);
            let opened = ours.chain(state.restored.values().map(|r| r.opened));
            let bridges = state.bridges.values().filter(|b| b.hidden).filter_map(|b| b.pid);
            opened.filter(|o| o.hidden).filter_map(|o| o.pid).chain(bridges).collect()
        };
        for pid in hidden.into_iter().filter(|pid| !closed.contains(pid) && procs::is_studio(*pid)) {
            studio_process::set_hidden(pid, false);
        }
        self.save_studios();
    }

    /// Close the places' own Studios that nothing can show (see `studio_process::unseen`), each once
    /// what lives only there is saved: they would run on after Hangar quit with no way to reach them.
    fn close_unseen_places(&self) {
        let places: Vec<(TargetId, u32)> = {
            let state = self.lock();
            let places = state.targets.iter().filter(|(id, _)| id.lane.is_none());
            places.filter_map(|(id, t)| Some((id.clone(), t.opened?.pid?))).collect()
        };
        for (id, _) in places.into_iter().filter(|(_, pid)| studio_process::unseen(*pid)) {
            match self.close(&id, Unwritten::Copy) {
                Ok(Saved { said: None, .. }) => {}
                Ok(Saved { said: Some(said), .. }) => {
                    self.notice(format!("{}: closed its Studio. {said}", label(&id)));
                    self.tell_saved(&id, &said);
                }
                Err(kept) => self.notice(kept.error),
            }
        }
    }

    /// Close the lane Studios in `restored`, each once what lives only there is saved (see
    /// `save_studio_only`), telling the user and the `on_saved` hook what that did. One whose save
    /// failed stays open, shown (see `show_kept`), and in `restored`, so the next start or quit tries
    /// again. Answers the Studio processes it closed.
    fn close_restored_lanes(&self) -> Vec<u32> {
        let lanes: Vec<(TargetId, Restored)> = {
            let state = self.lock();
            let lanes = state.restored.iter().filter(|(id, _)| id.lane.is_some());
            lanes.map(|(id, restored)| (id.clone(), restored.clone())).collect()
        };
        // At once: Windows gives little time as it shuts down, and one frozen Studio would use it up.
        let closed = std::thread::scope(|scope| {
            let closing: Vec<_> =
                lanes.iter().map(|(id, restored)| scope.spawn(move || self.close_restored(id, restored))).collect();
            closing.into_iter().filter_map(|closing| closing.join().ok().flatten()).collect()
        });
        self.save_studios();
        closed
    }

    /// Close one of `close_restored_lanes`. Answers its process once closed.
    fn close_restored(&self, id: &TargetId, restored: &Restored) -> Option<u32> {
        let pid = restored.opened.pid.filter(|pid| procs::is_studio(*pid));
        let said = match pid {
            Some(pid) => {
                let (bridge, silent) = self.bridge_of(id, pid, Some(restored.opened));
                let folder = restored.folder.as_deref().unwrap_or(&self.data_dir);
                let edits = if restored.opened.unseen || studio_process::unseen(pid) {
                    Unwritten::Copy
                } else {
                    Unwritten::Refuse
                };
                match self.save_studio_only(&restored.mode, bridge, silent, folder, edits) {
                    Ok(saved) => saved.said,
                    Err(kept) => {
                        self.show_kept(id);
                        self.notice(kept_open(id, pid, &kept.error));
                        return None;
                    }
                }
            }
            None => None,
        };
        if let Some(pid) = pid {
            let started = kill_studio(pid).ok().flatten();
            if let (Some(lane), Some(folder)) = (&id.lane, &restored.folder)
                && !matches!(restored.mode, SyncMode::Custom { .. })
            {
                self.drop_recovery(pid, started, &lane_file(&id.place, lane, folder));
            }
        }
        self.lock().restored.remove(id);
        if let Some(said) = said {
            self.notice(format!("{}: closed its Studio. {said}", label(id)));
            self.tell_saved(id, &said);
        }
        pid
    }

    /// Close the lane Studios Hangar opened before it restarted whose sessions did not come back to
    /// them (see `add_lane`), each once what lives only there is saved (see `close_restored_lanes`),
    /// then delete the place files and the tool ports of targets that are gone. Called once,
    /// `LANE_GRACE` after Hangar starts and has added every place.
    pub fn close_unclaimed_lanes(&self) {
        self.close_restored_lanes();
        let (used, ports) = {
            let mut state = self.lock();
            let used: HashSet<String> = state
                .targets
                .values()
                .filter_map(|t| match &t.place {
                    StudioPlace::Local { file } => Some(file.clone()),
                    StudioPlace::Published { .. } => None,
                })
                .collect();
            let targets: HashSet<TargetId> = state.targets.keys().cloned().collect();
            let before = state.ports.len();
            state.ports.retain(|id, _| targets.contains(id));
            (used, state.ports.len() != before)
        };
        if ports {
            self.save_ports();
        }
        // A Studio still open on a file holds it, so removing that one fails and it stays.
        let places = std::fs::read_dir(self.data_dir.join("places")).into_iter().flatten().flatten();
        for entry in places {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".rbxl") && !used.contains(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        self.sweep_kept();
    }

    /// Delete, off this thread, the journals and Rojo backups of places and lanes Hangar no longer
    /// has, by age and total size (see `sweep`). Runs `LANE_GRACE` after start, once every place is
    /// added and the sessions still around took up their lanes again, and as a lane goes.
    fn sweep_kept(&self) {
        let mut state = self.lock();
        state.sweep_requested = true;
        if state.sweep.as_ref().is_some_and(|worker| !worker.is_finished()) {
            return;
        }
        let (shared, data_dir) = (self.state.clone(), self.data_dir.clone());
        state.sweep = Some(std::thread::spawn(move || {
            loop {
                // Check for more work and retire under the same lock as the next request.
                // Two concurrent scans could block a rename on Windows or spend the same budget twice.
                let held = {
                    let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if !std::mem::take(&mut state.sweep_requested) {
                        state.sweep = None;
                        return;
                    }
                    held_folders(&state, &data_dir)
                };
                sweep(&shared, &data_dir, &held, SystemTime::now(), hangar_sync::JOURNAL_BYTES);
            }
        }));
    }

    /// Open hidden Studios on a desktop of Hangar's own (see `Opening::Unseen`), from the next one
    /// that opens; any open one stays as it is. Off by default, and Windows only.
    pub fn set_hidden_desktop(&self, on: bool) {
        self.lock().hidden_desktop = on;
    }

    /// Let every hidden Studio rest once nothing uses it, not only a lane's: a published place's may
    /// be in Team Create, whose connection could suffer. Holds from each Studio's next poll. Off by
    /// default, and Windows only.
    pub fn set_rest_all(&self, on: bool) {
        self.lock().rest_all = on;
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
        (self.emit)(Event::Changed(id.clone()));
    }

    fn notice(&self, message: String) {
        (self.emit)(Event::Notice(message));
    }

    // ------------------------------------------------------------- targets

    /// Add a place syncing from the Rojo project in `folder` in `mode`: the file `project` names when
    /// the folder has it, else the one discovery finds. `published` is its (place ID, universe ID) to
    /// open in Studio; without it Studio opens a place file built from `folder`.
    pub fn add_place(
        &self,
        place: &str,
        folder: &Path,
        project: Option<&str>,
        published: Option<(u64, u64)>,
        mode: SyncMode,
    ) -> Result<TargetId, String> {
        if place.trim().is_empty() {
            return Err("Name the place".into());
        }
        // A folder without a project still adds, so starting its sync can say why in its log.
        let project_file = chosen_project(folder, project).unwrap_or_else(|_| "default.project.json".into());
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
            let opened = state.restored.remove(&id).map(|restored| restored.opened);
            let mut target = Target::new(folder.to_path_buf(), project_file.clone(), studio_place, mode, opened);
            target.backups = backups::list(&backups_folder(&self.data_dir, &id));
            state.targets.insert(id.clone(), target);
        }
        self.server.add_target(&id, folder, Some(project_file));
        Ok(id)
    }

    /// Add a target for a Studio open on a place no other target has (a baseplate, a place file, a
    /// published place of no game), so the Studio tools reach it: a bridge reporting `place` routes
    /// here. It syncs nothing, and its agent works in `folder`. One already added is kept;
    /// `remove_place` forgets it and leaves the Studio open.
    pub fn add_studio(&self, key: &str, place: StudioPlace, folder: &Path) -> Result<TargetId, String> {
        let id = TargetId::place(key);
        {
            let mut state = self.lock();
            if state.targets.contains_key(&id) {
                return Ok(id);
            }
            let target = Target::new(folder.to_path_buf(), String::new(), place, SyncMode::None, None);
            state.targets.insert(id.clone(), target);
        }
        self.server.add_target(&id, folder, None);
        Ok(id)
    }

    /// Serve the Studios of another published place ID at the place too (None stops): its test
    /// place, while its own Studio opens the live one.
    pub fn set_also(&self, id: &TargetId, also: Option<u64>) -> Result<(), String> {
        self.lock().target(id)?.also = also;
        Ok(())
    }

    /// Stop the place's sync, close the Studio Hangar opened for it, and forget it. Its folder stays.
    /// The user hears what closing that Studio did with what lived only there (see `close_studio`).
    pub fn remove_place(&self, place: &str) -> Result<(), String> {
        let id = TargetId::place(place);
        if let Some(said) = self.forget(&id)? {
            self.notice(format!("{}: {said}", label(&id)));
        }
        Ok(())
    }

    /// Forget the place as `remove_place` does, but leave a Studio Hangar opened for it open: the
    /// place takes it back when it is added again, as after a restart. An edit of a place's folder
    /// or IDs makes its target again this way, so it never closes Studio on unsaved work.
    pub fn release_place(&self, place: &str) {
        let id = TargetId::place(place);
        {
            let mut state = self.lock();
            if let Some(target) = state.targets.get_mut(&id) {
                let mode = target.mode.clone();
                if let Some(opened) = target.opened.take() {
                    state.restored.insert(id.clone(), Restored { opened, folder: None, mode });
                }
            }
        }
        // Nothing to close, so forgetting cannot fail.
        let _ = self.forget(&id);
    }

    /// Add a lane of `place`: a target syncing from `folder`, the place's project folder inside an
    /// agent session's working copy, in its place's `mode`, with a place file of its own so it gets
    /// a Studio of its own, from its place's `project` file as `add_place` picks it. A lane already
    /// added is kept. `serve` or `open_studio` start it.
    pub fn add_lane(
        &self,
        place: &str,
        lane: &str,
        folder: &Path,
        project: Option<&str>,
        mode: SyncMode,
    ) -> Result<TargetId, String> {
        let id = TargetId::lane(place, lane);
        if self.lock().targets.contains_key(&id) {
            return Ok(id);
        }
        let project_file = chosen_project(folder, project)?;
        let studio_place = StudioPlace::Local { file: lane_file(place, lane, folder) };
        {
            let mut state = self.lock();
            let opened = state.restored.remove(&id).map(|restored| restored.opened);
            let target = Target::new(folder.into(), project_file.clone(), studio_place, mode, opened);
            state.targets.entry(id.clone()).or_insert(target);
        }
        self.server.add_target(&id, folder, Some(project_file));
        Ok(id)
    }

    /// Sets what gives a lane the place its Studio's file is built on, such as its place's published
    /// one, asked each time a lane's file is built. Set once; later calls are ignored.
    pub fn on_lane_base(&self, hook: impl Fn(&TargetId) -> Result<Option<Vec<u8>>, String> + Send + Sync + 'static) {
        let _ = self.lane_base.set(Box::new(hook));
    }

    /// Stop the lane's sync, close the Studio Hangar opened for it, and forget it. Its folder stays.
    /// Answers what closing its Studio did with what lived only there (see `close_studio`), and where
    /// its journal keeps a file two-way sync deleted (see `forget`).
    pub fn remove_lane(&self, place: &str, lane: &str) -> Result<Option<String>, String> {
        self.forget(&TargetId::lane(place, lane))
    }

    /// Stop the target's sync and drop it with its place file, always. A Studio Hangar opened for it
    /// closes (see `close_studio`). Fails only when Hangar's Studio could not be closed: it is then
    /// kept in studios.json, so the next start or quit can still close it, and shown (see
    /// `show_kept`). A target the engine does not have is already forgotten. A lane's journal stays,
    /// which the answer names when it keeps a deleted file (see `journal_kept`).
    fn forget(&self, id: &TargetId) -> Result<Option<String>, String> {
        self.between_studios(id);
        let opened = self.lock().targets.get(id).is_some_and(|t| t.opened.is_some());
        let closed = if opened { self.close_studio(id, Unwritten::Copy) } else { Ok(None) };
        self.stop(id);
        let Some(target) = self.lock().targets.remove(id) else { return closed };
        if let Some(opened) = target.opened.filter(|_| closed.is_err()) {
            let folder = id.lane.is_some().then(|| target.folder.clone());
            self.lock().restored.insert(id.clone(), Restored { opened, folder, mode: target.mode.clone() });
            self.show_kept(id);
            self.save_studios();
        }
        // A picked Studio also reports a file name, but we never built or owned that file.
        if !target.project_file.is_empty()
            && let StudioPlace::Local { file } = &target.place
        {
            let path = self.data_dir.join("places").join(file);
            let _ = std::fs::remove_file(format!("{}.lock", path.display()));
            let _ = std::fs::remove_file(path);
        }
        self.server.remove_target(id);
        // A lane ends with its session, but its journal and Rojo's backups stay, each within its own
        // limits, for KEPT_DAYS: they may hold the only copy of a file or instance. The same lane
        // takes them up again.
        let kept = id.lane.as_ref().and_then(|_| journal_kept(&journal_folder(&self.data_dir, id, &target.folder)));
        if id.lane.is_some() {
            self.sweep_kept();
        }
        closed.map(|said| match (said, kept) {
            (Some(said), Some(kept)) => Some(format!("{said} {kept}")),
            (said, kept) => said.or(kept),
        })
    }

    /// Where the lane `id`'s journal keeps files two-way sync deleted, in a sentence (see
    /// `journal_kept`), for its close reply.
    pub fn kept_journal(&self, id: &TargetId) -> Option<String> {
        let folder = self.lock().targets.get(id)?.folder.clone();
        journal_kept(&journal_folder(&self.data_dir, id, &folder))
    }

    /// Switch the target to another sync mode, restarting its sync if it ran.
    pub fn set_mode(self: &Arc<Self>, id: &TargetId, mode: SyncMode) -> Result<(), String> {
        let running = {
            let mut state = self.lock();
            let target = state.target(id)?;
            if target.mode == mode {
                return Ok(());
            }
            target.server.is_some()
        } || self.server.syncing(id);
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
        self.server.set_writeback(id, on)
    }

    /// Protect a place, or stop: protected, file changes never reach its Studio (it opens the live
    /// place); Studio's edits still come back, and divergences can only keep Studio. Lanes open
    /// place files of their own, so they are never protected.
    pub fn set_protected(&self, id: &TargetId, on: bool) -> Result<(), String> {
        self.server.set_protected(id, on)
    }

    /// Send file changes to the server of a playtest running in the target's Studio too, or stop.
    /// For a place, its lanes follow. Off by default.
    pub fn set_playtest_sync(&self, id: &TargetId, on: bool) -> Result<(), String> {
        self.server.set_playtest_sync(id, on)
    }

    /// Every place and lane, places first.
    pub fn targets(&self) -> Vec<TargetId> {
        self.lock().targets.keys().cloned().collect()
    }

    pub fn status(&self, id: &TargetId) -> Option<Status> {
        let synced = self.server.status(id)?;
        let state = self.lock();
        let target = state.targets.get(id)?;
        let edit = synced.edit_bridge.map(|bridge| state.bridges.get(&bridge).is_some_and(|b| b.hidden));
        let studio = match (edit, target.opened) {
            (Some(true), _) => StudioState::Hidden,
            (Some(false), _) => StudioState::Shown,
            (None, Some(_)) => StudioState::Starting,
            (None, None) => StudioState::Closed,
        };
        let mut sync = synced.sync;
        sync.port = target.server.as_ref().and(target.port);
        // The server names the journal only while it syncs; what two-way sync kept stays reachable.
        if sync.journal.is_none() && target.mode == SyncMode::Hangar {
            sync.journal = Some(journal_folder(&self.data_dir, id, &synced.folder)).filter(|j| j.is_dir());
        }
        if target.mode == SyncMode::Rojo {
            let rojo = synced.rojo.as_ref().filter(|_| target.server.is_some());
            let rojo = rojo.map(|rojo| rojo_here(rojo, sync.port)).unwrap_or_default();
            sync.rojo = Some(RojoSync { backups: target.backups.clone(), ..rojo });
        }
        sync.state = match (&target.mode, &target.server) {
            (SyncMode::None, _) => SyncState::Off,
            (SyncMode::Hangar, _) => sync.state,
            (_, Some(server)) if server.phase == Phase::Starting => SyncState::Starting,
            (SyncMode::Rojo, Some(_)) => {
                if let Some(rojo) = &synced.rojo {
                    (sync.problem, sync.warning) = rojo_notes(rojo, sync.port);
                }
                match synced.rojo {
                    Some(RojoLink { state: RojoState::Connected, port, .. }) if port == sync.port => {
                        SyncState::Connected
                    }
                    Some(RojoLink { state: RojoState::Error, .. }) => SyncState::Error,
                    _ => SyncState::Serving,
                }
            }
            (_, Some(_)) => SyncState::Serving,
            (_, None) => SyncState::Off,
        };
        // The server warns for Hangar's mode itself.
        let own = match target.mode {
            SyncMode::Rojo => Some(SyncTool::Rojo),
            SyncMode::Argon => Some(SyncTool::Argon),
            _ => None,
        };
        // The agents' file tools there go by the tree Hangar reads itself (see `keep_sourcemap`).
        if let Some(error) = target.unmapped.as_ref().filter(|_| target.server.is_some()) {
            let sourcemap = if target.mode == SyncMode::Rojo { ", and sourcemap.json is not kept" } else { "" };
            let unmapped = format!(
                "Hangar can't read {}: {error}. Studio still syncs, but agents' Studio tools name no file for its \
                 instances, so script edits Studio's source instead of the Luau file, which the next sync \
                 overwrites{sourcemap}. Fix the project, then restart the sync.",
                target.project_file
            );
            sync.warning = Some(match sync.warning.take() {
                Some(warning) => format!("{warning} {unmapped}"),
                None => unmapped,
            });
        }
        if let Some(tool) =
            synced.other_sync.filter(|tool| own.is_some_and(|own| own != *tool) && target.server.is_some())
        {
            // Beside what Rojo waits for, which the window answers from here.
            let two = hangar_server::two_syncs(tool, target.mode.label());
            sync.warning = Some(match sync.warning.take() {
                Some(warning) => format!("{warning} {two}"),
                None => two,
            });
        }
        Some(Status {
            folder: synced.folder,
            place: target.place.clone(),
            mode: target.mode.clone(),
            sync,
            studio,
            playtest: synced.playtest,
            idle_close: target.idle_close,
            bridge: synced.bridge,
            writeback: synced.writeback,
            protected: synced.protected,
            playtest_sync: synced.playtest_sync,
        })
    }

    /// The synced scripts an Output line of the target names, each with its file (see `output`).
    /// Scripts the target does not sync from a Luau file are left out.
    pub fn script_refs(&self, id: &TargetId, text: &str) -> Vec<ScriptRef> {
        let mentions = crate::output::mentions(text);
        mentions
            .into_iter()
            .filter_map(|m| {
                let file = crate::output::candidates(&m.full_name)
                    .iter()
                    .find_map(|name| self.server.script_file(id, name))?;
                Some(ScriptRef { span: m.span, file, line: m.line })
            })
            .collect()
    }

    /// The target's recent sync log, oldest first.
    pub fn logs(&self, id: &TargetId) -> Vec<LogLine> {
        self.server.logs(id)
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
            (target.mode.clone(), running)
        };
        let served = match (&mode, running) {
            (SyncMode::None, _) => return Ok(None),
            (SyncMode::Hangar, _) => self.server.start(id).map(|()| None),
            (_, Some((port, server))) => self.wait_listening(id, server, port).map(Some),
            (_, None) => {
                let (port, server, listens) = self.spawn_server(id)?;
                match listens {
                    true => self.wait_listening(id, server, port).map(Some),
                    false => Ok(Some(port)),
                }
            }
        };
        if served.is_ok() {
            self.note_syncing(id, true);
        }
        served
    }

    /// The places whose sync ran when Hangar last quit, to start again (see `State::syncing`).
    pub fn syncing(&self) -> Vec<TargetId> {
        self.lock().syncing.iter().cloned().collect()
    }

    /// Note that a place's sync runs or stopped, in syncing.json. Lanes end with their sessions, so
    /// they are never noted.
    fn note_syncing(&self, id: &TargetId, on: bool) {
        if id.lane.is_some() {
            return;
        }
        let _one = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let saved: Vec<TargetId> = {
            let mut state = self.lock();
            let changed = if on { state.syncing.insert(id.clone()) } else { state.syncing.remove(id) };
            if !changed {
                return;
            }
            state.syncing.iter().cloned().collect()
        };
        if let Err(error) = write_json(&self.data_dir.join("syncing.json"), &saved) {
            self.server.log(id, &format!("[syncing.json not saved: {error}]"));
        }
    }

    /// Resolve divergences (by `Divergence::key`, see `Status::sync`) in favor of the files,
    /// pushed to Studio, or of Studio, written to the files. Blocks until Studio has done its part.
    pub fn resolve(&self, id: &TargetId, keys: &[String], keep: Keep) -> Result<String, String> {
        self.server.resolve(id, keys, keep)
    }

    /// Wait (10 s at most) until every Studio of the target has applied its latest file change.
    /// A tool Hangar hears nothing from (Rojo, Argon, a custom command) answers at once, unverified.
    pub fn barrier(&self, id: &TargetId) -> Result<Barrier, String> {
        match self.unverified(id)? {
            Some(why) => Ok(Barrier::Unverified(why)),
            None => self.server.sync_barrier(id, SYNC_TIMEOUT).map(Barrier::Synced),
        }
    }

    /// What the Studio a call uses keeps as its own, once a Studio (see `Server::kept_once`).
    pub fn kept_once(&self, id: &TargetId) -> Option<String> {
        self.server.kept_once(id)
    }

    /// Why Hangar cannot tell whether the target's Studio has its latest files: a tool it hears
    /// nothing from syncs it. None with Hangar sync or none.
    pub fn unverified(&self, id: &TargetId) -> Result<Option<String>, String> {
        let tool = match &self.lock().target(id)?.mode {
            SyncMode::Rojo => "Rojo",
            SyncMode::Argon => "Argon",
            SyncMode::Custom { .. } => "Its custom sync command",
            SyncMode::Hangar | SyncMode::None => return Ok(None),
        };
        Ok(Some(format!(
            "{tool} syncs this place and Hangar cannot tell when it applies a change, so whether Studio has your \
             latest file edits is unverified."
        )))
    }

    /// Spawn the tool's server in a kill-on-close job and read its output on a thread of its own.
    /// Answers its port, the server's id, and whether it listens on that port.
    fn spawn_server(self: &Arc<Self>, id: &TargetId) -> Result<(u16, u64, bool), String> {
        // A missing folder or project says so, as in Hangar's mode, not as the spawn's OS error.
        let project = self.server.find_project(id)?;
        let listening = procs::listeners().unwrap_or_default();
        let (port, server, reader, shown, listens, mapped, ports) = {
            let mut state = self.lock();
            // Other targets' ports, and the ports other places last used, so places keep theirs.
            let others = state.targets.iter().filter(|(other, _)| *other != id).filter_map(|(_, t)| t.port);
            let saved = state.ports.iter().filter(|(other, _)| *other != id).map(|(_, port)| *port);
            let taken: HashSet<u16> = others.chain(saved).collect();
            let last = state.ports.get(id).copied();
            state.server_seq += 1;
            let server_id = state.server_seq;
            let target = state.target(id)?;
            if let (Some(server), Some(port)) = (&target.server, target.port) {
                return Ok((port, server.id, true)); // started by another caller meanwhile
            }
            let port = match target.port.or(last) {
                Some(port) if !listening.contains_key(&port) && !taken.contains(&port) => port,
                _ => pick_port(FIRST_PORT, |port| taken.contains(&port) || listening.contains_key(&port))
                    .ok_or("No free port for the sync server")?,
            };
            let (mut command, shown, listens) = serve_command(&target.mode, &target.folder, &project, port)?;
            target.project_file = project;
            let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
            command
                .current_dir(&target.folder)
                .stdin(Stdio::null())
                .stdout(writer.try_clone().map_err(|e| e.to_string())?)
                .stderr(writer);
            let (child, job) = Job::spawn(&mut command).map_err(|e| format!("Could not run {shown}: {e}"))?;
            drop(command); // closes our copies of the pipe's write end, so reading ends with the tool
            let phase = if listens { Phase::Starting } else { Phase::Listening };
            target.server = Some(ToolServer { child, job, phase, id: server_id });
            target.port = Some(port);
            // Rojo and Argon: the project's tree, read by Hangar with that tool's rules.
            let tool = matches!(target.mode, SyncMode::Rojo | SyncMode::Argon);
            let mapped = tool.then(|| (target.folder.join(&target.project_file), dialect(&target.mode)));
            // A place keeps its port across restarts; a lane ends with its session.
            let ports = id.lane.is_none() && last != Some(port);
            if ports {
                state.ports.insert(id.clone(), port);
            }
            (port, server_id, reader, shown, listens, mapped, ports)
        };
        if ports {
            self.save_ports();
        }
        self.server.log(id, &format!("$ {shown}"));
        self.changed(id);
        if let Some((project, tool)) = mapped {
            self.keep_sourcemap(id, server, project, tool);
        }
        let engine = Arc::clone(self);
        let id = id.clone();
        std::thread::spawn(move || engine.read_server(&id, server, reader));
        Ok((port, server, listens))
    }

    /// Keep the tree of a Rojo or Argon place current while `server` runs, read by Hangar itself
    /// without running the tool, so the Studio tools name the file each instance comes from; for
    /// Rojo, sourcemap.json beside it too. Argon writes its own when asked to. Loading the project
    /// can take a while, so on a thread of its own.
    fn keep_sourcemap(self: &Arc<Self>, id: &TargetId, server: u64, project: PathBuf, tool: Dialect) {
        let (engine, id) = (Arc::clone(self), id.clone());
        let (log_to, target) = (Arc::downgrade(&self.server), id.clone());
        let log = move |line: String| {
            if let Some(log_to) = log_to.upgrade() {
                log_to.log(&target, &line);
            }
        };
        std::thread::spawn(move || {
            let kept = Sourcemap::keep(&project, tool, log);
            if let Err(error) = &kept {
                let what = if tool == Dialect::Rojo { "sourcemap.json is not kept and the" } else { "The" };
                engine.server.log(&id, &format!("{what} Studio tools name no files: {error}"));
            }
            {
                let mut state = engine.lock();
                let target = state.targets.get_mut(&id);
                let Some(target) = target.filter(|t| t.server.as_ref().is_some_and(|s| s.id == server)) else { return };
                (target.sourcemap, target.unmapped) = match kept {
                    Ok(sourcemap) => (Some(sourcemap), None),
                    Err(error) => (None, Some(error)),
                };
            }
            engine.changed(&id);
        });
    }

    /// Log a server's output until it ends; an end nobody asked for is a crash, after which a Rojo or
    /// Argon server that had come up starts again.
    fn read_server(self: &Arc<Self>, id: &TargetId, server: u64, output: std::io::PipeReader) {
        let mut reader = BufReader::new(output);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            let text = String::from_utf8_lossy(&line);
            if !text.trim().is_empty() {
                self.server.log(id, &text);
            }
            line.clear();
        }
        let ended = {
            let mut state = self.lock();
            let target = state.targets.get_mut(id);
            let ours = target.as_ref().is_some_and(|t| t.server.as_ref().is_some_and(|s| s.id == server));
            target.filter(|_| ours).and_then(|target| {
                (target.sourcemap, target.unmapped) = (None, None);
                let server = target.server.take()?;
                let tool = matches!(target.mode, SyncMode::Rojo | SyncMode::Argon);
                let again = tool && server.phase == Phase::Listening && restarts(&mut target.crashes, Instant::now());
                Some((server, again))
            })
        };
        let Some((mut ended, again)) = ended else { return }; // stopped on purpose
        let code = ended.child.wait().ok().and_then(|status| status.code());
        let shown = code.map_or("unknown".to_string(), |code| code.to_string());
        self.server.log(id, &format!("[exited with code {shown}]"));
        self.changed(id);
        if again {
            match self.serve(id) {
                Ok(_) => return self.server.log(id, "[started again]"),
                Err(error) => self.server.log(id, &format!("[not started again: {error}]")),
            }
        }
        self.notice(format!("{}: its sync server stopped unexpectedly (code {shown}). See its log.", label(id)));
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
                // Not noted as stopped: a slow cold start, as at login, still syncs on the next launch.
                self.halt(id);
                return Err(format!("The sync server did not start serving {id} within 30 seconds. See its log."));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Stop the target's sync: Hangar's watcher, or the tool's server and everything it started.
    /// Hangar quitting stops them through `shutdown` instead, which leaves syncing.json as it was.
    pub fn stop(&self, id: &TargetId) {
        self.note_syncing(id, false);
        self.halt(id);
    }

    /// `stop`, leaving syncing.json as it is.
    fn halt(&self, id: &TargetId) {
        let server = self.lock().targets.get_mut(id).and_then(|target| {
            (target.sourcemap, target.unmapped) = (None, None);
            target.server.take()
        });
        if let Some(server) = server {
            server.end();
            self.server.log(id, "[stopped]");
        }
        self.server.stop(id);
        self.changed(id);
    }

    // ------------------------------------------------------------- Rojo

    /// Do what the window or an agent asks of a Rojo-synced target. Blocks until it is done.
    pub fn rojo(self: &Arc<Self>, id: &TargetId, action: &RojoAction) -> Result<RojoDone, String> {
        if self.lock().target(id)?.mode != SyncMode::Rojo {
            return Err("This place does not sync with Rojo".into());
        }
        self.touch(id);
        let message = match action {
            RojoAction::Connect => {
                self.serve(id)?;
                // The answer that brings the command brings the server's offer first.
                self.server.ask_rojo(id, "connect")?;
                let rojo = self.status(id).and_then(|s| s.sync.rojo).unwrap_or_default();
                match rojo.state {
                    Some(RojoState::Confirming) => "Rojo waits for its first sync to be accepted".to_string(),
                    _ => "Rojo is connected".to_string(),
                }
            }
            RojoAction::Disconnect => {
                self.server.ask_rojo(id, "disconnect")?;
                "Rojo is disconnected".to_string()
            }
            RojoAction::Accept => {
                self.server.ask_rojo(id, "accept")?;
                "Rojo's first sync is accepted".to_string()
            }
            RojoAction::Abort => {
                self.server.ask_rojo(id, "abort")?;
                "Rojo's first sync is aborted".to_string()
            }
            RojoAction::Restore { backup } => {
                let (backup, model) = backups::read(&backups_folder(&self.data_dir, id), backup.as_deref())?;
                let (restored, missing) = self.server.restore(id, &model)?;
                let left = match missing {
                    0 => String::new(),
                    n => format!("; {n} left out, since what they were in is gone"),
                };
                let message = format!("Restored {restored} of {}{left}", backup.count);
                self.server.log(id, &message);
                message
            }
            RojoAction::Pull { preview } => {
                if std::mem::replace(&mut self.lock().target(id)?.pulling, true) {
                    return Err("A pull of this place is already running".into());
                }
                let pulled = self.pull(id, *preview);
                if let Ok(target) = self.lock().target(id) {
                    target.pulling = false;
                }
                return pulled;
            }
        };
        Ok(RojoDone { message, pulled: None })
    }

    /// Write what the target's Studio has for its synced instances into its files, or with `preview`
    /// only list the files.
    fn pull(self: &Arc<Self>, id: &TargetId, preview: bool) -> Result<RojoDone, String> {
        let folder = self.lock().target(id)?.folder.clone();
        let project = folder.join(self.server.find_project(id)?);
        let roots = pull::roots(&project)?;
        let rojo = pull::rojo(&folder)?;
        let capture = self.server.capture(id, &roots)?;
        let prepared = pull::prepare(rojo, project, &capture.model, &capture.entries)?;
        let mut pulled = prepared.syncback(true)?;
        let changes = !pulled.written.is_empty() || !pulled.removed.is_empty();
        if changes && !preview {
            // Rojo is kept away while the files are written: its server can crash when folders are
            // removed under it, and a connected Rojo would add the new files as instances beside the
            // ones they came from. Connecting again then matches them by name.
            let status = self.server.status(id);
            let link = status.and_then(|s| s.rojo);
            if link.as_ref().is_some_and(|rojo| rojo.port.is_some() && rojo.state != RojoState::Error) {
                self.server.ask_rojo(id, "disconnect")?;
            }
            let serving = self.lock().target(id)?.server.is_some();
            if serving {
                self.stop(id);
            }
            let written = prepared.syncback(false);
            if serving {
                self.serve(id).map_err(|e| format!("The Rojo server did not start again after the pull: {e}"))?;
                if link.is_some() {
                    let settled =
                        |rojo: &RojoLink| !matches!(rojo.state, RojoState::NotConnected | RojoState::Connecting);
                    self.server.wait_until(CONNECT_TIMEOUT, || {
                        self.server.status(id).is_none_or(|s| s.protected || s.rojo.as_ref().is_some_and(settled))
                    });
                }
            }
            pulled = written?;
        }
        pulled.preview = preview;
        pulled.missing = capture.missing;
        let message = pulled_files(&pulled);
        if changes && !preview {
            self.server.log(id, &format!("Pulled from Studio: {message}"));
        }
        Ok(RojoDone { message, pulled: Some(pulled) })
    }

    /// Keep what Rojo is removing from a bridge's Studio, for its target. A copy that failed is listed
    /// too, and said.
    fn save_backup(&self, bridge: u64, removed: Removed) {
        use base64::Engine as _;
        let id = {
            let state = self.lock();
            let id = state.bridges.get(&bridge).and_then(|b| b.target.clone());
            id.filter(|id| state.targets.get(id).is_some_and(|t| t.mode == SyncMode::Rojo))
        };
        let Some(id) = id else { return };
        let model = match (removed.data, removed.error) {
            (Some(data), _) => base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| "Studio sent a damaged copy".to_string()),
            (None, Some(error)) => Err(error),
            (None, None) => Err("nothing there can be copied".into()),
        };
        let folder = backups_folder(&self.data_dir, &id);
        match backups::save(&folder, removed.paths, removed.skipped.len(), model) {
            Ok(backup) => {
                self.server.log(&id, &format!("Rojo removed what was only in Studio: {}", backup.summary()));
                if let Some(error) = &backup.error {
                    let what = "Rojo removed instances that were only in Studio, without a backup";
                    self.notice(format!("{}: {what}: {error}", label(&id)));
                }
                if let Ok(target) = self.lock().target(&id) {
                    target.backups.insert(0, backup);
                    target.backups.truncate(backups::KEEP);
                }
                self.changed(&id);
            }
            Err(error) => self.notice(format!("{}: {error}", label(&id))),
        }
    }

    // ------------------------------------------------------------- Studio

    /// Open the target's place in Studio, starting its sync first. A Studio already open (such as one
    /// that outlived a restart of Hangar) is only shown or hidden, as `look` says, unless it is still
    /// loading: then it is only shown when asked, and otherwise stays as it is. One nothing can show
    /// (see `studio_process::unseen`) opens again to show (see `reopen`), which the answer's second
    /// part says. Returns once its bridge reports, so the Studio tools reach it (see `wait_studio`);
    /// never waits on sync, which the Studio tools wait for themselves.
    pub fn open_studio(self: &Arc<Self>, id: &TargetId, look: Look) -> Result<(Status, Option<String>), String> {
        self.serve(id)?;
        // One open at a time per target: a second waits for the first, then finds its Studio open.
        let opening = Arc::clone(&self.lock().target(id)?.opening);
        let _one = opening.lock().unwrap_or_else(PoisonError::into_inner);
        let done = |said| Ok((self.status(id).ok_or_else(|| missing(id))?, said));
        if self.studio_open(id) || self.stalled(id).is_some() {
            let by_user = self.lock().target(id)?.opened.is_some_and(|o| o.by_user);
            let wanted = match look {
                Look::User { .. } => Some(false),
                Look::Agent { asked, .. } => asked.filter(|_| !by_user),
            };
            if wanted == Some(false) && self.unseen(id) {
                return done(Some(self.reopen(id, look)?));
            }
            let connected = self.server.edit_bridge(id).is_ok();
            match (look, wanted) {
                (Look::User { .. }, _) => match self.set_hidden_by_user(id, false) {
                    Err(error) if connected => return Err(error),
                    _ => {}
                },
                (Look::Agent { .. }, Some(hidden)) if connected || !hidden => {
                    let choosing = Arc::clone(&self.lock().target(id)?.choosing);
                    let _choosing = choosing.lock().unwrap_or_else(PoisonError::into_inner);
                    // The user may have chosen since.
                    let by_user = self.lock().target(id)?.opened.is_some_and(|o| o.by_user);
                    match self.set_hidden_unless(id, hidden, by_user) {
                        Err(error) if connected => return Err(error),
                        _ => {}
                    }
                }
                _ => {}
            }
            self.wait_studio(id)?;
            return done(None);
        }
        // The token tells the bridge which Hangar opened it, on which port.
        let (hidden, by_user) = (matches!(look, Look::Agent { hidden: true, .. }), matches!(look, Look::User { .. }));
        self.launch(id, Some(&self.issue_token()), self.opening(id, hidden), by_user)?;
        self.wait_studio(id)?;
        done(None)
    }

    /// `set_hidden`, unless the user chose.
    fn set_hidden_unless(&self, id: &TargetId, hidden: bool, by_user: bool) -> Result<(), String> {
        if by_user { Ok(()) } else { self.set_hidden(id, hidden) }
    }

    /// Wait while the target has no Studio because it opens again (see `reopen`), so whoever closes or
    /// drops it finds the new one. Short: it lasts from the old Studio's end to the new one's launch.
    fn between_studios(&self, id: &TargetId) {
        let between = || self.lock().targets.get(id).is_some_and(|t| t.reopening && t.opened.is_none());
        self.server.wait_until(START_TIMEOUT, || !between());
    }

    /// Show the Studio of `id` that nothing can show (see `studio_process::unseen`): close it once what
    /// lives only there is saved, open it again shown, and put that and its camera back. What agents
    /// ask of it meanwhile waits. That ends a playtest there, so while one runs it takes the user's
    /// word (see `Look::User`). Callers hold the target's `opening` lock. Answers what it did.
    fn reopen(self: &Arc<Self>, id: &TargetId, look: Look) -> Result<String, String> {
        struct Reopening<'a>(&'a Engine, &'a TargetId);
        impl Drop for Reopening<'_> {
            fn drop(&mut self) {
                if let Some(target) = self.0.lock().targets.get_mut(self.1) {
                    target.reopening = false;
                }
            }
        }
        // From here on no agent starts a playtest; one already starting counts.
        let starting = {
            let mut state = self.lock();
            let target = state.target(id)?;
            target.reopening = true;
            target.starting > 0
        };
        let _reopening = Reopening(self, id);
        let playing = starting || self.server.status(id).is_some_and(|s| s.playtest.is_some());
        if look != (Look::User { confirmed: true }) && playing {
            let way = match look {
                Look::User { .. } => "Show it in Hangar's Studios list to agree",
                Look::Agent { .. } => "Stop it first (playtest action=stop), then open it again with hidden false",
            };
            return Err(format!(
                "A playtest runs in {}'s Studio, and showing it opens it again, which would end that. {way}.",
                label(id)
            ));
        }
        let camera = putback::camera(&self.server, id);
        let saved = self.close(id, Unwritten::Copy).map_err(|kept| kept.error)?;
        // What is only in a copy of the whole place stays there.
        let rest = saved.rest.as_ref().map(|rest| format!("{rest} That is not put back."));
        // From here on that Studio is gone, so an error says where its work went.
        let gone = |error: String| match &saved.said {
            Some(said) => format!("{error} {said}"),
            None => error,
        };
        let back = saved.back.as_ref().filter(|found| !putback::nothing(found));
        // Terrain goes back by replacing the new Studio's, so it shows once that is done: no one edits
        // there what that would erase.
        let held = back.is_some_and(|found| !found.terrain.is_empty() || found.cleared);
        // A Terrain cleared of every cell leaves nothing to copy.
        let copied = back.is_some_and(|found| {
            !found.terrain.is_empty() || found.models.iter().any(|model| !unsaved::studios_own(model))
        });
        let how = if held { Opening::Hidden } else { Opening::Shown };
        self.launch(id, Some(&self.issue_token()), how, matches!(look, Look::User { .. })).map_err(gone)?;
        // Another Studio with this place open may report for the target too: what goes back goes into
        // the new one only. Its process is read each time, as Studio's launcher hands over to another
        // (see `follow_launcher`).
        let launched = || self.lock().targets.get(id).and_then(|t| t.opened);
        let own = || {
            let pid = launched()?.pid?;
            self.bridge_of(id, pid, None).0
        };
        let arrived = || own().is_some() || launched().is_none();
        let (waited, early) = std::thread::scope(|scope| {
            // One that does not connect may wait for the user, such as to sign in.
            let early = scope.spawn(|| {
                let late = held && !self.server.wait_until(HELD, arrived);
                if late {
                    let _ = self.set_hidden(id, false);
                }
                late
            });
            let waited = aimed(None, || self.wait_studio(id));
            (waited, early.join().unwrap_or(true))
        });
        if waited.is_ok() {
            self.server.wait_until(REPORT_TIMEOUT, arrived);
        }
        let connected = waited
            .and_then(|()| own().ok_or_else(|| "The Studio that opened again did not connect to Hangar.".to_string()));
        let bridge = match connected {
            Ok(bridge) => bridge,
            Err(error) => {
                if held {
                    let _ = self.set_hidden(id, false);
                }
                return Err(gone(error));
            }
        };
        // Its own statement, so the state is not locked below. Held until it shows, so the user's
        // choice comes before or after what goes back, never amid it.
        let choosing = self.lock().targets.get(id).map(|t| Arc::clone(&t.choosing)).unwrap_or_default();
        let _choosing = choosing.lock().unwrap_or_else(PoisonError::into_inner);
        let hidden = launched().is_some_and(|o| o.hidden);
        // One shown since, by itself too, may be worked in right now, so its Terrain stays.
        let visible = launched().and_then(|o| o.pid).and_then(studio_process::hidden) == Some(false);
        let terrain = hidden && !early && !visible;
        let put = aimed(Some(bridge), || putback::put(&self.server, (id, bridge), back, terrain, camera));
        // It loaded behind other windows, unless Windows let it come to the front by itself. Left
        // hidden when the user hid it again while it loaded.
        let _ = self.set_hidden_unless(id, false, hidden && (!held || early));
        let what = match (back, put) {
            // Only where its camera was, which is back.
            (None, _) if saved.back.is_some() => rest,
            (None, _) => saved.said.map(|said| format!("{said} That is not put back.")),
            (Some(_), Ok(())) => {
                let copy = match copied {
                    true => "Hangar put back what no file holds; a copy is in .hangar/unsaved in the lane's folder.",
                    false => "Hangar put back what no file holds.",
                };
                Some([Some(copy.to_string()), rest, saved.unsure].into_iter().flatten().collect::<Vec<_>>().join(" "))
            }
            (Some(_), Err(why)) => {
                let said = saved.said.unwrap_or_default();
                Some(format!(
                    "Not all of what lived only there could be put back ({}). {said}",
                    why.trim_end_matches('.')
                ))
            }
        };
        let ended = playing.then(|| "That ended a playtest there.".to_string());
        Ok([Some(REOPENED.to_string()), ended, what].into_iter().flatten().collect::<Vec<_>>().join(" "))
    }

    /// Wait for the bridge in the target's Studio to report, so the Studio tools reach it: 3 minutes
    /// at most for a Studio Hangar opened, which ends the wait early if it closes or Studio refused
    /// to open it (past its limit of open Studios, see `close_refused`), and 15 s for one already
    /// open. A Studio Hangar opened that does not report in time is left open as it is, never shown
    /// unasked: something there, such as a sign-in or a dialog, may need the user. One whose bridge
    /// stopped reporting (see `stalled`) fails at once, saying so.
    pub fn wait_studio(&self, id: &TargetId) -> Result<(), String> {
        if let Some(pid) = self.stalled(id) {
            return Err(self.stalled_error(id, pid));
        }
        let reported = || self.server.edit_bridge(id).is_ok();
        let opened = || self.lock().targets.get(id).and_then(|t| t.opened);
        let launched = opened().is_some();
        let timeout = if launched { REPORT_TIMEOUT } else { BRIDGE_TTL };
        // Its log is read every REFUSAL_CHECK early in the wait, never later.
        let pid = opened().and_then(|o| o.pid);
        let started = Instant::now();
        let (checked, refused) = (Cell::new(started), Cell::new(None));
        let refusal = || {
            let now = Instant::now();
            let due = now.duration_since(checked.get()) >= REFUSAL_CHECK && started.elapsed() <= REFUSAL_WINDOW;
            if let Some(pid) = pid.filter(|_| due) {
                checked.set(now);
                refused.set(studio_process::refused(pid));
            }
            refused.get().is_some()
        };
        let done = || reported() || (launched && opened().is_none()) || refusal();
        if self.server.wait_until(timeout, done) && reported() {
            return Ok(());
        }
        let name = label(id);
        if let (Some(pid), Some(count)) = (pid, refused.get()) {
            return Err(self.close_refused(id, pid, count));
        }
        if !launched {
            return Err(format!("No Studio with Hangar's bridge reports for {name}."));
        }
        let Some(opened) = opened() else {
            return Err(format!("{name}'s Studio closed before it finished loading."));
        };
        let look = match opened.hidden {
            true => "It stays open, hidden: lane open with hidden false shows it for them",
            false => "It stays open for them",
        };
        Err(format!(
            "Studio opened for {name} but has not finished loading after 3 minutes: something there, such as a \
             sign-in or a dialog, may need the user. {look} to look at, then open it again."
        ))
    }

    /// End the Studio `pid` Hangar opened for `id` that Studio refused to open, as it does past its
    /// limit of open Studios (see `studio_process::refused`), before its message is ever shown. Answers
    /// why, with what to close; `count` is the Studios it counted, itself included.
    fn close_refused(&self, id: &TargetId, pid: u32, count: u32) -> String {
        if self.opened_by_us(id, pid) && studio_process::hidden(pid).is_none() && kill_studio(pid).is_ok() {
            self.forget_studio(pid, Exit::Hangar);
        }
        format!(
            "Studio would not open {}: {} other Studios already run on this computer, the most Studio allows \
             here, so Hangar closed the one it started. Every Studio counts: each lane's, the user's own, and a \
             multiplayer playtest's server and each of its clients; agents working side by side share the limit. \
             Close a lane no one needs (lane close), or end a multiplayer playtest, then open again.",
            label(id),
            count.saturating_sub(1)
        )
    }

    /// Open the target's place in a shown Studio as it is, without starting its sync or waiting:
    /// its published place, or a place file built from its folder with no token. Hangar's bridge
    /// connects there on its own for the Studio tools (`wait_studio` waits for it): to this Hangar's
    /// port for a place file, to the port its widget remembers for a published place. A Studio
    /// already open is shown instead.
    pub fn launch_studio(self: &Arc<Self>, id: &TargetId) -> Result<(), String> {
        let opening = Arc::clone(&self.lock().target(id)?.opening);
        let _one = opening.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pid) = self.stalled(id) {
            // Shown, so the user sees what holds it up.
            studio_process::set_hidden(pid, false);
            return Err(self.stalled_error(id, pid));
        }
        if self.studio_open(id) {
            return self.set_hidden(id, false);
        }
        self.launch(id, None, Opening::Shown, true)
    }

    /// How a new Studio of the target opens. Hangar cannot tell what lives only in one a custom command
    /// syncs, so that one stays where it can be shown as it is.
    fn opening(&self, id: &TargetId, hidden: bool) -> Opening {
        let state = self.lock();
        let custom = state.targets.get(id).is_some_and(|t| matches!(t.mode, SyncMode::Custom { .. }));
        match (hidden, state.hidden_desktop && !custom) {
            (false, _) => Opening::Shown,
            (true, false) => Opening::Hidden,
            (true, true) => Opening::Unseen,
        }
    }

    /// Launch Studio on the target's place and record it as opened. A local place's file is built
    /// first, with `token` for its bridge to activate with when given. Callers hold the target's
    /// `opening` lock. `by_user` notes who chose whether it shows (see `Opened`).
    fn launch(
        self: &Arc<Self>,
        id: &TargetId,
        token: Option<&str>,
        opening: Opening,
        by_user: bool,
    ) -> Result<(), String> {
        let place = {
            let mut state = self.lock();
            if state.quitting {
                return Err("Hangar is closing".into());
            }
            state.target(id)?.place.clone()
        };
        let link = match &place {
            StudioPlace::Published { place_id, universe_id } => launch_uri(*place_id, *universe_id),
            StudioPlace::Local { file } => {
                let path = self.data_dir.join("places").join(file);
                self.build_place(id, &path, token).map_err(|e| format!("Could not build {id}'s place: {e}"))?;
                // A lock left by a Studio closed by force keeps Studio from opening the file. A
                // running Studio holds its lock open, so only a stale one goes.
                let _ = std::fs::remove_file(format!("{}.lock", path.display()));
                path.to_string_lossy().into_owned()
            }
        };
        let pid = studio_process::open(&link, opening).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "Roblox Studio is not installed. Install it from create.roblox.com, then try again.".to_string()
            }
            _ => format!("Could not open Roblox Studio: {e}"),
        })?;
        let hidden = opening != Opening::Shown;
        let opened = Opened { pid, hidden, unseen: opening == Opening::Unseen, by_user, ..Opened::default() };
        let recorded = self.lock().target(id).map(|target| target.opened = Some(opened));
        if let Err(error) = recorded {
            // Its lane or place went meanwhile: nothing would ever close it.
            if let Some(pid) = pid {
                let _ = kill_studio(pid);
            }
            return Err(error);
        }
        self.save_studios();
        if let Some(pid) = pid {
            self.watch_exit(pid);
        }
        self.changed(id);
        Ok(())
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
    fn activate(&self, token: &str) -> bool {
        self.lock().tokens.remove(token).is_some_and(|issued| issued.elapsed() < REPORT_TIMEOUT)
    }

    /// Build the target's place file at `path` in process, with this Hangar's bridge port, so its
    /// bridge connects here rather than to the port its widget remembers, and the one-time token it
    /// activates with, when given. A lane's is built over the place `on_lane_base` gives it, if any.
    fn build_place(&self, id: &TargetId, path: &Path, token: Option<&str>) -> Result<(), String> {
        let port = bridge_port().to_string();
        let base = match self.lane_base.get().filter(|_| id.lane.is_some()) {
            Some(hook) => hook(id)?,
            None => None,
        };
        let mut attributes = vec![("HangarPort", port.as_str())];
        if let Some(token) = token {
            attributes.push(("HangarToken", token));
        }
        // Tells the bridge its baseline holds the published place's own instances, which it watches
        // for edits closing cannot save (see `edited`).
        if base.is_some() {
            attributes.push(("HangarBase", "published"));
        }
        let rules = dialect(&self.lock().target(id)?.mode);
        let bytes = self.server.build_for_studio(id, &attributes, base.as_deref(), rules)?;
        let places = path.parent().ok_or("Invalid place folder")?;
        std::fs::create_dir_all(places).map_err(|e| format!("Could not make {}: {e}", places.display()))?;
        hangar_core::write_atomic(path, &bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        self.server.log(id, &format!("Built {file}"));
        Ok(())
    }

    /// Whether the target has a Studio: one whose bridge reports, or one Hangar opened that is loading.
    fn studio_open(&self, id: &TargetId) -> bool {
        self.server.edit_bridge(id).is_ok() || self.lock().targets.get(id).is_some_and(|t| t.opened.is_some())
    }

    /// The target's Studio process when its bridge reported and then went quiet while the process
    /// runs on: the Hangar plugin was turned off or is out of date, or Studio is stuck. Opening
    /// another Studio beside it would only make two.
    fn stalled(&self, id: &TargetId) -> Option<u32> {
        if self.server.edit_bridge(id).is_ok() {
            return None;
        }
        let pid = self.lock().targets.get(id)?.reported?;
        procs::is_studio(pid).then_some(pid)
    }

    /// What to do about a stalled Studio (see `stalled`).
    fn stalled_error(&self, id: &TargetId, pid: u32) -> String {
        let way_out = match (&id.lane, studio_process::unseen(pid)) {
            (Some(_), true) => {
                "No window shows it, so lane close with discard true, then lane open, for a new Studio (what lives \
                 only in it is lost)"
            }
            (Some(_), false) => {
                "Ask the user to look at it, or lane close with discard true, then lane open, for a new Studio (what \
                 lives only in it is lost)"
            }
            (None, _) => "Ask the user to look at it, or close that Studio and open the place again",
        };
        format!(
            "{}'s Studio (process {pid}) is still open, but Hangar's bridge in it stopped answering: the Hangar \
             plugin may be off or out of date, or Studio is stuck on a dialog, a breakpoint or a script that never \
             ends. {way_out}.",
            label(id)
        )
    }

    /// `result`, saying so when it failed for want of a bridge in a Studio that is still open (see
    /// `stalled`), rather than that no Studio is open.
    fn explain<T>(&self, id: &TargetId, result: Result<T, String>) -> Result<T, String> {
        result.map_err(|error| match self.stalled(id) {
            Some(pid) if error.starts_with("No Studio with Hangar's bridge") => self.stalled_error(id, pid),
            _ => error,
        })
    }

    /// The target's Studio: its edit bridge, if one reports, and its process.
    fn studio(&self, id: &TargetId) -> Result<(Option<u64>, Option<u32>), String> {
        let bridge = self.server.edit_bridge(id).ok();
        let state = self.lock();
        let opened = state.targets.get(id).ok_or_else(|| missing(id))?.opened;
        match bridge {
            Some(bridge) => {
                let pid = state.bridges.get(&bridge).and_then(|b| b.pid);
                Ok((Some(bridge), pid.or(opened.and_then(|o| o.pid))))
            }
            None if opened.is_some() => Ok((None, opened.and_then(|o| o.pid))),
            None => Err(format!("No Studio is open for {id}")),
        }
    }

    /// The memory the target's Studio uses, with its playtest Studios; None without one, or where it
    /// cannot be read. Read when asked, never polled.
    pub fn memory(&self, id: &TargetId) -> Option<u64> {
        studio_process::memory(self.studio(id).ok()?.1?)
    }

    /// Whether Hangar opened the target's open Studio, so it may hide and close it. A Studio the
    /// user opened is theirs: hidden, it would be lost once Hangar quits.
    pub fn opened_by_hangar(&self, id: &TargetId) -> bool {
        self.studio(id).ok().and_then(|(_, pid)| pid).is_some_and(|pid| self.opened_by_us(id, pid))
    }

    /// Whether nothing can show the target's open Studio (see `studio_process::unseen`), so showing it
    /// takes `open_studio`, which opens it again.
    pub fn unseen(&self, id: &TargetId) -> bool {
        let opened = self.lock().targets.get(id).and_then(|t| t.opened);
        // Told from its launch too: it has no window yet while it starts.
        opened.is_some_and(|o| o.unseen)
            || self.studio(id).ok().and_then(|(_, pid)| pid).is_some_and(studio_process::unseen)
    }

    /// Hide or show the target's Studio, with the playtest windows it started. Showing an `unseen` one
    /// fails.
    pub fn set_hidden(&self, id: &TargetId, hidden: bool) -> Result<(), String> {
        let (_, pid) = self.studio(id)?;
        let pid = pid.ok_or("The Studio process was not found")?;
        if !hidden && self.unseen(id) {
            return Err(format!(
                "{}'s Studio runs on a hidden desktop, so it shows only once it is opened again.",
                label(id)
            ));
        }
        studio_process::set_hidden(pid, hidden);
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
        self.server.recheck_keep_cursor();
        self.save_studios();
        self.changed(id);
        Ok(())
    }

    /// `set_hidden` as the user asked, which agents then leave as it is.
    pub fn set_hidden_by_user(&self, id: &TargetId, hidden: bool) -> Result<(), String> {
        let choosing = Arc::clone(&self.lock().target(id)?.choosing);
        let _choosing = choosing.lock().unwrap_or_else(PoisonError::into_inner);
        self.set_hidden(id, hidden)?;
        if let Some(opened) = self.lock().targets.get_mut(id).and_then(|t| t.opened.as_mut()) {
            opened.by_user = true;
        }
        self.save_studios();
        Ok(())
    }

    /// Whether the user asked to close the target's Studio, which nothing can show, and Hangar could
    /// not: it ends only once they agree to lose what it holds (see `close_for_user`).
    pub fn kept(&self, id: &TargetId) -> bool {
        self.lock().targets.get(id).is_some_and(|t| t.kept.is_some() && t.kept == t.opened.and_then(|o| o.pid))
    }

    /// The user's keep cursor setting, for every Studio.
    pub fn set_keep_cursor(&self, setting: KeepCursor) {
        self.lock().keep_cursor = setting;
        self.server.recheck_keep_cursor();
    }

    /// Whether a synced script opened in Studio opens in the user's editor instead (an
    /// `Event::OpenScript` for the app to open).
    pub fn set_open_scripts(&self, on: bool) {
        self.lock().open_scripts = on;
    }

    /// Whether the target's agent wants playtests in its Studio to keep the user's cursor, hidden or
    /// shown; None leaves it to the setting. The user's setting still decides (see `KeepCursor`).
    pub fn set_agent_keep_cursor(&self, id: &TargetId, keep: Option<bool>) -> Result<(), String> {
        self.lock().target(id)?.keep_cursor = keep;
        self.server.recheck_keep_cursor();
        Ok(())
    }

    /// Whether Hangar opened `pid` for this target: the process it launched, or that one's child.
    fn opened_by_us(&self, id: &TargetId, pid: u32) -> bool {
        let opened = self.lock().targets.get(id).and_then(|t| t.opened.and_then(|o| o.pid));
        opened.is_some_and(|launched| {
            procs::is_studio(pid) && (launched == pid || procs::parent_process(pid) == Some(launched))
        })
    }

    /// Close the target's Studio. Only a Studio Hangar opened is closed, as `Ending` says: one that
    /// first saves what lives only there (see `save_studio_only`) is then ended by force, or stays
    /// open when that fails, unless `edits` is `Lose`: it then closes, saying what is lost. Any other
    /// is asked to close as its own close button does, so Studio asks to save what is unsaved. Answers what that did, in a sentence.
    pub fn close_studio(&self, id: &TargetId, edits: Unwritten) -> Result<Option<String>, String> {
        self.between_studios(id);
        self.close(id, edits).map(|saved| saved.said).map_err(|kept| kept.error)
    }

    /// `close_studio` as the user asked. A Studio nothing can show that Hangar could not close (it is
    /// stuck, or holds more than Hangar can save) has no window to close it in, so it is `kept`, and
    /// ends anyway once the user, who saw why, `confirmed`. At once when it still has not answered.
    pub fn close_for_user(&self, id: &TargetId, confirmed: bool) -> Result<Option<String>, String> {
        let pid = self.studio(id)?.1.filter(|_| self.unseen(id));
        let agreed = confirmed && self.kept(id);
        let result = self.close_studio(id, if agreed { Unwritten::Lose } else { Unwritten::Copy });
        if let Some(target) = self.lock().targets.get_mut(id) {
            target.kept = pid.filter(|_| result.is_err());
        }
        result
    }

    /// `close_studio`, with what to put back where the Studio opens again, or why it stayed open.
    fn close(&self, id: &TargetId, edits: Unwritten) -> Result<Saved, NotClosed> {
        let (bridge, pid) = self.studio(id)?;
        let Some(pid) = pid else {
            // Opened without a known process, and its bridge never reported: nothing to close.
            if let Some(target) = self.lock().targets.get_mut(id) {
                target.opened = None;
            }
            self.changed(id);
            return Ok(Saved::default());
        };
        let unseen = self.unseen(id);
        if !self.opened_by_us(id, pid) {
            let error = format!("{id}'s Studio was not opened by Hangar, so it stays open. Close it in Studio.");
            return Err(NotClosed { error, until: Until::ClosedInStudio });
        }
        // It did not answer the last close either (see `close_for_user`), so nothing more is asked of it.
        let kept = self.lock().targets.get(id).is_some_and(|t| t.kept == Some(pid));
        let silenced = kept && edits == Unwritten::Lose && bridge.is_some_and(|bridge| self.server.busy(bridge));
        // A playtest stops first, so its server and client Studios end with it. One that cannot stop
        // (its server is stuck) has them closed with the Studio below.
        if !silenced && self.server.status(id).is_some_and(|s| s.playtest.is_some()) {
            let _ = self.server.stop_playtest(id);
        }
        let found = self.lock().targets.get(id).map(|t| (t.folder.clone(), t.mode.clone(), t.opened, t.place.clone()));
        let (folder, mode, opened, place) = found.ok_or_else(|| missing(id))?;
        let (bridge, silent) = match bridge {
            _ if silenced => (None, Silent::Stopped),
            Some(bridge) => (Some(bridge), Silent::Stopped),
            None => self.bridge_of(id, pid, opened),
        };
        let edits = match edits {
            Unwritten::Copy if !unseen => Unwritten::Refuse,
            // Nobody could look after one left open there, and nothing tells what it holds.
            Unwritten::Refuse if unseen && matches!(mode, SyncMode::Custom { .. }) => Unwritten::Copy,
            edits => edits,
        };
        let saved = match Ending::of(id, &place, &mode) {
            Ending::Saved => match self.save_studio_only(&mode, bridge, silent, &folder, edits) {
                Ok(saved) => saved,
                Err(kept) if edits == Unwritten::Lose => Saved::said(format!(
                    "{}. Closed anyway, as asked, so what lived only in its Studio is lost: instances there that no \
                     file holds, and Terrain edits.",
                    kept.error.trim_end_matches('.')
                )),
                Err(kept) => return Err(NotClosed { error: kept_open(id, pid, &kept.error), ..kept }),
            },
            // Hidden, and no bridge ever reported from it: nothing was done there.
            Ending::Asked if bridge.is_none() && silent == Silent::Unused => Saved::default(),
            // Nobody would see it ask.
            Ending::Asked if unseen => {
                let whole = |bridge| self.save_whole(&folder, bridge, true);
                let copied = bridge.ok_or(STOPPED.to_string()).and_then(whole);
                Saved::said(format!("Saved {}.", copied.map_err(|error| kept_open(id, pid, &error))?))
            }
            Ending::Asked => return self.ask_to_close(id, pid, &place).map(Saved::said),
        };
        let started = kill_studio(pid).map_err(|e| format!("Could not close Studio (process {pid}): {e}"))?;
        self.forget_studio(pid, Exit::Hangar);
        if let StudioPlace::Local { file } = &place
            && !matches!(mode, SyncMode::Custom { .. })
        {
            self.drop_recovery(pid, started, file);
        }
        Ok(saved)
    }

    /// Once the Studio `pid`, which Hangar ended, is gone, delete the recovery files it saved since it
    /// `started` for the place file `file` (see `studio_process::drop_recovery`): what lived only there
    /// is saved by then, or was let go on purpose. Not for a lane a custom command syncs, where Hangar
    /// cannot tell. Answers whether it is gone, which takes a moment, and it holds its files until then.
    fn drop_recovery(&self, pid: u32, started: Option<SystemTime>, file: &str) -> bool {
        let gone = self.server.wait_until(Duration::from_secs(8), || !procs::is_studio(pid));
        if let Some(started) = started.filter(|_| gone) {
            studio_process::drop_recovery(pid, file, started);
        }
        gone
    }

    /// Ask the place's own Studio `pid` of `id`, shown first, to close as its own close button does,
    /// so Studio asks to save what is unsaved there (see `Ending::Asked`). Its exit shows through
    /// `watch_exit`; the user may keep it open. Fails, and it stays open, with no window to ask.
    fn ask_to_close(&self, id: &TargetId, pid: u32, place: &StudioPlace) -> Result<String, NotClosed> {
        if studio_process::hidden(pid) == Some(true) {
            let _ = self.set_hidden(id, false);
        }
        if !studio_process::request_close(pid) {
            let error = format!(
                "{}'s Studio has no window to close yet (it may still be loading), so it stays open. Close it in \
                 Studio.",
                label(id)
            );
            return Err(error.into());
        }
        let why = match place {
            StudioPlace::Published { .. } => "Hangar cannot save a published place's own edits.",
            StudioPlace::Local { .. } => {
                "a custom sync command syncs it, so Hangar cannot tell what lives only there. Saving there keeps \
                 only Hangar's copy of the place, which the next open builds again from the files: keep work in the \
                 files, or use File > Save to File As."
            }
        };
        Ok(format!("Studio closes as with its own close button, asking first to save anything unsaved there: {why}"))
    }

    /// Ask the Studio `bridge` runs in, whoever opened it, to close as its own close button does. It
    /// comes to the front first, so the user sees it ask to save what is unsaved there, and may keep
    /// it open. Its exit shows through `watch_exit`.
    pub fn ask_studio_to_close(&self, bridge: u64) -> Result<(), String> {
        let pid = self.lock().bridges.get(&bridge).and_then(|b| b.pid).filter(|pid| procs::is_studio(*pid));
        let pid = pid.ok_or("Hangar cannot find that Studio's process, so it stays open. Close it in Studio.")?;
        studio_process::set_hidden(pid, false);
        match studio_process::request_close(pid) {
            true => Ok(()),
            false => {
                Err("That Studio has no window to close yet (it may still be loading). Close it in Studio.".into())
            }
        }
    }

    /// Before Hangar ends a Studio that syncs in `mode` (see `Ending::Saved`), saves what lives only
    /// there, which no file holds, in `folder` (see `crate::unsaved`), as its Edit-mode `bridge` says
    /// it (bridge 21), or as `silent` tells without one. Its files are read with `mode`'s rules (see
    /// `Server::studio_only`). Answers what it did, in a sentence: what it saved where, or that a
    /// custom sync command's lane cannot tell. None when nothing lived only
    /// there. Fails, and the Studio must stay open, when Studio could not say (an older bridge, no
    /// answer from a Studio that may hold work, no record of what it opened with), an edit there is
    /// accounted for by no file and no model (see `edited`), the models could not be written, or it
    /// kept being edited while they were (see `CAPTURES`). `edits` says what becomes of those
    /// edits; the rest is saved either way. An older build of bridge 21 closes on what it can tell, and
    /// the answer says what it could not check (see `Unchecked`).
    fn save_studio_only(
        &self,
        mode: &SyncMode,
        bridge: Option<u64>,
        silent: Silent,
        folder: &Path,
        edits: Unwritten,
    ) -> Result<Saved, NotClosed> {
        let copy = |bridge: u64| self.save_whole(folder, bridge, false);
        let all = |bridge: u64| self.save_whole(folder, bridge, true);
        if let SyncMode::Custom { .. } = mode {
            return match (edits, bridge, silent) {
                // Nothing else says what it holds, so all of it is kept, whoever closes it.
                (Unwritten::Copy | Unwritten::Refuse, Some(bridge), _) => {
                    Ok(Saved::said(format!("Saved {}.", all(bridge)?)))
                }
                (Unwritten::Copy | Unwritten::Refuse, None, Silent::Stopped) => Err(STOPPED.into()),
                (Unwritten::Copy | Unwritten::Refuse, None, Silent::Unheard) => Err(UNHEARD.into()),
                _ => Ok(Saved::said(CUSTOM.into())),
            };
        }
        let Some(bridge) = bridge else {
            return match silent {
                Silent::Unused => Ok(Saved::default()),
                Silent::Stopped => Err(STOPPED.into()),
                Silent::Unheard => Err(UNHEARD.into()),
            };
        };
        // Asked again just before the Studio ends, with the stamp of the capture saved: an edit made
        // while that capture serialized and uploaded brings a new one, saved too (see `studio_only`),
        // up to CAPTURES of them. The last is asked about like the rest.
        let (mut since, mut done) = (None, Saved::default());
        for capture in 0..=CAPTURES {
            // The Studio tools' own words for a command that gets no answer are for the agent that ran it.
            let unanswered = |error| if self.server.busy(bridge) { BUSY.to_string() } else { error };
            let mut found = match self.server.studio_only(bridge, since, dialect(mode)).map_err(unanswered)? {
                StudioOnly::Unknown if edits == Unwritten::Copy => {
                    return Ok(Saved::said(format!(
                        "Hangar could not tell what lived only there, so it saved {}.",
                        all(bridge)?
                    )));
                }
                StudioOnly::Unknown => return Err(NO_RECORD.into()),
                StudioOnly::Unchanged => return Ok(done),
                // Edited while the last one saved too: this capture is not saved.
                StudioOnly::Known(_) if capture == CAPTURES => break,
                StudioOnly::Known(found) => found,
            };
            if let Some(changed) = found.edited.as_ref().filter(|_| edits == Unwritten::Refuse) {
                let until = if *changed == Edited::Older { Until::Updated } else { Until::Acted };
                return Err(NotClosed { error: edited(changed, mode), until });
            }
            let mut unsure = None;
            if edits == Unwritten::Copy {
                let (references, all) = self.references(bridge, &found);
                found.references = references;
                unsure = (!all).then(|| UNSURE.to_string());
            }
            let saved = unsaved::save(folder, &found, SystemTime::now())?;
            let copied = match found.edited.as_ref().filter(|_| edits == Unwritten::Copy) {
                Some(Edited::First(edit) | Edited::Unwritten(edit, _) | Edited::Service(edit)) => {
                    Some(format!("Its edits no file holds, first {edit}, are in {}.", copy(bridge)?))
                }
                Some(Edited::Untracked | Edited::Older) => {
                    Some(format!("Any edits no file holds are in {}.", copy(bridge)?))
                }
                None => None,
            };
            let lost = found.edited.as_ref().filter(|_| edits == Unwritten::Lose).map(|edited| match edited {
                Edited::First(changed) => format!(
                    "Its edits to the published place's own instances, first {changed}, are lost, as discard \
                     asked."
                ),
                Edited::Untracked | Edited::Older => LOST_UNTRACKED.to_string(),
                Edited::Unwritten(changed, _) => {
                    format!("Its edits the files do not hold, first {changed}, are lost, as discard asked.")
                }
                Edited::Service(changed) => {
                    format!("Its edits to services' own properties, first {changed}, are lost, as discard asked.")
                }
            });
            let unchecked = found.unchecked.map(|unchecked| {
                let what = match unchecked {
                    Unchecked::Unwritten => "edits two-way sync could not write",
                    Unchecked::UnwrittenAndServices => {
                        "edits two-way sync could not write, and edits to services' own properties,"
                    }
                };
                format!(
                    "This Studio runs an older build of the Hangar bridge, so {what} were not checked; any such \
                     edits are lost. Hangar updates the bridge once no open Studio holds work its files do not."
                )
            });
            let joined = |parts: [Option<String>; 4]| {
                let parts: Vec<String> = parts.into_iter().flatten().collect();
                (!parts.is_empty()).then(|| parts.join(" "))
            };
            let rest = joined([copied, lost, unchecked, None]);
            // An older build of bridge 21 reports no stamp, so its one capture is all there is.
            let stamp = found.stamp;
            let said = joined([saved, rest.clone(), unsure.clone(), None]);
            done = Saved { said, back: Some(found), rest, unsure };
            let Some(stamp) = stamp else { return Ok(done) };
            since = Some(stamp);
        }
        Err(KEPT_EDITING.into())
    }

    /// What the models in `found` refer to outside themselves, which they do not hold, as the Studio of
    /// `bridge` tells, and whether it could tell of all of them.
    fn references(&self, bridge: u64, found: &Unsaved) -> (Vec<Reference>, bool) {
        #[derive(Deserialize)]
        struct Results {
            results: Vec<Shown>,
            total: usize,
            /// It looked under the first of several instances.
            ambiguous: Option<Value>,
        }
        #[derive(Deserialize)]
        struct Shown {
            path: String,
            value: String,
        }
        let (mut references, mut all) = (BTreeSet::new(), true);
        // The models are saved after this, and Windows gives little time as it ends the session.
        let most = if self.lock().quitting { Duration::from_secs(1) } else { REFERENCES };
        let until = Instant::now() + most;
        for model in found.models.iter().filter(|model| !unsaved::studios_own(model)) {
            let Some(outward) = Outward::of(model) else {
                all = false;
                continue;
            };
            for (property, class) in &outward.properties {
                // Every instance with that property under `under`, or none when Studio does not say.
                let look = |under: &str| -> Option<Results> {
                    if Instant::now() > until {
                        return None;
                    }
                    let args = json!({ "under": under, "class": class, "property": property, "limit": 200 });
                    serde_json::from_value(self.server.look(bridge, "search", args).ok()?).ok()
                };
                let mut left = vec![(None, outward.parent.clone())];
                while let Some((at, under)) = left.pop() {
                    let Some(found) = look(&under) else {
                        all = false;
                        continue;
                    };
                    all &= found.ambiguous.is_none();
                    // It shows the first of them, the instance itself before those inside.
                    if found.results.len() < found.total {
                        left.extend(
                            outward.inside(at, &under, property).into_iter().map(|(of, path)| (Some(of), path)),
                        );
                    }
                    for Shown { path, value } in found.results {
                        // One to what was removed from the place is none once it opens again.
                        let set = value != "nil" && !value.starts_with("(not in the place)");
                        if set && outward.lacks(&path, property) {
                            references.insert(Reference { from: path, property: property.clone(), to: value });
                        }
                    }
                }
            }
        }
        (references.into_iter().collect(), all)
    }

    /// Save a copy of the whole place in the Studio of `bridge` in `folder`, with its Terrain and
    /// Workspace's Cameras when asked: that runs Luau, which counts as an edit, so a caller that asks
    /// again for edits after it cannot. Answers what it saved where. Fails rather than miss a child.
    fn save_whole(&self, folder: &Path, bridge: u64, terrain: bool) -> Result<String, String> {
        let (roots, skipped) = self.server.export_all(bridge)?;
        if let Some(first) = skipped.first() {
            return Err(format!("Studio cannot copy {first}, so a copy of its whole place would miss it."));
        }
        // Attributes, tags and what has no form in a project file are in no model and not in the export.
        let mut services = serde_json::Map::new();
        for root in &roots {
            let path = root.path.join("/");
            let mut shown = self.server.look(bridge, "inspect", json!({ "path": path }))?;
            if let Some(attributes) = shown.get_mut("attributes").and_then(Value::as_object_mut) {
                attributes.retain(|name, _| !BRIDGE_MARKERS.contains(&name.as_str()));
            }
            let kept = ["properties", "attributes", "tags"].map(|key| (key.to_string(), shown[key].take()));
            services.insert(path, kept.into_iter().filter(|(_, value)| !value.is_null()).collect());
        }
        let rest = if terrain { self.server.terrain_and_cameras(bridge)? } else { None };
        let saved = unsaved::save_place(folder, &roots, &services, rest.as_deref(), SystemTime::now())?;
        Ok(format!(
            "a copy of its whole place in {}: a model of each service's children{}, and the services' own properties, \
             attributes and tags in services.json (no reference from one service into another is kept)",
            saved.display(),
            if rest.is_some() {
                ", Terrain as a TerrainRegion with what is inside it and Workspace's Cameras"
            } else {
                ""
            }
        ))
    }

    /// The live Edit-mode bridge in Studio process `pid` of `id`, and why there is none (see
    /// `Silent`): one reported from that process (see `stalled`), or none did since Hangar
    /// `opened` it.
    fn bridge_of(&self, id: &TargetId, pid: u32, opened: Option<Opened>) -> (Option<u64>, Silent) {
        let live: Vec<u64> = self.server.studios().into_iter().map(|studio| studio.bridge).collect();
        let state = self.lock();
        let ours = state.bridges.iter().filter(|(_, b)| b.context == Context::Edit && b.pid == Some(pid));
        let ours: Vec<u64> = ours.map(|(bridge, _)| *bridge).collect();
        let reported = !ours.is_empty() || state.targets.get(id).is_some_and(|t| t.reported == Some(pid));
        let silent = match opened {
            _ if reported => Silent::Stopped,
            Some(opened) if opened.hidden && !opened.restored => Silent::Unused,
            _ => Silent::Unheard,
        };
        (ours.into_iter().find(|bridge| live.contains(bridge)), silent)
    }

    /// Show the hidden Studio of `id` that Hangar keeps open in `restored` (its work could not be
    /// saved), so the user can see it and close it in Studio: no list in the window shows it.
    fn show_kept(&self, id: &TargetId) {
        let pid = {
            let mut state = self.lock();
            let state = &mut *state;
            let restored = state.restored.get_mut(id).filter(|r| r.opened.hidden);
            let Some(restored) = restored.filter(|r| !r.opened.pid.is_some_and(studio_process::unseen)) else { return };
            restored.opened.hidden = false;
            let pid = restored.opened.pid;
            for bridge in state.bridges.values_mut().filter(|b| pid.is_some() && b.pid == pid) {
                bridge.hidden = false;
            }
            pid
        };
        if let Some(pid) = pid.filter(|pid| procs::is_studio(*pid)) {
            studio_process::set_hidden(pid, false);
        }
        self.server.recheck_keep_cursor();
    }

    /// Tell the `on_saved` hook what closing the lane Studio of `id` did with what lived only there.
    fn tell_saved(&self, id: &TargetId, said: &str) {
        if let Some(hook) = self.saved.get() {
            hook(id, said);
        }
    }

    /// Drop what is known of a Studio process that closed as `exit` says, and say so.
    fn forget_studio(&self, pid: u32, exit: Exit) {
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
                if target.reported == Some(pid) {
                    target.reported = None;
                }
            }
            affected
        };
        self.server.forget_process(pid, exit);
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
        self.lock().target(id)?.idle_close = minutes;
        self.touch(id);
        self.changed(id);
        Ok(())
    }

    /// Before an agent's call runs in the target's Studio: wait while it opens again to show (see
    /// `reopen`), rather than fail for want of one, and count the call as activity. Fails after
    /// ATTEND, before the agent's side gives up: a call it heard nothing of must not run later.
    fn attend(&self, id: &TargetId) -> Result<(), String> {
        let busy = || self.lock().targets.get(id).is_some_and(|t| t.reopening);
        if !self.server.wait_until(ATTEND, || !busy()) {
            return Err(reopening(id));
        }
        self.touch(id);
        Ok(())
    }

    /// Count something done in the target's Studio as activity, so idle close waits.
    fn touch(&self, id: &TargetId) {
        let now = Instant::now();
        for bridge in self.lock().bridges.values_mut().filter(|b| b.target.as_ref() == Some(id)) {
            bridge.active = now;
        }
    }

    /// Wait on a Studio process Hangar knows, so its closing shows at once without polling.
    fn watch_exit(self: &Arc<Self>, pid: u32) {
        if !self.lock().watched.insert(pid) {
            return;
        }
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            let code = procs::wait_exit(pid);
            // A process the system would not let us wait on still runs; it stays watched, unchecked.
            if procs::is_studio(pid) {
                return;
            }
            let mut state = engine.lock();
            state.watched.remove(&pid);
            state.parents.remove(&pid);
            drop(state);
            if !engine.follow_launcher(pid) {
                engine.forget_studio(pid, exit_of(code));
            }
        });
    }

    /// The process Hangar opened may be Studio's launcher or updater, which starts the real Studio
    /// and exits. When `pid` was one Hangar opened and it started a Studio, that one becomes the
    /// opened Studio, watched (and hidden while it starts) in its place. Whether it did.
    fn follow_launcher(self: &Arc<Self>, pid: u32) -> bool {
        let opened = self.lock().targets.values().find_map(|t| t.opened.filter(|o| o.pid == Some(pid)));
        let Some(opened) = opened else { return false };
        let Some(studio) = procs::children(pid).into_iter().find(|child| procs::is_studio(*child)) else {
            return false;
        };
        for target in self.lock().targets.values_mut() {
            if let Some(o) = target.opened.as_mut().filter(|o| o.pid == Some(pid)) {
                o.pid = Some(studio);
            }
        }
        studio_process::follow(studio, opened.hidden);
        self.save_studios();
        self.watch_exit(studio);
        true
    }

    /// Write the places' tool ports (see `State::ports`). Serialized like studios.json.
    fn save_ports(&self) {
        let _one = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let list: Vec<(TargetId, u16)> = self.lock().ports.iter().map(|(id, port)| (id.clone(), *port)).collect();
        let _ = write_json(&self.data_dir.join("ports.json"), &list);
    }

    /// Write the Studios Hangar opened, so the next start can still close them. Serialized, so the
    /// newest snapshot is the one written last.
    fn save_studios(&self) {
        let _one = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let saved: Vec<SavedStudio> = {
            let state = self.lock();
            let ours = state.targets.iter().filter_map(|(id, t)| {
                let folder = id.lane.is_some().then(|| t.folder.clone());
                Some((id, Restored { opened: t.opened?, folder, mode: t.mode.clone() }))
            });
            let all = ours.chain(state.restored.iter().map(|(id, restored)| (id, restored.clone())));
            let saved = |(id, r): (&TargetId, Restored)| {
                let Opened { pid, hidden, unseen, by_user, .. } = r.opened;
                let (target, folder, mode) = (id.clone(), r.folder, r.mode);
                Some(SavedStudio { target, pid: pid?, hidden, unseen, by_user, folder, mode })
            };
            all.filter_map(saved).collect()
        };
        let path = self.data_dir.join("studios.json");
        let _ = match saved.is_empty() {
            true => std::fs::remove_file(path),
            false => write_json(&path, &saved),
        };
    }

    // ------------------------------------------------------------- Studio tools

    /// Run Luau in the target's Studio (see `Server::run_luau`): in Edit mode once every file change
    /// has synced, or in a running playtest's server or client. Answers {"success", "returnValue",
    /// "output"}.
    pub fn run_luau(&self, id: &TargetId, call: &RunLuau) -> Result<Value, String> {
        self.attend(id)?;
        self.explain(id, self.server.run_luau(id, call))
    }

    /// Run one of Hangar MCP's Studio tools in the target's Studio (see `Server::studio`). In a Rojo
    /// or Argon place, whose instances carry no Hangar id, the files they come from are found by path.
    pub fn studio_tool(
        &self,
        id: &TargetId,
        tool: &str,
        args: Value,
        context: Context,
    ) -> Result<(Value, Option<StudioWrite>), String> {
        self.attend(id)?;
        let (mut result, wrote) = self.explain(id, self.server.studio(id, tool, args, context))?;
        let sourcemap = self.lock().targets.get(id).and_then(|t| t.sourcemap.clone());
        if let Some(sourcemap) = sourcemap {
            sourcemap.add_files(&mut result);
        }
        Ok((result, wrote))
    }

    /// The answer to a Studio command its caller stopped waiting for (see `Server::late`).
    pub fn late(&self, id: &TargetId, command: u64, wait: Duration) -> Result<Value, String> {
        self.server.late(id, command, wait)
    }

    /// Start a playtest in the target's Studio once every file change has synced. Returns once its
    /// server's bridge reports, so Luau can run there.
    pub fn start_playtest(&self, id: &TargetId, mode: Playtest) -> Result<(), String> {
        struct Starting<'a>(&'a Engine, &'a TargetId);
        impl Drop for Starting<'_> {
            fn drop(&mut self) {
                if let Some(target) = self.0.lock().targets.get_mut(self.1) {
                    target.starting = target.starting.saturating_sub(1);
                }
            }
        }
        self.attend(id)?;
        {
            let mut state = self.lock();
            let target = state.target(id)?;
            // Since it was attended.
            if target.reopening {
                return Err(reopening(id));
            }
            target.starting += 1;
        }
        let _starting = Starting(self, id);
        self.explain(id, self.server.start_playtest(id, mode))
    }

    /// End the playtest running in the target's Studio. Returns once its Studio reports it over.
    pub fn stop_playtest(&self, id: &TargetId) -> Result<(), String> {
        self.attend(id)?;
        self.server.stop_playtest(id)
    }

    /// The playtest running in the Studio a call uses (see `Server::playtest`).
    pub fn playtest(&self, id: &TargetId) -> Result<Option<Playtest>, String> {
        self.server.playtest(id)
    }

    /// The target's Studio Output for a read, oldest first (see `Server::output`).
    pub fn output(&self, id: &TargetId, read: &ReadOutput) -> Result<OutputPage, String> {
        self.server.output(id, read)
    }

    /// Studios whose bridge is active, in Edit mode, the most recent first: what `import` reads.
    pub fn studios(&self) -> Vec<OpenStudio> {
        self.server.studios()
    }

    /// Only claim the Studio if a fresh bridge connects from the process we launched, or its child.
    pub fn open_preview(&self, path: &Path) -> Result<FilePreview, String> {
        let before = self.studios();
        if let Some(open) = before.iter().find(|s| is_file_studio(s, path)) {
            return Err(format!(
                "Studio {} already has a file called {} open. Hangar cannot distinguish paths with the same file \
                 name. Reuse that Studio by number only if it is yours. Leave other windows alone.",
                open.bridge, open.name
            ));
        }
        let running = procs::studio_pids();
        let unverified = || {
            format!(
                "Studio may have opened {}. Hangar could not verify the window. Do not retry the launch yet. \
                 Check sync status and look for a Studio dialog. Only use a window you can identify as yours. \
                 On an unverified window lane close only detaches.",
                path.display()
            )
        };
        let Some(launched) = studio_process::open(&path.to_string_lossy(), Opening::Shown)
            .map_err(|error| format!("Could not open Studio: {error}"))?
        else {
            return Err(unverified());
        };
        let connected = || {
            self.studios().into_iter().find_map(|s| {
                if !is_file_studio(&s, path) || before.iter().any(|old| old.bridge == s.bridge) {
                    return None;
                }
                let pid = self.lock().bridges.get(&s.bridge)?.pid?;
                let ours = pid == launched || procs::parent_process(pid) == Some(launched);
                (ours && !running.contains(&pid) && procs::is_studio(pid)).then(|| FilePreview {
                    path: path.into(),
                    bridge: s.bridge,
                    pid,
                })
            })
        };
        self.server.wait_until(REPORT_TIMEOUT, || connected().is_some());
        connected().ok_or_else(|| {
            let fresh = self.studios().iter().any(|s| before.iter().all(|old| old.bridge != s.bridge));
            match fresh {
                true => unverified(),
                false => format!(
                    "{} No new Studio is connected to Hangar, so the bridge in the launched one may never have \
                     reached Hangar. Studio's Output may say why (Hangar Sync could not reach Hangar).",
                    unverified()
                ),
            }
        })
    }

    /// Only the launching caller can supply this preview, after its last lane has detached. Asked to
    /// close, Studio shows a save prompt for every place file, an untouched one too, which waits for
    /// the user. So Hangar ends the Studio instead, as that prompt's Don't Save does, once its bridge
    /// says nothing was edited there since it opened or was saved (see `Server::edited`), or with
    /// `discard`, which an agent asks for on purpose.
    pub fn close_preview(&self, preview: &FilePreview, target: &TargetId, discard: bool) -> Result<String, String> {
        let pid = preview.pid;
        if !procs::is_studio(pid) {
            return Ok(format!("Preview window closed. Studio {} already exited.", preview.bridge));
        }
        let studios = self.studios();
        let expected = target.to_string();
        let process = |s: &OpenStudio| self.lock().bridges.get(&s.bridge).and_then(|b| b.pid);
        if !studios.iter().any(|s| preview.matches(s, process(s)) && s.syncs.as_ref() == Some(&expected))
            || studios.iter().any(|s| s.bridge != preview.bridge && process(s) == Some(pid))
        {
            return Err(format!(
                "Window still open. Hangar cannot verify the original Studio {}. Disconnect leaves the window open. \
                 Check sync status and close only the original preview in Studio before replacing it.",
                preview.bridge
            ));
        }
        if hangar_server::aimed(Some(preview.bridge), || self.playtest(target))?.is_some() {
            return Err("The preview is running a playtest. Stop it before closing this lane.".into());
        }
        if !discard {
            let why = match self.server.edited(preview.bridge) {
                Ok(false) => None,
                Ok(true) => Some("It was edited since it opened or was last saved, maybe by the user.".into()),
                Err(error) => Some(format!("Hangar cannot tell whether it was edited: {error}")),
            };
            if let Some(why) = why {
                return Err(format!(
                    "Window still open. {why} Keep the edits in Studio {} with lane save and close again, or close \
                     with discard true to lose them.",
                    preview.bridge
                ));
            }
        }
        let started = kill_studio(pid).map_err(|e| format!("Could not close Studio (process {pid}): {e}"))?;
        self.forget_studio(pid, Exit::Hangar);
        let gone = self.drop_recovery(pid, started, &preview.path.file_name().unwrap_or_default().to_string_lossy());
        // Ended either way: one with much to let go takes longer to leave.
        let how = if gone { "exited" } else { "is still exiting; nothing is left to do" };
        Ok(format!("Preview window closed. Studio {} {how}.", preview.bridge))
    }

    /// Save the place open in the target's Studio (the one a call aims at, see `aimed`) through
    /// Roblox's Studio MCP, as File > Save does: a new version of a published place, never published,
    /// or the place file it came from. Refused for a place file Hangar builds (a lane's, or a place's
    /// that has no published place): the next open builds it again from the files. With Hangar sync
    /// it saves once that Studio has the latest file edits (see `barrier`), and refuses when it can't
    /// get them; with a sync tool Hangar hears nothing from, the reply says they are unverified.
    pub fn save_studio(&self, id: &TargetId, notes: Option<&str>) -> Result<String, String> {
        const BUILT: &str = "This Studio runs a place file Hangar builds from the files, which the next open builds \
            again, so saving it would keep nothing. Keep work in files: instance save writes instances to model files.";
        const PLAYING: &str = "A playtest runs in that Studio, and Studio saves only in Edit mode. Stop it (playtest \
            action=stop), then save again.";
        self.attend(id)?;
        let bridge = self.server.edit_bridge(id)?;
        let studios = self.studios();
        let studio = studios.iter().find(|s| s.bridge == bridge);
        let studio = studio.ok_or("That Studio's Hangar bridge is no longer connected.")?;
        // The bridge names a place file by its file name, so a path in it is no file of Hangar's.
        let built = !studio.name.contains(['/', '\\']) && self.data_dir.join("places").join(&studio.name).is_file();
        // The bridge names a place from Roblox by its ID alone.
        let label = if studio.name.is_empty() { id.to_string() } else { studio.name.clone() };
        let place = match studio.place_id {
            0 if built => return Err(BUILT.into()),
            0 => studio_mcp::Place::File(studio.name.clone()),
            _ if studio.universe_id == 0 => {
                return Err(format!(
                    "Studio names no experience for {label}, so Hangar can't tell Roblox's Studio MCP which Studio \
                     to save. Save in Studio."
                ));
            }
            place => studio_mcp::Place::Published { place, universe: studio.universe_id },
        };
        // Roblox's list holds nothing that tells apart Studios the bridges report alike (a place from
        // Roblox by its IDs, a place file by its name), so while another is open, the one listed might
        // be it. `studio_mcp::save` then needs a single match in its list too, from a Studio that is
        // this one or runs a bridge too (see `studio_mcp::Studios`).
        let alike = |s: &&OpenStudio| match studio.place_id {
            0 => s.place_id == 0 && s.name.eq_ignore_ascii_case(&studio.name),
            place => (s.place_id, s.universe_id) == (place, studio.universe_id),
        };
        let alike = studios.iter().filter(alike).count();
        if alike > 1 {
            return Err(format!(
                "{alike} Studios connected to Hangar have {label} open, so Hangar can't tell Roblox's Studio MCP \
                 which one to save. Close all but this one, or save in Studio."
            ));
        }
        if self.playtest(id)?.is_some() {
            return Err(PLAYING.into());
        }
        // The processes the bridges report from: the live Edit ones counted above, and playtests'.
        let (this, bridged) = {
            let state = self.lock();
            let pid = |bridge: &u64| state.bridges.get(bridge).and_then(|b| b.pid);
            let edit = studios.iter().filter_map(|s| pid(&s.bridge));
            let playtests = state.bridges.values().filter(|b| b.context != Context::Edit).filter_map(|b| b.pid);
            (pid(&bridge), edit.chain(playtests).collect::<Vec<u32>>())
        };
        let this = this.ok_or(
            "Hangar can't find that Studio's process, so it can't tell which Studio Roblox's Studio MCP lists is \
             this one. Save in Studio.",
        )?;
        let unverified = match self.barrier(id).map_err(|why| format!("Not saved: {why}"))? {
            Barrier::Synced(_) => None,
            Barrier::Unverified(why) => Some(why),
        };
        let save = || {
            // Roblox's Studio MCP has it save, not a command its bridge hears.
            self.server.rouse(bridge, studio_mcp::LONGEST);
            studio_mcp::save(&place, &label, notes, &studio_mcp::Studios { this, bridged: &bridged })
        };
        let saved = match place {
            studio_mcp::Place::File(_) => self.server.note_saved(bridge, save)?,
            studio_mcp::Place::Published { .. } => save()?,
        };
        Ok(match unverified {
            Some(why) => format!("{saved} {why}"),
            None => saved,
        })
    }

    /// Make a Rojo project named `name` in `folder` (missing or empty) from the place open in the
    /// Studio of `bridge` (see `studios`).
    pub fn import(&self, bridge: u64, folder: &Path, name: &str) -> Result<hangar_sync::Imported, String> {
        self.server.import(bridge, folder, name)
    }

    /// Select in the target's Studio the instances `file` makes. Answers their paths in the place.
    pub fn select(&self, id: &TargetId, file: &Path) -> Result<Vec<String>, String> {
        self.attend(id)?;
        self.server.select(id, file)
    }

    /// Render the target's Studio viewport, or a playtest client's, to images in the data folder's
    /// renders (see `Server::render`). A still Studio could not capture is taken from its window
    /// instead, where that is shown (see `still_of_window`).
    pub fn render(&self, id: &TargetId, call: &Render) -> Result<Rendered, String> {
        self.attend(id)?;
        if call.records() {
            return self.explain(id, self.record(id, call));
        }
        let mut rendered = match self.server.render(id, call) {
            Ok(rendered) => rendered,
            Err(RenderError::Studio(why)) if from_window_fits(call) => self.still_of_window(id, call, why)?,
            Err(error) => return self.explain(id, Err(error.to_string())),
        };
        // Rojo or Argon: the server had nothing to wait on.
        if call.context == LuauContext::Edit
            && let Some(why) = self.unverified(id)?
        {
            rendered.files = Some(FilesSynced::Unverified(why));
        }
        Ok(rendered)
    }

    /// `render` with a saved video (see `Render::saved`): a new storyboard of it, which needs no
    /// Studio. The path the call names starts at the agent's `folder`, and the video must be an MP4
    /// inside that or the data folder's videos (see `saved_video`).
    pub fn storyboard(&self, folder: &Path, call: &Render) -> Result<Rendered, String> {
        let asked = call.saved().ok_or("render names no saved video")?;
        let file = saved_video(asked, folder, &self.data_dir.join("videos"))?;
        #[cfg(windows)]
        return crate::video_read::storyboard(&file, call, &self.data_dir);
        #[cfg(not(windows))]
        {
            let _ = file;
            Err("Reading a video needs Windows".into())
        }
    }

    /// A still of the Studio window a render shows (see `window_of`), for one Studio could not
    /// capture itself (`why`), with whether Studio had the latest files as an Edit-mode render has
    /// it. Fails with `why`, and why the window cannot stand in, when it cannot: hidden or
    /// minimized, say, or a client whose window Hangar cannot tell.
    #[cfg(windows)]
    fn still_of_window(&self, id: &TargetId, call: &Render, why: String) -> Result<Rendered, String> {
        use hangar_control::{FromWindow, MAX_RENDER_WIDTH, RENDER_WIDTH};
        let width = call.width.unwrap_or(RENDER_WIDTH).clamp(16, MAX_RENDER_WIDTH);
        let taken = self.window_of(id, call).and_then(|(window, view)| crate::video::window_still(window, view, width));
        let (frame, viewport) = taken.map_err(|instead| {
            let why = why.trim_end_matches('.');
            format!("{why}. Hangar could not take it from Studio's window instead: {instead}.")
        })?;
        let files = if call.context == LuauContext::Edit { self.server.files_synced(id) } else { None };
        let name = call.player.as_deref().unwrap_or("view");
        let name: String =
            name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
        let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
        let folder = self.data_dir.join("renders");
        let image =
            hangar_server::render::save_frame(&folder, &format!("{name}-{at}"), &frame, call.format, call.quality)?;
        let window = Some(FromWindow { why, viewport });
        Ok(Rendered { images: vec![image], files, storyboard: None, video: None, window })
    }

    /// Windows only: elsewhere a still Studio could not capture fails with why.
    #[cfg(not(windows))]
    fn still_of_window(&self, _: &TargetId, _: &Render, why: String) -> Result<Rendered, String> {
        Err(why)
    }

    /// The window a still of the target's Studio is taken from (its raw handle), with the size of
    /// the viewport in it where a bridge says: in Edit mode and a solo playtest that Studio's own,
    /// in a multiplayer playtest the client's (see `client_window`). Refused while hidden.
    #[cfg(windows)]
    fn window_of(&self, id: &TargetId, call: &Render) -> Result<(isize, Option<(u32, u32)>), String> {
        let bridge = self.server.edit_bridge(id)?;
        let pid = self.lock().bridges.get(&bridge).and_then(|b| b.pid);
        let pid = pid.ok_or("Hangar can't tell which process that Studio is")?;
        let multiplayer = matches!(self.server.playtest(id)?, Some(Playtest::Multiplayer(_)));
        let (pid, view) = match call.context {
            LuauContext::Client if multiplayer => self.client_window(id, pid, call.player.as_deref())?,
            _ => (pid, self.server.viewport(id)),
        };
        let window = studio_process::main_window(pid).ok_or("that Studio has no window yet")?;
        if studio_process::hidden(pid) == Some(true) {
            return Err("that Studio is hidden (lane open with hidden false shows it)".into());
        }
        Ok((window, view))
    }

    /// The process of a multiplayer playtest's client `player` (None: the first), whose window a
    /// still is taken from, with its viewport's size. Each client is a Studio of its own, started by
    /// the playtest's server Studio, itself started by the Edit Studio `edit` (its process). Nothing
    /// outside a client names its player: every client's window is titled by its place ("Place1 -
    /// Roblox Studio"), and their command lines differ only by a launch index (-instanceId
    /// StudioPlayer_0, StudioPlayer_1), which need not follow the Player1, Player2 names the server
    /// gives clients as they join. So the client says when its process started (Roblox's
    /// elapsedTime counts from then, about 45 ms after Windows' creation time, as seen with real
    /// multiplayer playtests), and its window is that of the one Studio under `edit` that started
    /// then (see `started_at`). Studio starts a playtest's clients about a second apart.
    #[cfg(windows)]
    fn client_window(
        &self,
        id: &TargetId,
        edit: u32,
        player: Option<&str>,
    ) -> Result<(u32, Option<(u32, u32)>), String> {
        let code = "local view = workspace.CurrentCamera.ViewportSize\n\
                    return { started = DateTime.now().UnixTimestampMillis - elapsedTime() * 1000, width = view.X, \
                    height = view.Y }";
        let player = player.map(str::to_string);
        let ask = RunLuau { code: code.into(), context: LuauContext::Client, player, game: false, timeout: Some(10) };
        // Its own error is the render's already, such as no client by that name.
        let reply = self.server.run_luau(id, &ask).map_err(|_| "its client did not answer")?;
        let said = |key: &str| reply.get("returnValue").and_then(|value| value.get(key)).and_then(Value::as_f64);
        let started = said("started").filter(|ms| *ms > 0.0).ok_or("its client did not say when it started")?;
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs_f64(started / 1000.0);
        let side = |key: &str| said(key).filter(|side| (1.0..=16384.0).contains(side)).map(|side| side.round() as u32);
        let studios = |pid: u32| procs::children(pid).into_iter().filter(|child| procs::is_studio(*child));
        let clients = studios(edit).flat_map(studios);
        let clients: Vec<(u32, SystemTime)> =
            clients.filter_map(|pid| Some((pid, studio_process::started(pid)?))).collect();
        let pid = started_at(&clients, started).ok_or("Hangar could not tell which window is that player's")?;
        Ok((pid, side("width").zip(side("height"))))
    }

    /// Record the window of the target's Studio (the one a call uses) for `render` with video (see
    /// `Render::video`), once file changes have synced as far as they can, as for an Edit-mode
    /// still, with `files` saying how far. A hidden Studio is refused, never shown. One behind other
    /// windows is heard in the video and by nobody else. With `Render::record` it records across
    /// calls, one video a Studio at a time (see `RECORDINGS`). With `Render::fullscreen` its window
    /// grows to fill the screen while it records (see `fullscreen`).
    #[cfg(windows)]
    fn record(&self, id: &TargetId, call: &Render) -> Result<Rendered, String> {
        use hangar_control::Record;
        let bridge = self.server.edit_bridge(id)?;
        let pid = self.lock().bridges.get(&bridge).and_then(|b| b.pid);
        let pid = pid.ok_or("Hangar can't tell which process that Studio is, so it can't find its window")?;
        let recordings = || RECORDINGS.lock().unwrap_or_else(|p| p.into_inner());
        match call.record {
            Some(Record::Stop) => {
                let Recording { control, thread, files } = recordings().remove(&pid).ok_or(
                    "No video records in that Studio; start one with render and record start, or record seconds \
                     with video.",
                )?;
                control.stop();
                let rendered = thread.join().unwrap_or_else(|_| Err("Recording Studio's window failed".into()));
                return Ok(Rendered { files, ..rendered? });
            }
            Some(Record::Start) if recordings().get(&pid).is_some_and(|running| !running.thread.is_finished()) => {
                return Err("A video already records in that Studio; stop it (render with record stop) first".into());
            }
            Some(Record::Start) | None => {}
        }
        if call.instance.is_some() || call.devices.as_ref().is_some_and(|devices| !devices.is_empty()) {
            return Err("A video records the viewport as it is; instance and devices are for still renders".into());
        }
        match call.context {
            LuauContext::Edit => {}
            // A solo playtest's client plays in this Studio's own window.
            LuauContext::Client => match self.server.playtest(id)? {
                Some(Playtest::Play) => {}
                Some(Playtest::Multiplayer(_)) => {
                    return Err(
                        "A multiplayer client plays in a window of its own, which is not recorded. Render one \
                                image of it, or record a solo playtest."
                            .into(),
                    );
                }
                Some(Playtest::Run) | None => {
                    return Err("No playtest with a player runs in this Studio. Start one with playtest, then record \
                                it."
                    .into());
                }
            },
            LuauContext::Server => {
                return Err("A playtest's server has no viewport; record its client (context client)".into());
            }
        }
        if studio_process::hidden(pid) == Some(true) {
            return Err("That Studio is hidden, and Windows records nothing of a hidden window. Show it (lane open \
                        with hidden false), or render with seconds for a storyboard."
                .into());
        }
        let files = match self.unverified(id)? {
            // As in a client's still: a playtest runs what its start copied.
            _ if call.context == LuauContext::Client => None,
            Some(why) => Some(FilesSynced::Unverified(why)),
            None => self.server.files_synced(id),
        };
        let window = studio_process::main_window(pid).ok_or("That Studio has no window to record yet")?;
        let view = self.server.viewport(id);
        // Behind other windows Studio is silent as its setting wants, so it is told to play all the
        // same, hushed so that only the video hears it.
        let turn = HEARING.lock().unwrap_or_else(|p| p.into_inner());
        let hush = (!studio_process::foreground(pid)).then(|| crate::studio_sound::hush(pid));
        let played = hush.is_some() && self.server.hear(id, Some(crate::video::longest(call)));
        if played {
            studio_process::refocus(pid);
        }
        drop(turn);
        let gain = if hush.is_some() { crate::studio_sound::Hush::GAIN } else { 1.0 };
        let studio = crate::video::Source { window, pid, gain, fullscreen: call.fills_screen() };
        let control = Arc::new(crate::video::Control::default());
        let (server, target, asked, data_dir) = (self.server.clone(), id.clone(), call.clone(), self.data_dir.clone());
        let recording = {
            let control = control.clone();
            move || {
                let rendered = crate::video::render(studio, view, &asked, &data_dir, control);
                heard(&server, &target, pid, hush, played, rendered)
            }
        };
        if call.record.is_none() {
            return Ok(Rendered { files, ..recording()? });
        }
        let thread = std::thread::spawn(recording);
        if !control.wait_begun(crate::video::starting()) {
            control.stop();
            let rendered = thread.join().unwrap_or_else(|_| Err("Recording Studio's window failed".into()));
            return rendered.and(Err("The video stopped as it began; Studio's window gave no frame in time".into()));
        }
        let begun = Rendered { images: Vec::new(), files: files.clone(), storyboard: None, video: None, window: None };
        recordings().insert(pid, Recording { control, thread, files });
        Ok(begun)
    }

    /// Video needs Windows (see the Windows `record`).
    #[cfg(not(windows))]
    fn record(&self, _: &TargetId, _: &Render) -> Result<Rendered, String> {
        Err("Video needs Windows; render with seconds for a storyboard instead.".into())
    }

    // ------------------------------------------------------------- the bridges, for the server

    /// Which target a bridge's poll belongs to, by its place and Studio process; also notes its
    /// window and activity, and closes it when idle long enough.
    fn route(self: &Arc<Self>, bridge: u64, poll: &Poll, connection: Option<Connection>) -> Route {
        let known = self.lock().bridges.get(&bridge).and_then(|b| b.pid);
        let pid = known.or_else(|| connection_studio(connection));
        let hidden = pid.and_then(studio_process::hidden).unwrap_or(false);
        if let Some(pid) = pid.filter(|_| hidden) {
            studio_process::watch(pid); // again after a restart of Hangar
        }
        let foreground = pid.is_some_and(studio_process::foreground);
        let owners = if poll.context == Context::Edit { Vec::new() } else { self.owners(pid) };
        let place_name = poll.place_name.clone().filter(|name| poll.place_id == 0 && name.len() <= MAX_PLACE_NAME);
        let now = Instant::now();
        let busy = self.server.busy(bridge);
        let (route, idle, shown) = {
            let mut state = self.lock();
            state.bridges.retain(|_, b| b.seen.elapsed() < BRIDGE_KEPT);
            let target = match poll.context {
                Context::Edit => state.resolve(poll.place_id, place_name.as_deref(), pid),
                Context::Server | Context::Client => {
                    state.target_of(&owners).or_else(|| state.resolve(poll.place_id, place_name.as_deref(), pid))
                }
            };
            let studio = match poll.context {
                Context::Edit => pid,
                Context::Server | Context::Client => state.edit_bridge_of(&owners).and_then(|b| b.pid),
            };
            let before = state.bridges.get(&bridge);
            let reported = poll.idle.and_then(|idle| now.checked_sub(Duration::from_secs(idle)));
            let active = match (foreground, before.map(|b| b.active), reported) {
                (true, _, _) => now,
                (false, Some(before), Some(reported)) => before.max(reported),
                (false, before, reported) => before.or(reported).unwrap_or(now),
            };
            let closing = before.map_or(IdleClose::Waiting, |b| b.closing.polled(poll.synced, active));
            let was_hidden = before.map(|b| b.hidden);
            let found = target.as_ref().and_then(|t| state.targets.get(t));
            let minutes = found.and_then(|t| t.idle_close);
            // On a place file Hangar built, not a published place Studio downloads itself.
            let built = found.is_some_and(|t| matches!(t.place, StudioPlace::Local { .. }));
            let opened = built && found.is_some_and(|t| t.opened.is_some_and(|o| o.pid.is_none() || o.pid == pid));
            // A Studio running a command is in use, however long ago its last one came, and so is one
            // whose playtest's server runs one (a long soak in a client, say).
            let running = state.bridges.iter().any(|(other, b)| b.target == target && self.server.busy(*other));
            let busy = busy || (target.is_some() && running);
            let idle = minutes.filter(|minutes| {
                poll.context == Context::Edit
                    && poll.idle.is_some()
                    && closing == IdleClose::Waiting
                    && !busy
                    && active.elapsed() >= Duration::from_secs(u64::from(*minutes) * 60)
            });
            let record = Bridge {
                context: poll.context,
                pid,
                target: target.clone(),
                seen: now,
                active,
                hidden,
                synced: poll.synced,
                closing: if idle.is_some() { IdleClose::Closing } else { closing },
            };
            state.bridges.insert(bridge, record);
            if poll.context == Context::Edit
                && let (Some(t), Some(pid)) = (&target, pid)
                && let Some(reported) = state.targets.get_mut(t)
            {
                reported.reported = Some(pid);
            }
            let shown = (was_hidden != Some(hidden)).then(|| target.clone()).flatten();
            (Route { target: target.clone(), pid, studio, opened }, idle.zip(target), shown)
        };
        if let Some(pid) = pid {
            self.watch_exit(pid);
        }
        if let Some(target) = shown {
            self.changed(&target);
        }
        if let Some((minutes, target)) = idle {
            let engine = Arc::clone(self);
            std::thread::spawn(move || engine.close_idle(&target, bridge, minutes));
        }
        route
    }

    /// The Studio processes whose Edit-mode bridge a DataModel in `pid` belongs to: its own (a solo
    /// playtest runs in its Studio's process), and for a multiplayer playtest's server or client, the
    /// Studio that started it. Looked up outside the engine's lock.
    fn owners(&self, pid: Option<u32>) -> Vec<u32> {
        let Some(pid) = pid else { return Vec::new() };
        let known = self.lock().parents.get(&pid).copied();
        let parent = known.unwrap_or_else(|| {
            let parent = procs::parent_process(pid);
            let mut state = self.lock();
            // Only while it is watched, which forgets it once it exits and its number may be reused.
            if state.watched.contains(&pid) {
                state.parents.insert(pid, parent);
            }
            parent
        });
        let mut owners = vec![pid, studio_process::root(pid)];
        owners.extend(parent);
        owners
    }

    /// Close an idle Studio. One that stays open is tried again only as `Until` says.
    fn close_idle(&self, id: &TargetId, bridge: u64, minutes: u32) {
        match self.close(id, Unwritten::Copy) {
            Ok(Saved { said, .. }) => {
                let closed = format!("{}: closed its Studio after {minutes} min idle", label(id));
                match said {
                    Some(said) => {
                        self.notice(format!("{closed}. {said}"));
                        self.tell_saved(id, &said);
                    }
                    None => self.notice(closed),
                }
            }
            Err(kept) => {
                // Otherwise the bridge stays `Closing`, so this runs once (see `Until`).
                if kept.until == Until::Acted {
                    if self.lock().bridges.get(&bridge).is_some_and(|b| b.hidden) {
                        let _ = self.set_hidden(id, false);
                    }
                    if let Some(b) = self.lock().bridges.get_mut(&bridge) {
                        b.closing = IdleClose::Kept { synced: b.synced, active: b.active };
                    }
                }
                self.notice(format!("{}: its Studio is idle but was not closed: {}", label(id), kept.error));
            }
        }
    }

    /// The target whose Studio printed a batch of Output; a Studio that prints is in use.
    fn route_output(&self, batch: &OutputBatch, connection: Option<Connection>) -> Route {
        let pid = connection_studio(connection);
        let owners = self.owners(pid);
        let (target, studio) = {
            let state = self.lock();
            let name = batch.place_name.as_deref().filter(|name| batch.place_id == 0 && name.len() <= MAX_PLACE_NAME);
            let target = state.target_of(&owners).or_else(|| state.resolve(batch.place_id, name, pid));
            (target, state.edit_bridge_of(&owners).and_then(|b| b.pid))
        };
        if let Some(id) = &target {
            self.touch(id);
        }
        Route { target, pid, studio, opened: false }
    }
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
            also: None,
            mode,
            port: None,
            server: None,
            sourcemap: None,
            unmapped: None,
            crashes: Vec::new(),
            backups: Vec::new(),
            pulling: false,
            idle_close: None,
            keep_cursor: None,
            opened,
            reported: None,
            opening: Arc::default(),
            choosing: Arc::default(),
            reopening: false,
            starting: 0,
            kept: None,
        }
    }
}

/// Why a lane's Studio cannot say what lives only there: its bridge stopped answering.
const STOPPED: &str = "Its Hangar bridge stopped answering, so it cannot say what lives only there.";

/// Why a lane's Studio cannot say what lives only there: it runs something else, or hangs.
const BUSY: &str = "Studio is busy or frozen, so it cannot say what lives only there.";

/// Why a lane's Studio cannot say what lives only there: no bridge has answered from it, while it
/// may hold work (see `Silent::Unheard`).
const UNHEARD: &str = "Its Hangar bridge has not answered yet (Studio may still be loading, or Hangar restarted since \
                       it opened), so it cannot say what lives only there.";

/// What closing a lane a custom sync command syncs says: Hangar cannot read where that command puts
/// files, so it ends the Studio as it is (see `Ending::Saved`).
const CUSTOM: &str = "A custom sync command syncs it, so Hangar cannot tell what lived only in its Studio, and \
                      nothing there was saved.";

/// Why a lane's Studio cannot say what lives only there: its bridge has no record of what it opened
/// with (see `opened` in Sync.luau), as after a bridge update that `shared` did not outlive.
const NO_RECORD: &str = "Its Hangar bridge has no record of what the Studio opened with, so it cannot tell what \
                         lives only there; keep what matters with instance save first.";

/// How many captures of what lives only in a Studio closing saves at most: each edit made while one
/// was saved brings another, and one made while the last was saved keeps the Studio open (see
/// `Engine::save_studio_only`).
const CAPTURES: usize = 3;

/// Why a Studio stays open: edits kept coming while Hangar saved what lives only there.
const KEPT_EDITING: &str = "It kept being edited while Hangar saved what lives only there; close it again once nobody \
                            edits it.";

/// What closing says when Hangar could not tell all its models refer to (see `Engine::references`).
const UNSURE: &str =
    "Hangar could not check all that those refer to elsewhere in the place, so some references may be lost.";

/// What the bridge itself keeps as attributes on ServerStorage (see BRIDGE_MARKERS in Sync.luau).
const BRIDGE_MARKERS: [&str; 6] =
    ["HangarId", "HangarToken", "HangarActive", "HangarPort", "HangarPlace", "HangarBase"];

/// How long looking for those may take in all.
const REFERENCES: Duration = Duration::from_secs(20);

/// What showing an `unseen` Studio did (see `Engine::open_studio`).
const REOPENED: &str = "Its Studio ran on a hidden desktop, so Hangar opened it again to show it.";

/// How long a Studio that opens again to show stays hidden for its Terrain to go back (see
/// `Engine::reopen`) while it does not connect: one that waits for the user must show, and its new
/// windows are not hidden any longer.
const HELD: Duration = studio_process::STARTUP;

/// Why an agent's call did not run (see `Engine::attend`).
fn reopening(id: &TargetId) -> String {
    format!("{}'s Studio is opening again to show it, so this did not run. Try again in a moment.", label(id))
}

/// How long an agent's call waits for a Studio that opens again (see `Engine::attend`). Its side waits
/// 31 s for the shortest Luau, the sync barrier's 10 s included.
const ATTEND: Duration = Duration::from_secs(15);

/// What closing a lane's Studio with discard says of edits its bridge cannot tell.
const LOST_UNTRACKED: &str = "Any edits its Hangar bridge did not see, which no file or model holds, are lost, as discard \
                              asked.";

/// Why a lane's Studio stays open: it made an edit no file or model accounts for, or its bridge
/// cannot tell (see `Edited`). A published lane's place file is Hangar's copy, which the next lane
/// open builds again, so saving it there keeps nothing. Never advises publishing: that Studio holds
/// a working copy's unreviewed state. What two-way sync did not write, and a service's own
/// property, last only in the files; in `mode`, the way to get them there.
fn edited(changed: &Edited, mode: &SyncMode) -> String {
    let what = match changed {
        Edited::First(changed) => {
            format!("its Studio changed that place's own instances, which closing cannot save (first {changed})")
        }
        Edited::Untracked => {
            return "Its Hangar bridge was updated after the Studio opened, so it cannot tell whether every edit made \
                    there reached the files. Keep what matters with instance save, or make it in the files"
                .to_string();
        }
        Edited::Older => {
            return "Its Studio runs an older build of the Hangar bridge, which cannot tell whether it saw every edit \
                    to the published place's own instances (Hangar updates the bridge once it closes). Keep what \
                    matters with instance save, or make it in the files"
                .to_string();
        }
        Edited::Unwritten(changed, hangar_server::NotWritten::Refused) => {
            return format!(
                "Its Studio made an edit two-way sync did not write to the files (first {changed}; the place's log \
                 says why). To keep it, make that change in the files, so Hangar writes it from there"
            );
        }
        // Another tool's Studio (Rojo, Argon, none) sends Hangar no edit, so each is unsent.
        Edited::Unwritten(changed, hangar_server::NotWritten::Unsent) => {
            return match mode {
                SyncMode::Hangar => format!(
                    "Two-way sync was off when its Studio made an edit, so it never reached the files (first \
                     {changed}). To keep it, turn two-way sync on, which sends it, or make that change in the files"
                ),
                SyncMode::Rojo => format!(
                    "Its Studio made an edit the files do not hold, and Rojo writes no Studio edit to them (first \
                     {changed}). To keep it, pull it into the files (Pull, or sync rojo pull), or make that change \
                     in the files"
                ),
                SyncMode::Argon => format!(
                    "Its Studio made an edit Argon has not written to the files (first {changed}). To keep it, let \
                     Argon's two-way sync write it, or make that change in the files"
                ),
                SyncMode::Custom { .. } | SyncMode::None => format!(
                    "Its Studio made an edit the files do not hold, and nothing writes Studio's edits to them \
                     (first {changed}). To keep it, make that change in the files"
                ),
            };
        }
        Edited::Unwritten(changed, hangar_server::NotWritten::Unanswered) => {
            return format!(
                "Its Studio made an edit while Hangar did not answer its edits, and the files do not hold it \
                 (first {changed}). To keep it, make it again in Studio so two-way sync sends it, or make that \
                 change in the files"
            );
        }
        Edited::Service(changed) => {
            return format!(
                "Its Studio changed a service's own property or attribute, which closing cannot save (first \
                 {changed}). To keep it, set that value on the service in the project file ($properties or \
                 $attributes) or its init.meta.json, so it syncs"
            );
        }
    };
    format!(
        "It started from the published place, and {what}. To keep such edits, save the changed instances with \
         instance save, or a copy of the place with File > Save to File As; Ctrl+S saves Hangar's copy, which the \
         next lane open replaces"
    )
}

/// Why Hangar left the lane Studio of `id` open: closing it would lose what lives only there.
fn kept_open(id: &TargetId, pid: u32, error: &str) -> String {
    let way_out = match studio_process::unseen(pid) {
        true => format!(
            "It runs on a hidden desktop, so no window shows it (process {pid}). To let that go, close it again in Hangar's Studios list, or end that process once it is not listed."
        ),
        false => "To let that go, close it in Studio.".to_string(),
    };
    format!("{}'s Studio stays open, so nothing in it is lost. {}. {way_out}", label(id), error.trim_end_matches('.'))
}

/// Whether a still can be taken from Studio's window when Studio cannot capture it: one of what the
/// viewport shows now, so not framed on an instance, nor per device, nor a storyboard.
fn from_window_fits(call: &Render) -> bool {
    call.instance.is_none() && call.devices.as_ref().is_none_or(Vec::is_empty) && call.seconds.is_none()
}

/// How far a client's own idea of when its process started may be from Windows' (see
/// `Engine::client_window`): Roblox's clock starts about 45 ms after the process does, and Studio
/// starts a playtest's clients about a second apart.
#[cfg(windows)]
const START_SLACK: Duration = Duration::from_millis(300);

/// Of `processes`, each with when it started, the one that started at `at`: the only one within
/// START_SLACK of it. None when none is, or several are.
#[cfg(windows)]
fn started_at(processes: &[(u32, SystemTime)], at: SystemTime) -> Option<u32> {
    let apart = |started: SystemTime| started.duration_since(at).unwrap_or_else(|before| before.duration());
    let mut near = processes.iter().filter(|(_, started)| apart(*started) <= START_SLACK);
    match (near.next(), near.next()) {
        (Some((pid, _)), None) => Some(*pid),
        _ => None,
    }
}

/// The saved video a render names (`asked`, starting at the agent's `folder`): an MP4 file inside
/// that folder or `videos`, Hangar's own, with links followed. Refused anywhere else, so render
/// reads no other file.
fn saved_video(asked: &Path, folder: &Path, videos: &Path) -> Result<PathBuf, String> {
    let file = folder.join(asked);
    let found = std::fs::canonicalize(&file).map_err(|_| format!("No video at {}", asked.display()))?;
    let inside = |root: &Path| std::fs::canonicalize(root).is_ok_and(|root| found.starts_with(root));
    if !inside(folder) && !inside(videos) {
        return Err(format!(
            "{} is outside your folder and Hangar's videos ({}); render reads saved videos only there",
            asked.display(),
            videos.display()
        ));
    }
    if !found.is_file() || !found.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("mp4")) {
        return Err(format!("{} is not an MP4 file", asked.display()));
    }
    Ok(file)
}

/// Force-end a Studio Hangar opened, with the playtest Studios it started (a multiplayer playtest's
/// server and clients), which would otherwise run on unseen. Answers when it had started, where that
/// is known. Every Studio shares one sign-in credential that Roblox replaces as Studio signs in and
/// refreshes it, so this waits out a sign-in under way and ends them holding Studio's own locks on
/// refreshing (see `procs::end_studios`): one ended mid change would sign every Studio out.
fn kill_studio(pid: u32) -> std::io::Result<Option<SystemTime>> {
    let started = studio_process::started(pid);
    studio_process::settle_sign_in(pid);
    studio_process::wake(pid); // so it ends at once
    procs::end_studios(pid, &studios_under(pid)).map(|()| started)
}

/// The Studios under `pid`, at any depth: a playtest's Studios are its children, and a multiplayer
/// test's clients are children of its server, one level further down.
fn studios_under(pid: u32) -> Vec<u32> {
    let mut found: Vec<u32> = Vec::new();
    let mut parents = vec![pid];
    while let Some(parent) = parents.pop() {
        for child in procs::children(parent) {
            if child != pid && !found.contains(&child) && procs::is_studio(child) {
                found.push(child);
                parents.push(child);
            }
        }
    }
    found
}

/// Note a crash at `now`; whether the server should start again, or has crashed too often lately.
fn restarts(crashes: &mut Vec<Instant>, now: Instant) -> bool {
    crashes.retain(|at| now.duration_since(*at) < CRASH_WINDOW);
    crashes.push(now);
    crashes.len() <= CRASH_RESTARTS
}

/// "3 files written, 1 removed", or what a pull would do.
fn pulled_files(pulled: &Pulled) -> String {
    let (written, removed) = (pulled.written.len(), pulled.removed.len());
    match (written + removed, pulled.preview) {
        (0, _) => "Studio and the files already match".into(),
        (_, true) => format!("Would write {written} and remove {removed}"),
        (_, false) => format!("{written} written, {removed} removed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_server::OutputBatch;

    #[cfg(windows)]
    #[test]
    fn a_client_is_the_one_process_that_started_when_it_says() {
        let at = |ms: u64| SystemTime::UNIX_EPOCH + Duration::from_millis(1_000_000 + ms);
        // Two clients a second apart; each says it started about 45 ms after Windows created it.
        let clients = [(4760, at(0)), (26272, at(1_009))];
        assert_eq!(started_at(&clients, at(42)), Some(4760));
        assert_eq!(started_at(&clients, at(1_054)), Some(26272));
        // Between them, or two clients started together: no guess.
        assert_eq!(started_at(&clients, at(500)), None);
        assert_eq!(started_at(&[(1, at(0)), (2, at(100))], at(50)), None);
    }

    #[test]
    fn a_saved_video_is_read_only_from_the_agents_folder_or_hangars_videos() {
        let (folder, videos, elsewhere) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for dir in [&folder, &videos, &elsewhere] {
            std::fs::write(dir.path().join("clip.mp4"), b"video").unwrap();
        }
        std::fs::write(folder.path().join("notes.txt"), b"text").unwrap();
        let read = |asked: &Path| saved_video(asked, folder.path(), videos.path());
        assert_eq!(read(Path::new("clip.mp4")), Ok(folder.path().join("clip.mp4")), "relative to the agent's folder");
        assert!(read(&videos.path().join("clip.mp4")).is_ok());
        assert!(read(&elsewhere.path().join("clip.mp4")).unwrap_err().contains("outside your folder"));
        let escape = Path::new("..").join(elsewhere.path().file_name().unwrap()).join("clip.mp4");
        assert!(read(&escape).unwrap_err().contains("outside your folder"));
        assert!(read(Path::new("notes.txt")).unwrap_err().contains("not an MP4"));
        assert!(read(Path::new("missing.mp4")).unwrap_err().starts_with("No video at"));
    }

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

    #[test]
    fn a_server_that_keeps_crashing_stays_down() {
        let (start, mut crashes) = (Instant::now(), Vec::new());
        let at = |seconds| start + Duration::from_secs(seconds);
        assert_eq!([0, 10, 20, 30].map(|s| restarts(&mut crashes, at(s))), [true, true, true, false]);
        assert!(restarts(&mut crashes, at(85)), "a minute after the first ones it may again");
    }

    #[test]
    fn rojo_on_another_server_is_not_connected_here() {
        let link = |state, port| RojoLink { state, port: Some(port), error: None, pending: None };
        assert_eq!(rojo_here(&link(RojoState::Connected, 34900), Some(34900)).state, Some(RojoState::Connected));
        assert_eq!(rojo_here(&link(RojoState::Confirming, 34872), Some(34900)).state, Some(RojoState::NotConnected));
    }

    #[test]
    fn rojos_state_says_what_the_user_should_do() {
        let notes = |state, port, error: Option<&str>| {
            rojo_notes(&RojoLink { state, port, error: error.map(String::from), pending: None }, Some(34900))
        };
        assert_eq!(notes(RojoState::Connected, Some(34900), None), (None, None));
        assert_eq!(notes(RojoState::Connecting, Some(34900), None), (None, None));
        assert!(notes(RojoState::Connected, Some(34872), None).1.unwrap().contains("port 34872 instead"));
        assert!(notes(RojoState::Confirming, Some(34900), None).1.unwrap().contains("accept its first sync"));
        assert!(notes(RojoState::Error, None, Some("no server")).0.unwrap().ends_with("no server"));
    }

    fn poll(place_id: u64, place_name: Option<&str>) -> Poll {
        serde_json::from_value(serde_json::json!({ "placeId": place_id, "placeName": place_name })).unwrap()
    }

    #[test]
    fn bridges_and_output_reach_the_place_or_lane_whose_place_they_report() {
        let dir = tempfile::tempdir().unwrap();
        let (place, lane_folder) = (dir.path().join("lobby"), dir.path().join("lane"));
        for folder in [&place, &lane_folder] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("default.project.json"), "{}").unwrap();
        }
        // The place keeps its chosen project file; a lane whose folder lacks it finds its own.
        std::fs::write(place.join("arena.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let arena = Some("arena.project.json");
        let lobby = engine.add_place("Lobby", &place, arena, Some((123456, 654321)), SyncMode::Rojo).unwrap();
        let lane = engine.add_lane("Lobby", "fix-door", &lane_folder, arena, SyncMode::Rojo).unwrap();
        assert_eq!(engine.lock().targets[&lobby].project_file, "arena.project.json");
        assert_eq!(engine.lock().targets[&lane].project_file, "default.project.json");
        let file = local_file("Lobby-fix-door", &lane_folder);

        assert_eq!(engine.route(1, &poll(0, Some(&file)), None).target, Some(lane.clone()));
        // A place file of the same name under a published ID, or another file, is not the lane's.
        assert_eq!(engine.route(2, &poll(0, Some("Other-00000000.rbxl")), None).target, None);
        assert_eq!(engine.route(3, &poll(123456, Some(&file)), None).target, Some(lobby.clone()));
        // The place's test place, while its own Studio opens the live one.
        assert_eq!(engine.route(4, &poll(777, None), None).target, None);
        engine.set_also(&lobby, Some(777)).unwrap();
        assert_eq!(engine.route(4, &poll(777, None), None).target, Some(lobby.clone()));
        // A Studio on a place no target has gets one of its own for the Studio tools.
        let baseplate = StudioPlace::Local { file: "Baseplate.rbxlx".into() };
        let picked = engine.add_studio("studio:Baseplate.rbxlx", baseplate, dir.path()).unwrap();
        assert_eq!(engine.route(5, &poll(0, Some("Baseplate.rbxlx")), None).target, Some(picked));

        let batch = |place_id: u64, place_name: Option<&str>| -> OutputBatch {
            serde_json::from_value(serde_json::json!({
                "placeId": place_id, "placeName": place_name, "context": "edit", "lines": [] }))
            .unwrap()
        };
        assert_eq!(engine.route_output(&batch(0, Some(&file)), None).target, Some(lane));
        assert_eq!(engine.route_output(&batch(123456, None), None).target, Some(lobby));
        assert_eq!(engine.route_output(&batch(0, Some("Other-00000000.rbxl")), None).target, None);
    }

    #[test]
    fn idle_close_takes_a_week_at_most() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("game.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let id = engine.add_place("Lobby", dir.path(), None, None, SyncMode::None).unwrap();
        assert!(engine.set_idle_close(&id, Some(0)).is_err());
        assert!(engine.set_idle_close(&id, Some(MAX_IDLE_CLOSE + 1)).is_err());
        engine.set_idle_close(&id, Some(30)).unwrap();
        assert_eq!(engine.status(&id).unwrap().idle_close, Some(30));
        assert_eq!(engine.lock().targets[&id].project_file, "game.project.json");
    }

    #[test]
    fn an_idle_close_that_failed_tries_again_once_something_changes() {
        let at = Instant::now();
        let kept = IdleClose::Kept { synced: Some(3), active: at };
        assert_eq!(kept.polled(Some(3), at), kept, "nothing changed");
        assert_eq!(kept.polled(Some(4), at), IdleClose::Waiting, "an edit was written");
        assert_eq!(kept.polled(Some(3), at + Duration::from_secs(1)), IdleClose::Waiting, "someone used it");
        assert_eq!(IdleClose::Closing.polled(Some(4), at), IdleClose::Closing, "one closing, or never tried again");
    }

    #[test]
    fn a_tool_mode_says_its_folder_is_missing_as_hangars_mode_does() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        for mode in [SyncMode::Rojo, SyncMode::Argon, SyncMode::Hangar] {
            let tool = mode != SyncMode::Hangar;
            let id = engine.add_place(&format!("Lobby {mode:?}"), &dir.path().join("gone"), None, None, mode).unwrap();
            let error = engine.serve(&id).unwrap_err();
            let plain = "the folder gone does not exist in";
            assert!(error.contains(plain) && error.contains("Create it or point the place"), "{error}");
            // Hangar hears nothing from a tool, so its barrier never claims a synced revision.
            let barrier = engine.barrier(&id).unwrap();
            assert_eq!(matches!(barrier, Barrier::Unverified(_)), tool, "{barrier:?}");
        }
    }

    #[test]
    fn a_preview_requires_the_original_file_bridge_and_process() {
        let preview = FilePreview { path: "build/Lobby.rbxlx".into(), bridge: 7, pid: 42 };
        let mut studio = OpenStudio { bridge: 7, place_id: 0, universe_id: 0, name: "Lobby.rbxlx".into(), syncs: None };
        assert!(preview.matches(&studio, Some(42)));
        assert!(!preview.matches(&studio, None));
        assert!(!preview.matches(&studio, Some(43)));
        studio.bridge = 8;
        assert!(!preview.matches(&studio, Some(42)));
        studio.bridge = 7;
        studio.place_id = 123456;
        assert!(!preview.matches(&studio, Some(42)));
        studio.place_id = 0;
        studio.name = "Other.rbxlx".into();
        assert!(!preview.matches(&studio, Some(42)));
    }

    #[test]
    fn picking_a_studio_does_not_own_a_built_file_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let engine = Engine::new(data.clone(), |_| {});
        let folder = data.join("places");
        std::fs::create_dir_all(&folder).unwrap();
        let paths = [folder.join("Lobby.rbxl"), folder.join("Lobby.rbxl.lock")];
        for path in &paths {
            std::fs::write(path, "keep").unwrap();
        }
        let place = StudioPlace::Local { file: "Lobby.rbxl".into() };
        engine.add_studio("studio:Lobby.rbxl", place, dir.path()).unwrap();
        engine.remove_place("studio:Lobby.rbxl").unwrap();
        for path in paths {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "keep");
        }
    }

    #[test]
    fn a_studio_that_syncs_no_place_is_told_when_it_leaves() {
        let dir = tempfile::tempdir().unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        let engine = Engine::new(dir.path().join("data"), move |event| {
            if matches!(event, Event::Studios) {
                let _ = told.send(());
            }
        });
        engine.forget_studio(std::process::id(), Exit::Closed);
        assert!(heard.try_recv().is_ok());
    }

    #[test]
    fn removing_a_place_whose_studio_hangar_cannot_close_still_forgets_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let id = engine.add_place("Lobby", dir.path(), None, Some((123456, 654321)), SyncMode::None).unwrap();
        // A process that is no Studio of Hangar's: closing it is refused.
        let opened = Opened { pid: Some(std::process::id()), hidden: false, ..Opened::default() };
        engine.lock().targets.get_mut(&id).unwrap().opened = Some(opened);
        assert!(engine.remove_place("Lobby").is_err());
        assert!(engine.targets().is_empty());
        let restored = engine.lock().restored.get(&id).map(|restored| restored.opened);
        assert_eq!(restored, Some(opened), "kept, so a later start can close it");
        engine.add_place("Lobby", dir.path(), None, Some((123456, 654321)), SyncMode::None).unwrap();
        assert!(engine.remove_place("Lobby").is_err(), "added again, it finds that Studio");
        assert!(engine.remove_place("Lobby").is_ok(), "one the engine does not have is already gone");
    }

    #[test]
    fn a_released_place_keeps_its_studio_for_when_it_is_added_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let id = engine.add_place("Lobby", dir.path(), None, None, SyncMode::None).unwrap();
        // This process stands in for its Studio: closing it would fail, so a close shows.
        let opened = Opened { pid: Some(std::process::id()), hidden: false, ..Opened::default() };
        engine.lock().targets.get_mut(&id).unwrap().opened = Some(opened);
        engine.release_place("Lobby");
        assert!(engine.targets().is_empty());
        engine.add_place("Lobby", dir.path(), None, Some((123456, 654321)), SyncMode::None).unwrap();
        assert_eq!(engine.lock().targets[&id].opened, Some(opened));
    }

    #[test]
    fn a_places_sync_survives_quitting_but_not_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let project = r#"{"name":"Lobby","tree":{"$className":"DataModel"}}"#;
        std::fs::write(dir.path().join("default.project.json"), project).unwrap();
        let data = dir.path().join("data");
        let engine = Engine::new(data.clone(), |_| {});
        let id = engine.add_place("Lobby", dir.path(), None, None, SyncMode::Hangar).unwrap();
        engine.serve(&id).unwrap();
        // The journal the server names while syncing stays reachable once it stops.
        let journal = engine.status(&id).unwrap().sync.journal.unwrap();
        assert_eq!(journal, journal_folder(&data, &id, dir.path()));
        std::fs::create_dir_all(&journal).unwrap();
        engine.shutdown(false);
        assert_eq!(Engine::new(data.clone(), |_| {}).syncing(), std::slice::from_ref(&id));

        let engine = Engine::new(data.clone(), |_| {});
        engine.add_place("Lobby", dir.path(), None, None, SyncMode::Hangar).unwrap();
        engine.stop(&id);
        assert_eq!(engine.status(&id).unwrap().sync.journal, Some(journal));
        assert!(Engine::new(data, |_| {}).syncing().is_empty());
    }

    #[test]
    fn only_a_hidden_lane_studio_rests_unless_every_hidden_one_may() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let place = engine.add_place("Lobby", dir.path(), None, Some((123456, 654321)), SyncMode::Hangar).unwrap();
        let lane = engine.add_lane("Lobby", "a1", dir.path(), None, SyncMode::Hangar).unwrap();
        let rojo = engine.add_lane("Lobby", "b2", dir.path(), None, SyncMode::Rojo).unwrap();
        let studios =
            [(Some(lane.clone()), true), (Some(lane), false), (Some(rojo), true), (Some(place), true), (None, true)];
        for (bridge, (target, hidden)) in (1..).zip(studios) {
            let (seen, closing) = (Instant::now(), IdleClose::Waiting);
            let pid = Some(bridge as u32);
            let studio =
                Bridge { context: Context::Edit, pid, target, seen, active: seen, hidden, synced: None, closing };
            engine.lock().bridges.insert(bridge, studio);
        }
        let resting = || (1..=5).filter_map(|bridge| engine.lock().rests(bridge)).collect::<Vec<_>>();
        assert_eq!(resting(), [1], "not a shown lane, a Rojo lane, a published place or a Studio of no place");
        engine.set_rest_all(true);
        assert_eq!(resting(), [1, 4, 5], "a shown one and one Rojo syncs still never do");
    }

    #[test]
    fn a_lane_studio_no_bridge_answers_for_closes_only_when_nothing_was_done_there() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path().join("data"), |_| {});
        let (id, pid) = (TargetId::lane("Lobby", "a1"), std::process::id());
        let hidden = |restored| Some(Opened { pid: Some(pid), hidden: true, restored, ..Opened::default() });
        assert_eq!(engine.bridge_of(&id, pid, hidden(false)), (None, Silent::Unused), "hidden, never reported");
        assert_eq!(engine.bridge_of(&id, pid, hidden(true)).1, Silent::Unheard, "open before Hangar restarted");
        let shown = Some(Opened { pid: Some(pid), hidden: false, ..Opened::default() });
        assert_eq!(engine.bridge_of(&id, pid, shown).1, Silent::Unheard, "the user may have worked in it");
        let save = |mode: &SyncMode, silent| {
            engine.save_studio_only(mode, None, silent, dir.path(), Unwritten::Refuse).map(|saved| saved.said)
        };
        assert_eq!(save(&SyncMode::Hangar, Silent::Unused), Ok(None));
        assert_eq!(save(&SyncMode::Hangar, Silent::Unheard), Err(UNHEARD.into()), "it stays open");
        assert_eq!(save(&SyncMode::Rojo, Silent::Unheard), Err(UNHEARD.into()), "a Rojo lane tells as well");
        let custom = SyncMode::Custom { command: "sync {project}".into() };
        assert_eq!(save(&custom, Silent::Unheard), Err(UNHEARD.into()), "nor does one a custom command syncs");
    }

    #[test]
    fn a_places_own_studio_saves_first_only_where_hangar_can_tell_else_studio_asks() {
        let (place, lane) = (TargetId::place("Lobby"), TargetId::lane("Lobby", "a1"));
        let local = StudioPlace::Local { file: "Lobby.rbxl".into() };
        let published = StudioPlace::Published { place_id: 123456, universe_id: 1 };
        let custom = SyncMode::Custom { command: "sync {project}".into() };
        for mode in [SyncMode::Hangar, SyncMode::Rojo, SyncMode::Argon, SyncMode::None] {
            assert_eq!(Ending::of(&place, &local, &mode), Ending::Saved, "a file Hangar built, read as {mode:?}");
        }
        assert_eq!(Ending::of(&place, &published, &SyncMode::Hangar), Ending::Asked, "only Studio saves it");
        assert_eq!(Ending::of(&place, &local, &custom), Ending::Asked, "Hangar cannot read a command's files");
        assert_eq!(Ending::of(&lane, &published, &custom), Ending::Saved, "a lane saves or says why");
    }

    #[test]
    fn a_lanes_journal_outlives_it_and_its_close_names_a_deleted_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        let data = dir.path().join("data");
        let engine = Engine::new(data.clone(), |_| {});
        let id = engine.add_lane("Lobby", "fix-door", dir.path(), None, SyncMode::None).unwrap();
        let journal = journal_folder(&data, &id, dir.path());
        let entry = |name: &str, line: &str| {
            std::fs::create_dir_all(journal.join(name)).unwrap();
            std::fs::write(journal.join(name).join("changes.txt"), line).unwrap();
        };
        entry("20261130-142501-123", "wrote src/Door.luau\n");
        assert_eq!(engine.kept_journal(&id), None, "only an overwritten file, which the working copy still has");
        entry("20261130-142502-123", "deleted src/Main.server.luau\n");
        // Finish the real cleanup before simulating a different date and storage limit.
        let finish_sweep = || {
            let worker = engine.lock().sweep.take();
            if let Some(worker) = worker {
                worker.join().unwrap();
            }
        };
        let said = engine.remove_lane("Lobby", "fix-door").unwrap().expect("where the journal is");
        finish_sweep();
        assert!(said.contains(&journal.display().to_string()), "{said}");
        assert!(journal.join("20261130-142502-123").is_dir(), "the only copy of the deleted file stays");
        // Gone with its lane, the journal goes once untouched for KEPT_DAYS, or the oldest first past
        // the budget; never while a lane holds it, even one that took it up after the sweep looked.
        let clean = |held: &HashSet<PathBuf>, now, budget| sweep(&engine.state, &data, held, now, budget);
        let month = SystemTime::now() + Duration::from_secs((KEPT_DAYS + 1) * 24 * 60 * 60);
        engine.add_lane("Lobby", "fix-door", dir.path(), None, SyncMode::None).unwrap();
        clean(&HashSet::new(), month, 0);
        assert!(journal.join("20261130-142502-123").is_dir(), "the lane is back");
        let other = data.join("backups").join("Lobby-other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("1.rbxm"), [0; 10]).unwrap();
        clean(&HashSet::new(), SystemTime::now(), 10);
        assert!(other.is_dir(), "the reclaimed journal cannot displace an unrelated backup");
        engine.remove_lane("Lobby", "fix-door").unwrap();
        finish_sweep();
        clean(&HashSet::from([journal.clone(), other.clone()]), month, 0);
        clean(&HashSet::new(), SystemTime::now(), u64::MAX);
        assert!(journal.is_dir() && other.is_dir(), "held, or recent and within the budget");
        assert!(hangar_sync::backup_size(&journal) > 10, "the nested journal files exceed the test budget");
        clean(&HashSet::from([other.clone()]), SystemTime::now(), 10);
        assert!(!journal.exists() && other.is_dir(), "past the budget");
        clean(&HashSet::new(), month, u64::MAX);
        assert!(!other.exists(), "untouched for KEPT_DAYS");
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

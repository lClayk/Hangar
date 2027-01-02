//! The server: Hangar Sync for targets (a project folder each), and the bridges reporting from the
//! Studios that sync them. Every method can be called from any thread; changes reach the host
//! through `Host::emit`, never while a lock is held.
//!
//! A target that syncs holds a `hangar_sync::Tree` and a watcher, and sends each change as a patch
//! to every Studio of the target through the bridge's poll (see docs/sync.md). With two-way sync on
//! (the default), edits made in its Studios come back through POST /changes and are written to the
//! files (`studio_changes`), journaled in the data folder. A target without a project file never
//! syncs: its Studios still run Luau, playtests and Output.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use hangar_control::{FilesSynced, LuauContext, ReadOutput, Render, Rendered, RunLuau};
pub use hangar_core::discover::project_file;
pub use hangar_core::{Divergence, DivergenceKind, Keep, StudioWrite};
use hangar_core::{OpenStudio, Selected, StudioSync, SyncMode, SyncState, SyncStatus};
use hangar_sync::{
    Added, Change, Dialect, FileAction, Format, ImportRoot, Patch, SetRef, StudioState, Tree, Watcher, WriteBack,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::bridge::{
    self, BridgePort, Changes, Context, Diverged, Level, OutputBatch, Poll, Removed, Reported, RojoLink, Selection,
    SyncTool,
};
use crate::link::{Held, KEPT, Late, Link, Report};
use crate::noise;
use crate::sourcemap::WatchedTree;

/// Log lines kept per target, and shown in its status.
const LOG_CAP: usize = 2000;
const LOG_SHOWN: usize = 4;
/// Output lines kept per target, and characters kept per line.
const OUTPUT_CAP: usize = 2000;
const OUTPUT_TEXT: usize = 2000;
/// Warnings and errors kept per target once newer lines push them out of the OUTPUT_CAP.
const PROBLEMS_CAP: usize = 500;
/// Output lines one read answers by default, and at most.
const OUTPUT_READ: u32 = 200;
const OUTPUT_READ_MAX: u32 = 500;
/// A bridge polls again as soon as its poll is answered; one silent this long, with no poll held and
/// no command running, has unloaded with its Studio.
pub const BRIDGE_TTL: Duration = Duration::from_secs(15);
/// BRIDGE_TTL for a bridge whose Studio is likely frozen rather than gone (see `Bridge::ttl`): one
/// applying a hydrate or a patch, starting a playtest or running a heavy script, which takes a while
/// in a large place. It polls once done.
const FROZEN_TTL: Duration = Duration::from_secs(120);
/// How long a bridge's poll waits for a command or a sync before the bridge reports again. Commands
/// and syncs end a held poll at once, and so does the bridge when what it reports changes (POST
/// /wake, WAKE_BRIDGE), so the hold only bounds how often an idle Studio and the host wake. Well
/// below the two minutes after which Studio's HttpService is reported to give up on a request; one
/// that gives up sooner costs a retry, never a command (see `Link::hold`).
const BRIDGE_HOLD: Duration = Duration::from_secs(50);
/// How long after the last thing asked of an Edit Studio it may rest (see `Host::rest`), and after
/// Luau ran there, which may have left something running.
#[cfg(not(test))]
const REST_AFTER: Duration = Duration::from_secs(30);
#[cfg(test)]
const REST_AFTER: Duration = Duration::from_millis(100);
const REST_AFTER_LUAU: Duration = Duration::from_secs(300);
/// The hold for a bridge before WAKE_BRIDGE, which reports a change only with its next poll.
const SHORT_HOLD: Duration = Duration::from_secs(5);
/// How long Studio tools may run: as long as agent Luau by default (a call to it may name its own).
const LUAU_TIMEOUT: Duration = Duration::from_secs(hangar_control::LUAU_SECONDS);
/// How long other bridge commands may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// How much longer Use files may take for each MB of models it hands Studio.
const RESOLVE_PER_MEGABYTE: Duration = Duration::from_secs(2);
/// Keep Studio serializes instances one at a time. All Studios in a control call share
/// its two minutes. Leave room for the reply and never start a command too late to finish.
fn keep_studio_timeout(count: usize, elapsed: Duration) -> Option<Duration> {
    let remaining = Duration::from_secs(105).saturating_sub(elapsed);
    let wanted = COMMAND_TIMEOUT + Duration::from_secs(count.div_ceil(2) as u64);
    (remaining >= COMMAND_TIMEOUT).then(|| remaining.min(wanted))
}
/// How long a new playtest's server has to report; a multiplayer one starts a Studio of its own.
const PLAYTEST_TIMEOUT: Duration = Duration::from_secs(75);
/// How long Studio has to leave a playtest once told to: a large place takes a while to be back in
/// Edit mode.
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest unpublished place name kept from a bridge; Hangar's place files are much shorter.
pub const MAX_PLACE_NAME: usize = 255;
/// The most selected instances kept from a bridge.
const MAX_SELECTED: usize = 50;
/// Patches kept per target for Studios catching up; one further behind matches the tree again.
const PATCHES_KEPT: usize = 256;
/// And the most bytes of models and sources they hold together (the newest is always kept): a big
/// model file added again and again must not keep a copy per revision.
const PATCH_BYTES: usize = 64 * 1024 * 1024;
/// How long the sync barrier waits for every Studio to apply the latest change.
pub const SYNC_TIMEOUT: Duration = Duration::from_secs(10);
/// The first bridge version that applies Hangar sync.
pub const SYNC_BRIDGE: u32 = 4;
/// The first bridge version that sends Studio's edits back (two-way sync).
pub const WRITEBACK_BRIDGE: u32 = 5;
/// The first bridge version that passes on commands to HangarRojo, captures and restores.
const ROJO_BRIDGE: u32 = 15;
/// The first bridge version known to answer every hydrate with `hydrated` or `syncError`.
const HYDRATED_BRIDGE: u32 = 15;
/// How long Rojo may take to do what it was asked, such as its first sync.
const ROJO_TIMEOUT: Duration = Duration::from_secs(45);
/// The first bridge version that syncs into a playtest's server, imports, selects and renders.
pub const PLAYTEST_BRIDGE: u32 = 6;
/// The first bridge version with the connect widget: after a hydrate that finds Studio and the
/// files apart, its Studio waits for the user to pick a side before anything syncs.
pub const CHOOSE_BRIDGE: u32 = 7;
/// The first bridge version with Hangar MCP's Studio tools (Tools.luau), and whose Luau sends its
/// edits back before answering, so a reply can say which files they wrote.
pub const TOOLS_BRIDGE: u32 = 8;
/// The first bridge that sets a service's properties from files (`properties` in a patch); an
/// older one skips them, so its Studio is shown as needing the update.
pub const PROPERTIES_BRIDGE: u32 = 11;
/// The first bridge that sets a service's attributes and tags from files (`attributes` in a patch).
pub const SERVICE_ATTRIBUTES_BRIDGE: u32 = 12;
/// The first bridge that adds a service new to the project (`service` in a patch's `added`).
pub const NEW_SERVICE_BRIDGE: u32 = 20;
/// The first bridge that takes only the files' properties onto an instance they share with the
/// place (`keys` in a patch); an older one would copy the whole model over it, so it never gets
/// those updates.
const SHARED_BRIDGE: u32 = 21;
/// The first bridge that says what lives only in its Studio (see `Server::studio_only`). Every
/// build of it answers, so a lane open across a Hangar update still saves and closes.
const UNSAVED_BRIDGE: u32 = 21;
/// How long an export or a render may take in Studio.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a MicroProfiler capture may take: up to 30 s recorded, 25 s read, then posted.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long saving what lives only in a Studio may take: a large Terrain goes in several tiles.
const UNSAVED_TIMEOUT: Duration = Duration::from_secs(120);
/// The first bridge that runs Luau, Studio tools and renders in a playtest's client, Luau among the
/// game's scripts, and the tools added with it (see `tool_bridge`); its insert strips scripts.
pub const CLIENT_BRIDGE: u32 = 18;
/// The first bridge whose every render captures anew; an older one hands back its first capture.
pub const RENDER_BRIDGE: u32 = 19;
/// The first bridge whose multiplayer playtest clients render their own view (StudioCaptureService).
const CAPTURE_BRIDGE: u32 = 21;
/// The first bridge that frames a render's instance from an `angle`, adds to or removes from the
/// selection (`mode`) and generates custom parts (`groups`); an older one ignores each.
const ANGLE_BRIDGE: u32 = 23;
/// The first bridge whose MicroProfiler records across calls (`record`), for up to 30 s, and
/// describes the slowest frames, and whose input acts on a GUI element by `path`.
const SPIKES_BRIDGE: u32 = 24;
/// How many of a Studio's differences from the files its widget lists beside the first-connect
/// choice, after their counts.
const PENDING_EXAMPLES: usize = 6;
/// The first bridge with MicroProfiler captures (the `microprofiler` tool) and render storyboards
/// (`seconds`); an older one would call the tool unknown and take one image.
pub const PROFILER_BRIDGE: u32 = 21;
/// A storyboard: its frames by default and at most, its longest span, and its whole width by
/// default and at most (each frame is as wide as its column).
const STORYBOARD_FRAMES: u32 = 9;
const MAX_STORYBOARD_FRAMES: u32 = 16;
const MAX_STORYBOARD_SECONDS: f64 = 30.0;
const STORYBOARD_WIDTH: u32 = 1200;
const MAX_STORYBOARD_WIDTH: u32 = 1600;
/// The first bridge whose batches take loads, whose set clears properties (`clear`), and whose
/// search takes `tag` and `attribute`; an older one would ignore them and answer as if it had not.
/// Also the first whose changes refuse a name several siblings share (see `tool_bridge`).
pub const LOAD_OPS_BRIDGE: u32 = 20;
/// The first bridge that reads a hydrate's states as Hangar writes them now (key sets with default
/// runs, each key compared alone, attributes and tags sorted) and compares its references; an older
/// one gets a hydrate without either (see `stateless`). Also the first that honors write's `expect`
/// (see `tool_bridge`), and whose resolve sets references and fails when Studio's side was not
/// written. Bridges 20 shipped before and after the hydrate changed, so one cannot tell them apart.
pub const STATE_BRIDGE: u32 = 21;
/// Every build of this version can end its own held poll (POST /wake). Only late builds
/// of 21 could, so keep the shorter hold for 21 after updating the bundled bridge.
const WAKE_BRIDGE: u32 = 22;
/// How long generating a model may take; Roblox takes up to two minutes.
const GENERATE_TIMEOUT: Duration = Duration::from_secs(170);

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

impl Playtest {
    /// The playtest an agent's player count asks for: 0 the server only, 1 solo, 2 to 8 multiplayer.
    pub fn with_players(players: u8) -> Result<Playtest, String> {
        match players {
            0 => Ok(Playtest::Run),
            1 => Ok(Playtest::Play),
            2..=8 => Ok(Playtest::Multiplayer(players)),
            _ => Err("players takes 0 (the server only) to 8.".into()),
        }
    }

    /// Its players, as `with_players` takes them.
    pub fn players(self) -> u8 {
        match self {
            Playtest::Run => 0,
            Playtest::Play => 1,
            Playtest::Multiplayer(players) => players,
        }
    }
}

/// What the server knows of one target. The app adds its sync mode, Studio window and tool server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The Rojo project folder.
    pub folder: PathBuf,
    /// Its Hangar sync, with each Studio and the revision it applied; Off while it does not sync.
    pub sync: SyncStatus,
    pub playtest: Option<Playtest>,
    /// The version of the bridge loaded in its Studio, once it reports.
    pub bridge: Option<u32>,
    /// Two-way sync: edits made in its Studio are written to its files. On by default.
    pub writeback: bool,
    /// Protected: file changes never reach its Studio (a live place); Studio's edits still come
    /// back. Divergences there can only keep Studio.
    pub protected: bool,
    /// File changes also reach the server of a playtest running in its Studio.
    pub playtest_sync: bool,
    /// The bridge of its Edit-mode Studio that syncs (not locked out in Team Create), if one reports.
    pub edit_bridge: Option<u64>,
    /// Where Rojo stands in that Studio, when its plugin has HangarRojo.
    pub rojo: Option<RojoLink>,
    /// Another tool that lately wrote to that Studio.
    pub other_sync: Option<SyncTool>,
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
    /// When the server received it.
    pub at: SystemTime,
    pub level: Level,
    pub context: Context,
    pub text: String,
    /// The Studio process whose Edit or playtest DataModel printed it (see `Route::studio`).
    #[serde(skip)]
    pub studio: Option<u32>,
    /// Another Studio plugin printed it, not the game or Hangar (see `noise::other_plugins`).
    pub plugin: bool,
}

impl OutputLine {
    /// The line as the control API carries it.
    pub fn into_control(self) -> hangar_control::OutputLine {
        let context = match self.context {
            Context::Edit => LuauContext::Edit,
            Context::Server => LuauContext::Server,
            Context::Client => LuauContext::Client,
        };
        hangar_control::OutputLine { seq: self.seq, level: self.level, context, text: self.text, plugin: self.plugin }
    }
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
        /// Set on the first line logged for a batch of edits made in a Studio: what was written
        /// and what was not.
        wrote: Option<StudioWrite>,
    },
    Output {
        target: TargetId,
        line: OutputLine,
    },
    /// An Edit-mode Studio started or stopped reporting for a target; `place` is its place's name.
    Studio {
        target: TargetId,
        place: String,
        connected: bool,
    },
    /// Which Studios are open changed, whether a target's or not (see `Server::studios`): a host's
    /// `bridges_changed` sends it (the app's).
    Studios,
    /// A short message for the user, such as a crashed server or an idle Studio closed.
    Notice(String),
    /// An update of the bridge plugin that waited for every Studio to close went in (what the
    /// install said) or failed (why).
    BridgeUpdated(Result<String, String>),
    /// A synced script's Luau file for the app to open in the user's editor: a host's
    /// `open_script` sends it (the app's).
    OpenScript(PathBuf),
}

/// Instances read from a Studio for a pull.
#[derive(Debug, Default, Deserialize)]
pub struct Capture {
    /// What `model`'s root instances are, in order.
    #[serde(default)]
    pub entries: Vec<CaptureEntry>,
    /// The roots Studio does not have.
    #[serde(default)]
    pub missing: Vec<String>,
    /// `model` as Studio sent it.
    #[serde(default)]
    data: String,
    /// The instances, as a binary model; empty for none.
    #[serde(skip)]
    pub model: Vec<u8>,
}

/// A run of root instances in a capture: the one at `path`, or with `children` the children of the
/// service there.
#[derive(Debug, Clone, Deserialize)]
pub struct CaptureEntry {
    pub path: Vec<String>,
    pub count: usize,
    #[serde(default)]
    pub children: bool,
}

/// What lives only in a Studio, which no file holds (see `Server::studio_only`).
#[derive(Debug)]
pub enum StudioOnly {
    /// The Studio has no record of what it opened Hangar's build with (a published place, or a reloaded
    /// bridge that lost it), so it cannot tell.
    Unknown,
    Known(Unsaved),
    /// Asked again with the stamp of an earlier capture (see `Unsaved::stamp`): no edit since.
    Unchanged,
}

/// What lives only in a Studio that can tell (see `StudioOnly`).
#[derive(Debug, Default)]
pub struct Unsaved {
    /// Each parent's Studio-only children; empty when none live only there.
    pub models: Vec<UnsavedModel>,
    /// Its Terrain as TerrainRegion models, one per tile of it, when its voxels changed in Studio (no
    /// file holds them); empty otherwise.
    pub terrain: Vec<Vec<u8>>,
    /// Its Terrain changed to no cells at all, which no TerrainRegion holds.
    pub cleared: bool,
    /// What its models refer to outside themselves, when that was asked for (see `Server::look`).
    pub references: Vec<Reference>,
    /// Its place file was built over the published place (a published lane), whose own instances
    /// were there when it opened, so they cannot be saved as models.
    pub published: bool,
    /// The first edit Studio made since it opened that nothing accounts for: no file holds it (two-way
    /// sync wrote it, or Hangar wrote that from the files since) and no model saves it. None when
    /// every edit is accounted for.
    pub edited: Option<Edited>,
    /// What its bridge, an older build, cannot check, so closing goes without it; None for this build.
    pub unchecked: Option<Unchecked>,
    /// How many edits the Studio had made when this capture began, to ask again with just before it
    /// ends (see `Server::studio_only`); None from an older build of bridge 21, which cannot say.
    pub stamp: Option<u64>,
}

/// A reference no model holds, as it leads out of its own: the property `property` of the instance at
/// `from` is the one at `to`, each a path as the Studio tools write it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Reference {
    pub from: String,
    pub property: String,
    pub to: String,
}

/// What an older build of bridge 21 cannot check as its lane closes (see `Unsaved::unchecked`): it
/// never reported edits two-way sync did not write, and the oldest none to services' own properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unchecked {
    Unwritten,
    UnwrittenAndServices,
}

/// An edit a lane's Studio made that nothing accounts for (see `Unsaved::edited`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edited {
    /// In a published lane, the first edit Studio saw to the place's own instances, as
    /// "<instance> (<property>)".
    First(String),
    /// Its bridge was updated with the lane open, and has not seen every edit since the Studio
    /// opened, so it cannot tell.
    Untracked,
    /// In a published lane, its bridge is an older build that did not watch the place's own
    /// instances from the start, so it cannot tell.
    Older,
    /// An edit to a synced instance that the files do not hold, as "<instance> (<kind>)", and why
    /// two-way sync did not write it.
    Unwritten(String, NotWritten),
    /// A service property or attribute that Studio changed, as "<service> (<property>)" or
    /// "<service> (attribute <name>)", that the files do not hold: closing compares a service's
    /// state instead of tracking its edits (Studio cannot copy a service), so it counts as written
    /// only once the files hold it, through two-way sync (bridge 25) or Hangar's write from them.
    Service(String),
}

/// Why two-way sync did not write an edit (see `Edited::Unwritten`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotWritten {
    /// Hangar refused it; the place's log says why.
    Refused,
    /// Two-way sync was off when Studio made it, so it was never sent. Turning it on sends it.
    Unsent,
    /// Hangar never answered the batch it went in, or one before it that it waited behind, so it
    /// may not have been written.
    Unanswered,
}

/// The children that live only in a Studio under one parent, as one binary model.
#[derive(Debug, Deserialize)]
pub struct UnsavedModel {
    /// The parent's path, as the Studio tools name it.
    pub parent: String,
    pub count: u64,
    /// How many Cameras are right under the parent, for Workspace's: with one, a Camera here is the one
    /// Studio makes by itself.
    #[serde(default, skip_deserializing)]
    pub cameras: usize,
    /// `model` as Studio sent it.
    #[serde(default)]
    data: String,
    #[serde(skip)]
    pub model: Vec<u8>,
}

/// A bridge port connection: the client's port and the server's.
pub type Connection = (u16, u16);

/// Where a bridge's poll belongs, as the host decides it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    pub target: Option<TargetId>,
    /// Its Studio process, when the host knows it.
    pub pid: Option<u32>,
    /// The process of the Edit Studio its DataModel belongs to, when the host knows it: its own in
    /// Edit mode, the one running the playtest for a playtest's server or client (a multiplayer one
    /// runs in processes of its own). Calls aimed at an Edit Studio find its playtest by it.
    pub studio: Option<u32>,
    /// The host opened this Studio on the place file `build_for_studio` made, so a new bridge here
    /// starts at that file's revision instead of matching the tree, and has what no sync reaches.
    pub opened: bool,
}

/// A Rojo server a Studio's Rojo plugin connects to, when it has HangarRojo. Never sent to a
/// protected target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RojoOffer {
    /// Names one run of the server, so a restarted one is connected to again.
    pub id: String,
    pub port: u16,
    /// Accept the first sync without asking in Studio: the place was built from the same files.
    pub accept: bool,
}

/// What embeds the server: the Hangar app, or hangar-sync serve. Its methods are called outside the
/// server's lock, so they may call back into the server.
pub trait Host: Send + Sync + 'static {
    /// Shown in the bridge's widget: "Hangar", or "hangar-sync 0.1.0".
    fn name(&self) -> String;
    /// How the widget names a target.
    fn label(&self, target: &TargetId) -> String {
        target.to_string()
    }
    fn emit(&self, event: Event);
    /// The target a bridge's poll comes from. Called for every poll.
    fn route(&self, bridge: u64, poll: &Poll, connection: Option<Connection>) -> Route;
    /// The host's Rojo server to connect the Rojo in an Edit-mode bridge's Studio to. Asked for each
    /// answer.
    fn rojo_offer(&self, _bridge: u64) -> Option<RojoOffer> {
        None
    }
    /// Keep copies of what Rojo is removing from an Edit-mode bridge's Studio.
    fn rojo_removed(&self, _bridge: u64, _removed: Removed) {}
    /// Where a batch of Output belongs: its `target` (None drops it) and `studio`.
    fn route_output(&self, batch: &OutputBatch, connection: Option<Connection>) -> Route;
    /// Whether a bridge's token is one this host put in a place file it opened (once each).
    fn activate(&self, _token: &str) -> bool {
        false
    }
    /// Whether every Edit Studio connects here on its own as it loads, for the Studio tools (the
    /// app); its place syncs only when a target syncs it. No: a Studio connects from its widget.
    fn connects_studios(&self) -> bool {
        false
    }
    /// Whether the playtest asking keeps the user's cursor, so its client keeps the mouse free (as
    /// in a hidden Studio). Asked for each answer to its server's poll (WAKE_BRIDGE), and every few
    /// seconds by older bridges (GET /keep-cursor); call `Server::recheck_keep_cursor` when it may
    /// have changed.
    fn keep_cursor(&self, _connection: Option<Connection>) -> bool {
        false
    }
    /// Whether a playtest an Edit-mode bridge's Studio starts now keeps the user's cursor; its
    /// answers say so, and the bridge starts a solo playtest already keeping it. Asked for each poll
    /// and answer; call `Server::recheck_keep_cursor` when it may have changed.
    fn bridge_keeps_cursor(&self, _bridge: u64) -> bool {
        false
    }
    /// Have the Studio of an Edit-mode bridge, which has nothing to do, rest until what this answers
    /// is dropped, just before the bridge hears anything. None where it goes on as it is.
    fn rest(&self, _bridge: u64) -> Option<Box<dyn Send>> {
        None
    }
    /// Whether an Edit Studio that syncs a project setting `placeId` or `gameId` takes them as its own
    /// (game:SetPlaceId, SetUniverseId), as `rojo serve` gives them, so DataStores and other services
    /// answer there as in that experience. `hangar-sync serve`, whose user wrote them; never the app,
    /// whose lanes would then reach a live game's data.
    fn sets_place_ids(&self) -> bool {
        false
    }
    /// Open `file`, the Luau file of a synced script the user opened in Studio, in their editor, as
    /// their setting allows. True when it does, so the bridge closes Studio's own editor for it.
    fn open_script(&self, _file: &Path) -> bool {
        false
    }
    /// A bridge connected, or some left: one timed out or disconnected, a playtest ended, or a Studio
    /// process closed. Called on the thread that saw it, without the server's lock held.
    fn bridges_changed(&self) {}
}

impl WatchedTree {
    /// Let a file written right before now reach the tree (see `Watcher::settle`). Never with the
    /// server's lock.
    fn settle(&self) {
        if let Some(watcher) = self.watcher.get() {
            watcher.settle();
        }
    }
}

struct Target {
    folder: PathBuf,
    /// Invalidates a slow project load on stop, including removal and reuse of the same id.
    generation: Arc<()>,
    /// None: a Studio-only target, which never syncs.
    project_file: Option<String>,
    /// While it syncs.
    hangar: Option<Arc<WatchedTree>>,
    /// The tree's revision, the patches that led to it (newest last), and the files it could not
    /// load.
    revision: u64,
    patches: VecDeque<Queued>,
    patch_bytes: usize,
    /// If the last evicted patches all came from one Studio, that Studio and the first
    /// revision of its uninterrupted run. A protected Studio never gets its own patches back.
    evicted_writes: Option<(u64, u64)>,
    file_errors: Vec<String>,
    /// The tree's place rules, as of its last refresh: which Studios may sync it.
    places: hangar_sync::PlaceRules,
    /// What the files set that scripts can neither read nor set (see `Tree::unscriptable`), as of
    /// the tree's last refresh.
    unscriptable: Vec<String>,
    /// Two-way sync: write edits made in its Studios to its files.
    writeback: bool,
    /// Never send file changes to its Studios (see `Status::protected`).
    protected: bool,
    /// Send file changes to the server of a playtest in its Studio too.
    playtest_sync: bool,
    /// The revision of the place file built for the Studio the host is opening; that Studio's first
    /// poll takes it, so it starts at that revision without a hydrate.
    fresh: Option<u64>,
    logs: VecDeque<LogLine>,
    log_seq: u64,
    output: VecDeque<OutputLine>,
    /// Warnings and errors pushed out of `output`, all older than what it holds.
    problems: VecDeque<OutputLine>,
}

impl Target {
    fn new(folder: PathBuf, project_file: Option<String>) -> Target {
        Target {
            folder,
            generation: Arc::new(()),
            project_file,
            hangar: None,
            revision: 0,
            patches: VecDeque::new(),
            patch_bytes: 0,
            evicted_writes: None,
            file_errors: Vec::new(),
            places: hangar_sync::PlaceRules::default(),
            unscriptable: Vec::new(),
            writeback: true,
            protected: false,
            playtest_sync: false,
            fresh: None,
            logs: VecDeque::new(),
            log_seq: 0,
            output: VecDeque::new(),
            problems: VecDeque::new(),
        }
    }

    /// Keep a patch for Studios catching up, dropping the oldest past PATCHES_KEPT or PATCH_BYTES.
    fn queue(&mut self, queued: Queued) {
        self.patch_bytes += queued.size;
        self.patches.push_back(queued);
        while self.patches.len() > PATCHES_KEPT || (self.patch_bytes > PATCH_BYTES && self.patches.len() > 1) {
            let old = self.patches.pop_front().expect("over budget");
            self.patch_bytes -= old.size;
            if old.origin != self.evicted_writes.map(|(writer, _)| writer) {
                self.evicted_writes = old.origin.map(|writer| (writer, old.revision));
            }
        }
    }

    fn clear_patches(&mut self) {
        self.patches.clear();
        self.patch_bytes = 0;
        self.evicted_writes = None;
    }

    /// Can we still check every change since `at` that this Studio didn't make itself?
    fn covers(&self, bridge: u64, at: u64) -> bool {
        let next = at.saturating_add(1);
        self.patches.front().is_none_or(|first| first.revision <= next)
            || self.evicted_writes.is_some_and(|(writer, first)| writer == bridge && first <= next)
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
    /// The bytes of models and sources it carries, for PATCH_BYTES.
    size: usize,
}

impl Queued {
    fn new(patch: &Patch, origin: Option<u64>) -> Queued {
        let touched = patch.updated.iter().map(|u| u.id.clone()).chain(patch.removed.iter().cloned()).collect();
        let updated = patch.updated.iter().map(|u| {
            let source = u.source.as_ref().map_or(0, String::len);
            source + u.model.as_ref().map_or(0, Vec::len) + u.attributes.as_ref().map_or(0, Vec::len)
        });
        let size = patch.added.iter().map(Added::size).chain(updated).sum();
        Queued { revision: patch.revision, patch: patch.to_json(), origin, touched, size }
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
    /// When it first reported for its current target.
    since: Instant,
    /// Its Studio process, as the host found it.
    pid: Option<u32>,
    /// The Edit Studio's process its DataModel belongs to (see `Route::studio`).
    studio: Option<u32>,
    target: Option<TargetId>,
    sync: Applied,
    /// Where its last hydrate found Studio and files apart, until resolved.
    diverged: Vec<Divergence>,
    /// Its place: PlaceId, GameId, and name (a place file's for an unpublished place).
    place: (u64, u64, String),
    /// Team Create: the user whose Studio holds the sync lock, when it is not this one.
    locked_by: Option<String>,
    /// Why its target's place rules keep it from syncing (`servePlaceIds`, `blockedPlaceIds`): it
    /// still takes tools, but is not one of the target's Studios.
    place_refused: Option<String>,
    /// What is selected in its Studio, as last reported.
    selection: Vec<Selected>,
    /// The host opened its Studio on Hangar's build of the files (see `Route::opened`), so it has
    /// every property they set, those no sync reaches too (see `kept_note`).
    built: bool,
    /// Until when its Studio may still be at work on what it was last asked, so it does not rest,
    /// and how long that is once the command it was last handed ends.
    awake: Instant,
    quiet: Duration,
    /// A new bridge of its Studio process and mode came (a reloaded plugin): that Studio is not
    /// frozen applying, so it gets no longer than an idle bridge (see `ttl`).
    outpaced: bool,
}

impl Bridge {
    /// Whether it applies Hangar sync: an Edit-mode bridge new enough, not locked out by another
    /// Studio in Team Create nor by the project's place rules.
    fn syncs(&self) -> bool {
        self.context == Context::Edit
            && self.status.bridge.is_some_and(|v| v >= SYNC_BRIDGE)
            && self.locked_by.is_none()
            && self.place_refused.is_none()
    }

    /// Whether it takes file changes for `target`: an Edit-mode bridge that syncs, or a playtest
    /// server's new enough bridge when the target has playtest sync on and its place rules allow.
    fn takes_sync(&self, target: &Target) -> bool {
        self.syncs()
            || (self.context == Context::Server
                && target.playtest_sync
                && self.place_refused.is_none()
                && self.status.bridge.is_some_and(|v| v >= PLAYTEST_BRIDGE))
    }

    /// Whether it sends its Studio's edits back: an Edit-mode bridge new enough.
    fn writes(&self) -> bool {
        self.syncs() && self.status.bridge.is_some_and(|v| v >= WRITEBACK_BRIDGE)
    }

    /// Why its Studio takes no file changes at all while it still takes tools: another Studio holds
    /// Team Create's sync lock, or the project's place rules refuse its place.
    fn excluded(&self) -> Option<String> {
        match (&self.locked_by, &self.place_refused) {
            (Some(user), _) => Some(format!("in Team Create, {user}'s Studio holds the sync lock")),
            (None, refused) => refused.clone(),
        }
    }

    /// Whether it belongs to the playtest the Edit Studio in process `studio` runs; any playtest of
    /// its target when either process is unknown.
    fn plays_in(&self, studio: Option<u32>) -> bool {
        studio.is_none() || self.studio.is_none() || self.studio == studio
    }

    /// How long it may stay silent before it counts as gone (see `live`). A Studio that closes, or
    /// closes its place, closes the poll it had held (`lost`, see `Link::lost`), and its host forgets
    /// a process that ends. So an Edit-mode bridge of a known process that went quiet without either
    /// is frozen, as is one that has not said it applied what it was handed.
    fn ttl(&self, lost: bool) -> Duration {
        let unapplied = self.sync.sent.zip(self.sync.at).is_some_and(|(sent, at)| sent > at);
        let busy = self.context == Context::Edit && self.pid.is_some() && !lost;
        if (self.sync.hydrating || unapplied || busy) && !self.outpaced { FROZEN_TTL } else { BRIDGE_TTL }
    }

    /// What the host shows of it.
    #[allow(clippy::type_complexity)]
    fn shown(&self) -> (&Reported, Option<&TargetId>, &Applied, &[Divergence], &Option<String>, &Option<String>) {
        (&self.status, self.target.as_ref(), &self.sync, &self.diverged, &self.locked_by, &self.place_refused)
    }

    /// The `Event::Studio` this bridge connecting or leaving makes: Edit-mode bridges of a target.
    fn studio_event(&self, connected: bool) -> Option<Event> {
        let target = self.target.clone().filter(|_| self.context == Context::Edit)?;
        let (place_id, _, name) = &self.place;
        let place = if name.is_empty() { format!("place {place_id}") } else { name.clone() };
        Some(Event::Studio { target, place, connected })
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
    /// It was handed a hydrate and has not polled since: `at` is where the hydrate puts it, not yet
    /// where it is, and whether it must choose a side is not known yet.
    hydrating: bool,
    /// The revision it failed to apply and why, until it applies a later one.
    error: Option<(u64, String)>,
    /// Whether it has the ids whose Studio-only children Studio owns: from its hydrate, or sent
    /// once to a Studio that opened the host's place file (bridge 5).
    owned_sent: bool,
    /// Its hydrate found Studio and the files apart, and it waits for the user to pick a side in its
    /// widget (bridge 7): nothing is sent or written until then.
    choosing: bool,
    /// It was sent a service's properties, attributes or tags its bridge (older than
    /// PROPERTIES_BRIDGE or SERVICE_ATTRIBUTES_BRIDGE) skips, or a hydrate without states (older
    /// than STATE_BRIDGE).
    outdated: bool,
    /// Its last hydrate listed only the first divergences (the bridge's cap): once the listed
    /// ones are resolved, it is matched again so the rest are listed.
    capped: bool,
    /// The refusals of its edits a project file causes that it was told of, each once a session
    /// (see `WriteBack::declared`).
    refused: HashSet<String>,
    /// The sync barrier said what it keeps as its own (see `Server::kept_once`).
    told_kept: bool,
    /// What Use files gave it from a tree newer than `at`, until it applied that tree's revision.
    ahead: Option<Arc<Ahead>>,
}

/// Use files built from a tree that moved on since the Studio's hydrate (see `Server::resolve_keys`):
/// the Studio then holds the files at `revision` where it resolved, and the rest at its hydrate's,
/// so it still takes every patch up to `revision`, each without what Use files gave it already
/// (`trim`). Neither undoes the other: no addition twice, no update or reference of what is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ahead {
    revision: u64,
    /// Each node of the tree at `revision`, with its parent ("" for the root).
    parents: HashMap<String, String>,
    /// The nodes Use files added, everything below them included, while the Studio still has them.
    added: HashSet<String>,
}

impl Ahead {
    /// What Use files gives from `tree`, adding the subtrees of `added`.
    fn of(tree: &Tree, added: &[String]) -> Ahead {
        let mut ahead = Ahead { revision: tree.revision(), parents: HashMap::new(), added: HashSet::new() };
        let roots: HashSet<_> = added.iter().map(String::as_str).collect();
        tree.visit_ids(|id, parent| {
            if roots.contains(id) || ahead.added.contains(parent) {
                ahead.added.insert(id.to_string());
            }
            ahead.parents.insert(id.to_string(), parent.to_string());
        });
        ahead
    }

    /// Take out of `patch` (one up to `revision`) what the Studio has from Use files, and what the
    /// files no longer had at `revision`: additions under what Use files added or under a node
    /// gone, updates of either, and references of or to a node gone. A node it removes takes what
    /// Use files added below it; the additions that bring it back stay.
    fn trim(&mut self, patch: &mut Value) {
        let Ahead { parents, added, .. } = self;
        let parents = &*parents;
        // Only a node the tree still has can hold one Use files added (one removed, then back).
        let removed: HashSet<_> = patch["removed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|id| parents.contains_key(*id))
            .collect();
        if !removed.is_empty() {
            added.retain(|kept| !within(parents, kept, &removed));
        }
        let text = |entry: &Value, key: &str| entry.get(key).and_then(Value::as_str).map(str::to_string);
        let here = |id: &Option<String>| id.as_ref().is_some_and(|id| parents.contains_key(id) && !added.contains(id));
        if let Some(Value::Array(additions)) = patch.get_mut("added") {
            additions.retain(|a| here(&text(a, "parent")) && text(a, "id").is_none_or(|id| !added.contains(&id)));
        }
        if let Some(Value::Array(updated)) = patch.get_mut("updated") {
            updated.retain(|u| here(&text(u, "id")));
        }
        if let Some(Value::Array(refs)) = patch.get_mut("refs") {
            refs.retain(|r| {
                let known = |id: Option<String>| id.is_some_and(|id| parents.contains_key(&id));
                known(text(r, "id"))
                    && r.get("target").is_none_or(|t| t.is_null() || known(t.as_str().map(str::to_string)))
            });
        }
    }
}

/// Whether `id` is one of `removed` or below one of them, by `parents`.
fn within<'a>(parents: &'a HashMap<String, String>, mut id: &'a str, removed: &HashSet<&str>) -> bool {
    loop {
        if removed.contains(id) {
            return true;
        }
        match parents.get(id) {
            Some(parent) if !parent.is_empty() => id = parent,
            _ => return false,
        }
    }
}

thread_local! {
    static AIMED: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Runs `call` with this thread's Edit-mode commands going to the Studio of `bridge` instead of
/// its target's first Edit Studio, failing once that Studio is gone: a session that picked one
/// Studio by its number keeps to it while another Studio shares its target. None leaves the
/// choice to the server.
pub fn aimed<R>(bridge: Option<u64>, call: impl FnOnce() -> R) -> R {
    let before = AIMED.with(|cell| cell.replace(bridge));
    let result = call();
    AIMED.with(|cell| cell.set(before));
    result
}

#[derive(Default)]
struct State {
    targets: BTreeMap<TargetId, Target>,
    /// Each bridge's last poll, by the random id it picked when it loaded.
    bridges: HashMap<u64, Bridge>,
    output_seq: u64,
    bridge_port: Option<BridgePort>,
    closing: bool,
    /// What two-way sync wrote for the edits of the command running in a bridge's Studio, with how
    /// many calls wait on that bridge's commands (see `run_writing`).
    writes: HashMap<u64, (usize, StudioWrite)>,
}

impl State {
    /// The live bridges of a target in `context`. Edit Studios come in the order they arrived, so
    /// tools keep to one while several share the target (each poll renews `seen`), and one that
    /// stopped polling (closed, not yet forgotten) comes last; playtest bridges the most recent first.
    fn bridges_of(&self, id: &TargetId, context: Context, link: &Link) -> Vec<(u64, &Bridge)> {
        let mut found: Vec<(u64, &Bridge)> = self
            .bridges
            .iter()
            .filter(|(bridge, b)| live(**bridge, b, link) && b.context == context && b.target.as_ref() == Some(id))
            .map(|(bridge, b)| (*bridge, b))
            .collect();
        let stopped = SHORT_HOLD * 2;
        let quiet = |bridge: u64, b: &Bridge| !link.busy(bridge) && !link.holds(bridge) && b.seen.elapsed() > stopped;
        match context {
            Context::Edit => found.sort_by_key(|(bridge, b)| (quiet(*bridge, b), b.since)),
            _ => found.sort_by_key(|(_, b)| std::cmp::Reverse(b.seen)),
        }
        found
    }

    /// The live bridge in the server of the playtest the Studio of Edit bridge `edit` runs, so two
    /// Studios sharing a target each reach their own; with no `edit`, any of the target's.
    fn server_of(&self, id: &TargetId, edit: Option<u64>, link: &Link) -> Option<(u64, &Bridge)> {
        let studio = edit.and_then(|edit| self.bridges.get(&edit)?.pid);
        self.bridges_of(id, Context::Server, link).into_iter().find(|(_, b)| b.plays_in(studio))
    }

    /// The playtest the Studio of Edit bridge `edit` runs (see `running`), with its own server's
    /// players.
    fn playtest(&self, id: &TargetId, edit: Option<u64>, link: &Link) -> Option<Playtest> {
        let reported = edit.and_then(|edit| self.bridges.get(&edit)).map(|b| &b.status);
        let server = self.server_of(id, edit, link).map(|(_, b)| b.status.players.unwrap_or(0));
        running(reported.and_then(|r| r.playtest.as_deref()), reported.and_then(|r| r.players), server)
    }

    fn status(&self, id: &TargetId, link: &Link, journal: Option<PathBuf>) -> Option<Status> {
        let target = self.targets.get(id)?;
        let all = self.bridges_of(id, Context::Edit, link);
        let locked_by = all.iter().find_map(|(_, b)| b.locked_by.clone());
        let selection = all.first().map(|(_, b)| b.selection.clone()).unwrap_or_default();
        // A Studio locked out in Team Create does not sync, so it is not one of the target's; nor is
        // one its place rules refuse, though tools still reach it.
        let edits: Vec<(u64, &Bridge)> = all.iter().copied().filter(|(_, b)| b.locked_by.is_none()).collect();
        let syncing = edits.iter().filter(|(_, b)| b.place_refused.is_none());
        let studios: Vec<StudioSync> = match target.hangar {
            Some(_) => syncing.map(|(_, b)| studio_sync(b, target.revision)).collect(),
            None => Vec::new(),
        };
        let problem = studios.iter().find_map(|s| s.problem.clone());
        let hangar = target.hangar.is_some();
        let state = match hangar {
            false => SyncState::Off,
            true if problem.is_some() => SyncState::Error,
            true if !studios.is_empty() && studios.iter().all(|s| s.applied == Some(target.revision)) => {
                SyncState::Connected
            }
            true => SyncState::Serving,
        };
        let shown = target.logs.len().saturating_sub(LOG_SHOWN);
        let first = edits.first().or(all.first()).copied();
        let reported = first.map(|(_, b)| &b.status);
        let diverged = edits.iter().flat_map(|(_, b)| b.diverged.iter().cloned()).collect();
        let other_sync = edits.iter().find_map(|(_, b)| b.status.other_sync);
        let outdated = edits.iter().filter(|(_, b)| b.sync.outdated).map(|(_, b)| &b.status);
        let outdated = outdated.min_by_key(|status| status.bridge).map(Reported::runs);
        let one_way = hangar && target.writeback && edits.iter().any(|(_, b)| b.syncs() && !b.writes());
        let kept = kept_note(&target.unscriptable).filter(|_| edits.iter().any(|(_, b)| b.syncs() && !b.built));
        Some(Status {
            folder: target.folder.clone(),
            sync: SyncStatus {
                state,
                port: None,
                revision: target.revision,
                problem: problem.map(|problem| format!("Studio {problem}")),
                errors: target.file_errors.clone(),
                log: target.logs.iter().skip(shown).map(|line| line.text.clone()).collect(),
                one_way,
                diverged,
                journal: journal.filter(|_| hangar),
                locked_by,
                selection,
                studios,
                bridge: edits.first().map(|(_, b)| b.status.bridge.unwrap_or(0)),
                older_build: edits.first().is_some_and(|(_, b)| b.status.older_build),
                warning: other_sync
                    .map(|tool| two_syncs(tool, "Hangar"))
                    .or(outdated.map(|runs| {
                        format!(
                            "A Studio runs Hangar {runs}, which misses some of what the files set, or of \
                             where Studio and the files differ when it connects. Update the Hangar plugin, then \
                             restart that Studio."
                        )
                    }))
                    .into_iter()
                    .chain(kept)
                    .reduce(|first, then| format!("{first} {then}"))
                    .filter(|_| hangar),
                rojo: None,
            },
            playtest: self.playtest(id, first.map(|(bridge, _)| bridge), link),
            bridge: reported.and_then(|r| r.bridge),
            writeback: target.writeback,
            protected: target.protected,
            playtest_sync: target.playtest_sync,
            edit_bridge: edits.first().map(|(bridge, _)| *bridge),
            rojo: reported.and_then(|r| r.rojo.clone()),
            other_sync,
        })
    }

    fn target(&mut self, id: &TargetId) -> Result<&mut Target, String> {
        self.targets.get_mut(id).ok_or_else(|| missing(id))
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

/// The warning when `tool` lately wrote to a Studio that `syncing` syncs.
pub fn two_syncs(tool: SyncTool, syncing: &str) -> String {
    format!("{tool:?} writes to this Studio too. Disconnect one of them, or {tool:?} and {syncing} undo each other.")
}

/// What a Studio that did not open Hangar's build of the files keeps as its own (see
/// `Bridge::built`): `properties`, those the files set that scripts can neither read nor set
/// (`Target::unscriptable`), which no sync reaches, so the user sets them by hand. None when the
/// files set none.
fn kept_note(properties: &[String]) -> Option<String> {
    let it = if properties.len() == 1 { "it" } else { "them" };
    (!properties.is_empty()).then(|| {
        format!(
            "The project sets {}, which Studio does not let plugins read or change, so sync cannot bring {it} into \
             this Studio. Set {it} once by hand in Studio's Properties window, or take {it} out of the project file. \
             Lanes and sync build have the project's value.",
            properties.join(", ")
        )
    })
}

/// One Studio's Hangar sync, as the host and agents see it.
fn studio_sync(bridge: &Bridge, revision: u64) -> StudioSync {
    let problem = match (bridge.status.bridge, &bridge.sync.error) {
        (Some(version), _) if version < SYNC_BRIDGE => Some(format!(
            "runs Hangar bridge {version}, which cannot sync files. Update the bridge, then reopen the Studio."
        )),
        (None, _) => Some("runs an old Hangar bridge, which cannot sync files. Update the bridge.".into()),
        (_, Some((failed, error))) => Some(format!("could not apply revision {failed}: {error}")),
        _ if bridge.sync.choosing => Some(format!(
            "waits for a choice in its Hangar widget, Use files or Keep Studio ({} differences); sync resolve \
             settles it too",
            bridge.diverged.len()
        )),
        _ => None,
    };
    let applied = bridge.sync.at.filter(|at| *at <= revision && !bridge.sync.hydrating);
    StudioSync { pid: bridge.pid, applied, problem }
}

/// The playtest a target's Studio runs: the one its Edit bridge started ("play", "run" or "multi",
/// with its players), else, while a playtest's server reports (one the user started in Studio,
/// which the Edit bridge calls "studio"), one with that server's players. A server's count is the
/// live one, after players were added or left.
fn running(edit: Option<&str>, players: Option<u64>, server: Option<u64>) -> Option<Playtest> {
    let count = |n: u64| n.min(u64::from(u8::MAX)) as u8;
    match (edit, server) {
        (Some("play"), _) => Some(Playtest::Play),
        (Some("run"), _) => Some(Playtest::Run),
        (Some("multi"), live) => Some(Playtest::Multiplayer(count(live.or(players).unwrap_or(0)))),
        (_, Some(live)) => Playtest::with_players(count(live).min(8)).ok(),
        _ => None,
    }
}

/// Why `Server::render` failed: `Studio` once Studio was asked and could not capture (its error, or
/// no answer in time), such as a multiplayer client without screenshot permission or a flat
/// capture, which Hangar's app can take from Studio's window instead; `Other` before it was asked
/// (the call's arguments, a bridge too old, no playtest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    Studio(String),
    Other(String),
}

impl RenderError {
    pub fn message(&self) -> &str {
        match self {
            RenderError::Studio(message) | RenderError::Other(message) => message,
        }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl From<String> for RenderError {
    fn from(message: String) -> Self {
        RenderError::Other(message)
    }
}

impl From<&str> for RenderError {
    fn from(message: &str) -> Self {
        RenderError::Other(message.into())
    }
}

fn no_playtest(id: &TargetId) -> String {
    format!("No playtest is running in {id}'s Studio. Start one with playtest, then use its server.")
}

/// Why a command failed whose bridge left before it answered (see `Link::abandon`): its playtest
/// ended, or its Studio's bridge disconnected (`Exit` says why a closed Studio's did).
const PLAYTEST_ENDED: &str = "The playtest ended before it answered: it was stopped, or ended itself. playtest status \
                              shows whether one runs.";
const BRIDGE_LEFT: &str = "Hangar's bridge in that Studio disconnected before it answered: it was turned off in its \
                           widget, or the plugin reloaded.";

/// How a Studio process ended, which its unanswered commands report (see `Server::forget_process`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Hangar closed it: lane close, or idle close.
    Hangar,
    /// It ended with an error code.
    Crashed,
    /// Anything else: the user closed it, or it crashed in a way its exit code does not show.
    Closed,
}

impl Exit {
    fn why(self) -> &'static str {
        match self {
            Exit::Hangar => "Hangar closed that Studio before it answered (lane close, or idle close).",
            Exit::Crashed => "Studio crashed before it answered. lane open opens it again.",
            Exit::Closed => {
                "Studio closed before it answered: the user closed it, or it crashed. lane open opens it again."
            }
        }
    }
}

/// A bridge polled recently, has a poll held, or is running a command it was handed.
fn live(id: u64, bridge: &Bridge, link: &Link) -> bool {
    bridge.seen.elapsed() < bridge.ttl(link.lost(id)) || link.busy(id) || link.holds(id)
}

/// The fix for a Studio whose bridge is too old. Studio reloads a plugin whose file changes.
const UPDATE_BRIDGE: &str = "Update the bridge in Hangar Settings > Agents, or with plugin install in hangar-sync or \
                             HangarMCP; open Studios reload it. Hangar updates a bridge it installed by itself once \
                             no open Studio holds work its files do not.";

/// Strip a hydrate's tree to what every bridge reads alike, for one before STATE_BRIDGE: names,
/// classes and sources, without states or references, so it never matches them another way.
fn stateless(node: &mut Value) {
    let Some(map) = node.as_object_mut() else { return };
    for key in ["state", "keys", "refs", "keySets", "also"] {
        map.remove(key);
    }
    if let Some(Value::Array(children)) = map.get_mut("children") {
        children.iter_mut().for_each(stateless);
    }
}

fn missing(id: &TargetId) -> String {
    format!("No place or lane named {id}")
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

/// The log line for what a Studio edit wrote: the first few files, then how many more, so a batch
/// of hundreds stays one readable line (the full list travels with the line's `StudioWrite`).
fn edit_line(files: &[String]) -> String {
    const SHOWN: usize = 5;
    match files.len().checked_sub(SHOWN).filter(|more| *more > 0) {
        Some(more) => format!("Studio edit: {} and {more} more", files[..SHOWN].join(", ")),
        None => format!("Studio edit: {}", files.join(", ")),
    }
}

/// FNV-1a, for short stable names derived from paths.
pub fn short_hash(text: &str) -> String {
    let hash = text.bytes().fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    format!("{hash:08x}")
}

/// `name` with only letters, digits and dashes, at most 40 characters.
pub fn file_stem(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(40).collect()
}

/// The journal folder of the target `id` in `folder` under the data folder `data_dir`: one per
/// target folder, so `hangar-sync syncback` journals where `hangar-sync serve` does.
pub fn journal_folder(data_dir: &Path, id: &TargetId, folder: &Path) -> PathBuf {
    let key = folder.to_string_lossy().to_lowercase().replace('/', "\\");
    let name = format!("{}-{}", file_stem(&id.to_string()), short_hash(key.trim_end_matches('\\')));
    data_dir.join("journal").join(name)
}

/// The place file (rbxl) the project in `folder` builds when synced in `mode`, in process and with
/// no token or `HangarId`s, for publishing or for an agent.
pub fn place_file(folder: &Path, mode: &SyncMode) -> Result<Vec<u8>, String> {
    let rules = match mode {
        SyncMode::Hangar => hangar_dialect(folder),
        mode => dialect(mode),
    };
    Tree::open_as(&folder.join(project_file(folder)?), rules)?.build(Format::Rbxl)
}

/// Whose rules read a project synced in `mode`: Argon's when Argon syncs it, else Rojo's. Every
/// tree Hangar builds or maps for a place uses its place's; Hangar sync's own are the toolchain's
/// (see `hangar_dialect`).
pub fn dialect(mode: &SyncMode) -> Dialect {
    match mode {
        SyncMode::Argon => Dialect::Argon,
        _ => Dialect::Rojo,
    }
}

/// Whose rules Hangar sync (the app's and `hangar-sync`'s) reads the project in `folder` with:
/// Argon's when a toolchain file in it or above it lists Argon, as the app picks Argon mode for
/// such a place (`discover::project`), else Rojo's. So an Argon project reads the same whichever
/// syncs it, and writeback names new files as Argon reads them.
pub fn hangar_dialect(folder: &Path) -> Dialect {
    match hangar_core::discover::project(folder, None).mode {
        Some((SyncMode::Argon, _)) => Dialect::Argon,
        _ => Dialect::Rojo,
    }
}

pub struct Server {
    data_dir: PathBuf,
    state: Mutex<State>,
    host: Box<dyn Host>,
    /// Counts changes, so `wait_until` can sleep until the next one.
    changes: (Mutex<u64>, Condvar),
    /// Commands on their way to the bridges.
    link: Link,
}

impl Server {
    /// A server keeping its files (journals, renders) in `data_dir`. Nothing runs until asked; call
    /// `listen` to serve the bridges.
    pub fn new(data_dir: PathBuf, host: impl Host) -> Arc<Server> {
        Arc::new(Server {
            data_dir,
            state: Mutex::default(),
            host: Box::new(host),
            changes: (Mutex::new(0), Condvar::new()),
            link: Link::default(),
        })
    }

    /// Serve the bridges on `port` at localhost (see `bridge::serve`). Fails when another program holds it.
    pub fn listen(self: &Arc<Self>, port: u16) -> std::io::Result<()> {
        self.listen_opened(port, None)
    }

    /// `listen`, opened to other machines as `opened` says (`hangar-sync serve --address`).
    pub fn listen_opened(self: &Arc<Self>, port: u16, opened: Option<bridge::Opened>) -> std::io::Result<()> {
        let port = bridge::serve(Arc::clone(self), port, opened)?;
        self.lock().bridge_port = Some(port);
        Ok(())
    }

    /// Stop serving the bridges and stop every sync.
    pub fn shutdown(&self) {
        let (syncs, port) = {
            let mut state = self.lock();
            state.closing = true;
            let syncs: Vec<Arc<WatchedTree>> = state.targets.values_mut().filter_map(|t| t.hangar.take()).collect();
            (syncs, state.bridge_port.take())
        };
        self.link.shutdown();
        drop((port, syncs));
        // Wakes `keep_pruning`'s thread, which ends.
        self.bump();
    }

    /// Whether an Edit Studio open on `place_id` connects here on its own as it loads: every one
    /// where the host connects them all (the app), else one whose place a target's project lists in
    /// `servePlaceIds` and does not block, as Argon connects Studios to its project's places. Its
    /// first sync still waits on the first-connect choice when Studio and the files differ.
    pub(crate) fn connects(&self, place_id: u64) -> bool {
        let listed = |rules: &hangar_sync::PlaceRules| {
            rules.serve.as_ref().is_some_and(|ids| ids.contains(&place_id)) && rules.refusal(place_id).is_none()
        };
        self.host().connects_studios() || (place_id != 0 && self.lock().targets.values().any(|t| listed(&t.places)))
    }

    pub(crate) fn host(&self) -> &dyn Host {
        &*self.host
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn changed(&self, id: &TargetId) {
        self.bump();
        self.host.emit(Event::Changed(id.clone()));
    }

    /// Wake whoever waits on a change.
    fn bump(&self) {
        *self.changes.0.lock().unwrap_or_else(|p| p.into_inner()) += 1;
        self.changes.1.notify_all();
    }

    /// Block until `done` holds or `timeout` passes; false on timeout. Checks after each change and
    /// at least every 250 ms. Costs nothing while no one waits.
    pub fn wait_until(&self, timeout: Duration, done: impl Fn() -> bool) -> bool {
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

    /// Block until the next change, or `timeout` (None: no limit). For a host's idle loop.
    pub fn wait_change(&self, timeout: Option<Duration>) {
        let seen = *self.changes.0.lock().unwrap_or_else(|p| p.into_inner());
        self.wait_after(seen, timeout);
    }

    fn wait_after(&self, seen: u64, timeout: Option<Duration>) {
        let guard = self.changes.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(wait) = timeout {
            drop(self.changes.1.wait_timeout_while(guard, wait, |count| *count == seen));
        } else {
            drop(self.changes.1.wait_while(guard, |count| *count == seen));
        }
    }

    /// Log a line for a target, such as a tool server's output.
    pub fn log(&self, id: &TargetId, text: &str) {
        self.log_with(id, text, None);
    }

    /// Log a line, with what was written for a Studio's edits when it is about that.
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
        self.host.emit(Event::Log { target: id.clone(), line, wrote });
    }

    // ------------------------------------------------------------- targets

    /// Add a target syncing from the Rojo project `project_file` in `folder`; None for a Studio-only
    /// target that never syncs. A lane takes its place's two-way and playtest sync switches. A
    /// target already added is kept.
    pub fn add_target(&self, id: &TargetId, folder: &Path, project_file: Option<String>) {
        {
            let mut state = self.lock();
            if state.targets.contains_key(id) {
                return;
            }
            let parent = id.lane.as_ref().and_then(|_| state.targets.get(&TargetId::place(&id.place)));
            let (writeback, playtest_sync) = parent.map_or((true, false), |p| (p.writeback, p.playtest_sync));
            let mut target = Target::new(folder.to_path_buf(), project_file);
            (target.writeback, target.playtest_sync) = (writeback, playtest_sync);
            state.targets.insert(id.clone(), target);
        }
        self.reroute();
        self.changed(id);
    }

    /// Stop the target's sync and forget it. Its folder stays, and its Studios belong to no target
    /// until they report again, at once (see `reroute`).
    pub fn remove_target(&self, id: &TargetId) {
        self.stop(id);
        {
            let mut state = self.lock();
            state.targets.remove(id);
            state.bridges.values_mut().filter(|b| b.target.as_ref() == Some(id)).for_each(|b| b.target = None);
        }
        self.reroute();
        self.changed(id);
    }

    /// End every bridge's held poll, so each reports again now and the host routes it by the targets
    /// as they are: a Studio whose target went, or one a new target takes (a session picking an open
    /// Studio), must not wait out its hold before the Studio tools reach it there.
    fn reroute(&self) {
        let bridges: Vec<u64> = self.lock().bridges.keys().copied().collect();
        bridges.into_iter().for_each(|bridge| self.link.wake(bridge));
    }

    /// Turn two-way sync on or off: whether edits made in the target's Studios are written to its
    /// files. For a place, its lanes follow. On by default.
    pub fn set_writeback(&self, id: &TargetId, on: bool) -> Result<(), String> {
        let affected = self.set_for_place(id, |target| target.writeback = on)?;
        for target in &affected {
            self.log(target, if on { "Two-way sync on" } else { "Two-way sync off: Studio edits stay in Studio" });
            self.changed(target);
        }
        Ok(())
    }

    /// Send file changes to the server of a playtest running in the target's Studio too, or stop.
    /// For a place, its lanes follow. Off by default.
    pub fn set_playtest_sync(&self, id: &TargetId, on: bool) -> Result<(), String> {
        let affected = self.set_for_place(id, |target| target.playtest_sync = on)?;
        for target in &affected {
            self.changed(target);
        }
        Ok(())
    }

    /// Apply `set` to the target and, for a place, its lanes. Answers the targets it changed.
    fn set_for_place(&self, id: &TargetId, set: impl Fn(&mut Target)) -> Result<Vec<TargetId>, String> {
        let mut state = self.lock();
        state.target(id)?;
        let place = id.lane.is_none();
        let affected: Vec<TargetId> =
            state.targets.keys().filter(|t| *t == id || (place && t.place == id.place)).cloned().collect();
        for target in &affected {
            if let Some(target) = state.targets.get_mut(target) {
                set(target);
            }
        }
        Ok(affected)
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

    pub fn status(&self, id: &TargetId) -> Option<Status> {
        let state = self.lock();
        let journal = state.targets.get(id).map(|t| self.journal(id, t));
        state.status(id, &self.link, journal)
    }

    /// The target's recent sync log, oldest first.
    pub fn logs(&self, id: &TargetId) -> Vec<LogLine> {
        self.lock().targets.get(id).map(|t| t.logs.iter().cloned().collect()).unwrap_or_default()
    }

    // ------------------------------------------------------------- sync

    /// Whether the target syncs right now.
    pub fn syncing(&self, id: &TargetId) -> bool {
        self.lock().targets.get(id).is_some_and(|t| t.hangar.is_some())
    }

    /// The target's project file, looked for again: its folder or project may have gone or appeared
    /// since the target was added. The error says plainly what is missing and what to do, and goes
    /// to the log. Hosts call it before starting a tool's server too (Rojo, Argon), so every mode
    /// fails with the same words instead of the OS error the tool's start would give.
    pub fn find_project(&self, id: &TargetId) -> Result<String, String> {
        let (folder, project, generation) = {
            let mut state = self.lock();
            let target = state.target(id)?;
            let project = target.project_file.clone().ok_or_else(|| format!("{id} has no Rojo project to sync"))?;
            (target.folder.clone(), project, target.generation.clone())
        };
        if folder.join(&project).is_file() {
            return Ok(project);
        }
        let found = project_file(&folder).map_err(|error| {
            let line = format!("Sync could not start: {error}. Create it or point the place at the right folder.");
            self.log(id, &line);
            line
        })?;
        let mut state = self.lock();
        let target = state.target(id)?;
        if !Arc::ptr_eq(&target.generation, &generation) {
            return Err(format!("{id} changed while finding its project"));
        }
        target.project_file = Some(found.clone());
        Ok(found)
    }

    /// Start the target's sync: load its tree, watch its files, and write its sourcemap. A sync
    /// already running is kept. Blocks while the project loads.
    pub fn start(self: &Arc<Self>, id: &TargetId) -> Result<(), String> {
        let (folder, generation) = {
            let mut state = self.lock();
            if state.closing {
                return Err("Hangar is closing".into());
            }
            let target = state.target(id)?;
            if target.hangar.is_some() {
                return Ok(());
            }
            (target.folder.clone(), target.generation.clone())
        };
        let project = self.find_project(id)?;
        let tree = Tree::open_as(&folder.join(&project), hangar_dialect(&folder))
            .map_err(|error| format!("Sync could not start: {error}"))
            .inspect_err(|error| self.log(id, error))?;
        let (roots, errors) = (tree.watched_roots(), tree.errors());
        let (places, unscriptable) = (tree.places().clone(), tree.unscriptable());
        let sync = Arc::new(WatchedTree::new(tree, Some(folder.join("sourcemap.json"))));
        let errors: Vec<String> = errors.iter().map(|e| file_error(&folder, &e.path, &e.message)).collect();
        {
            let mut guard = self.lock();
            let state = &mut *guard;
            if state.closing {
                return Err("Hangar is closing".into());
            }
            let target = state.target(id)?;
            if !Arc::ptr_eq(&target.generation, &generation) {
                return Err(format!("{id} stopped while loading its project"));
            }
            if target.hangar.is_some() {
                return Ok(()); // started by another caller meanwhile
            }
            target.hangar = Some(Arc::clone(&sync));
            (target.revision, target.fresh) = (0, None);
            target.clear_patches();
            (target.file_errors, target.places, target.unscriptable) = (errors.clone(), places, unscriptable);
            // Studios that synced an earlier tree match this one first.
            for bridge in state.bridges.values_mut().filter(|b| b.target.as_ref() == Some(id)) {
                bridge.sync = Applied::default();
            }
        }
        let (server, weak_sync, target) = (Arc::downgrade(self), Arc::downgrade(&sync), id.clone());
        let watcher = Watcher::new(roots, move |paths| {
            if let (Some(server), Some(sync)) = (server.upgrade(), weak_sync.upgrade()) {
                server.on_files(&target, &sync, paths);
            }
        });
        match watcher {
            Ok(watcher) => {
                // A rescan shows in the target's log.
                let (server, target) = (Arc::downgrade(self), id.clone());
                watcher.log_to(move |line| {
                    if let Some(server) = server.upgrade() {
                        server.log(&target, &line);
                    }
                });
                drop(sync.watcher.set(watcher));
            }
            Err(error) => {
                if let Some(target) = self.lock().targets.get_mut(id)
                    && target.hangar.as_ref().is_some_and(|active| Arc::ptr_eq(active, &sync))
                {
                    target.hangar = None;
                }
                self.log(id, &error);
                return Err(error);
            }
        }
        if !self.lock().target(id)?.hangar.as_ref().is_some_and(|active| Arc::ptr_eq(active, &sync)) {
            return Err(format!("{id} stopped while starting its watcher"));
        }
        if let Err(error) = sync.update_files() {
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

    /// Stop the target's sync.
    pub fn stop(&self, id: &TargetId) {
        let hangar = {
            let mut state = self.lock();
            let Some(target) = state.targets.get_mut(id) else { return };
            target.generation = Arc::new(());
            target.clear_patches();
            target.fresh = None;
            target.hangar.take()
        };
        if hangar.is_some() {
            self.log(id, "Hangar sync stopped");
            self.changed(id);
        }
    }

    /// The target's place file for a Studio the host opens, built in process with `attributes` on
    /// ServerStorage (the one-time token its bridge activates with), over `base` when given (a
    /// lane's published place; see `Tree::place_file_over`). The first poll of the Studio that
    /// opens it starts at the tree's revision instead of matching the tree. Without Hangar sync the
    /// project is read with `dialect`'s rules: those of the tool that syncs the target.
    pub fn build_for_studio(
        &self,
        id: &TargetId,
        attributes: &[(&str, &str)],
        base: Option<&[u8]>,
        dialect: Dialect,
    ) -> Result<Vec<u8>, String> {
        let (sync, project, generation) = {
            let mut state = self.lock();
            let target = state.target(id)?;
            let project = target.project_file.as_ref().map(|file| target.folder.join(file));
            (target.hangar.clone(), project, target.generation.clone())
        };
        let (bytes, revision) = match (&sync, project) {
            (Some(sync), _) => {
                let tree = sync.tree();
                (tree.place_file_over(base, attributes)?, Some(tree.revision()))
            }
            (None, Some(project)) => (Tree::open_as(&project, dialect)?.place_file_over(base, attributes)?, None),
            (None, None) => return Err(format!("{id} has no Rojo project to build")),
        };
        let mut state = self.lock();
        if state.closing {
            return Err("Hangar is closing".into());
        }
        let target = state.target(id)?;
        if !Arc::ptr_eq(&target.generation, &generation) {
            return Err(format!("{id} stopped while building its place"));
        }
        // A restart while building must hydrate the new tree on the first poll.
        target.fresh = revision.filter(|_| {
            sync.as_ref().zip(target.hangar.as_ref()).is_some_and(|(old, current)| Arc::ptr_eq(old, current))
        });
        Ok(bytes)
    }

    /// The watcher's batch of changed paths: refresh the tree, queue the patch for every Studio of
    /// the target, and log what changed.
    fn on_files(&self, id: &TargetId, sync: &Arc<WatchedTree>, paths: Vec<PathBuf>) {
        let mut tree = sync.tree();
        let patch = tree.refresh(&paths);
        self.after_refresh(id, sync, tree, patch.as_ref(), None);
    }

    /// Keep the tree locked through publication so a watcher batch and a Studio write cannot
    /// queue their revisions in reverse order. Release it before waking Studios, updating the
    /// sourcemap or calling the host. The Studio that made an edit already has it.
    fn after_refresh(
        &self,
        id: &TargetId,
        sync: &Arc<WatchedTree>,
        tree: MutexGuard<'_, Tree>,
        patch: Option<&Patch>,
        origin: Option<u64>,
    ) {
        let mut lines = Vec::new();
        let errors = tree.errors();
        let (places, unscriptable) = (tree.places().clone(), tree.unscriptable());
        // Encoding a large patch must not stall other targets behind the server lock.
        let queued = patch.map(|patch| Queued::new(patch, origin));
        let (bridges, changed) = {
            let mut guard = self.lock();
            let state = &mut *guard;
            let Some(target) =
                state.targets.get_mut(id).filter(|t| t.hangar.as_ref().is_some_and(|h| Arc::ptr_eq(h, sync)))
            else {
                return; // stopped meanwhile
            };
            let errors: Vec<String> = errors.iter().map(|e| file_error(&target.folder, &e.path, &e.message)).collect();
            let previous: HashSet<_> = target.file_errors.iter().collect();
            let fresh: Vec<String> = errors.iter().filter(|e| !previous.contains(e)).cloned().collect();
            let cleared = errors.is_empty() && !target.file_errors.is_empty();
            let changed = patch.is_some() || errors != target.file_errors;
            (target.file_errors, target.places, target.unscriptable) = (errors, places, unscriptable);
            if let (Some(patch), Some(queued)) = (patch, queued) {
                lines.push(format!(
                    "Revision {}: {} removed, {} added, {} updated",
                    patch.revision,
                    patch.removed.len(),
                    patch.added.len(),
                    patch.updated.len()
                ));
                target.revision = patch.revision;
                target.queue(queued);
            }
            lines.extend(fresh.into_iter().map(|error| format!("Error: {error}")));
            if cleared {
                lines.push("Every file loads again".into());
            }
            (state.syncing_bridges(id, &self.link), changed)
        };
        drop(tree);
        bridges.into_iter().for_each(|bridge| self.link.nudge(bridge));
        lines.extend(sync.update_files().err());
        for line in lines {
            self.log(id, &line);
        }
        if changed {
            self.changed(id);
        }
    }

    /// What a bridge's poll answer carries for Hangar sync, all of it to send at once: `hydrate`
    /// (the tree to match) for a Studio whose map is unknown or too far behind, else `sync`, the
    /// next patch it lacks; and `owned` (see `Tree::owned`) once, for a Studio that opened the
    /// host's place file and sends its edits back.
    fn sync_answer(&self, bridge: u64) -> Map<String, Value> {
        let mut answer = Map::new();
        let (sync, hydrate, states) = {
            let mut guard = self.lock();
            let state = &mut *guard;
            let Some(b) = state.bridges.get(&bridge) else { return answer };
            let Some(target) = b.target.as_ref().and_then(|t| state.targets.get(t)) else { return answer };
            if !b.takes_sync(target) {
                return answer;
            }
            let Some(sync) = target.hangar.clone() else { return answer };
            let owned = b.writes() && !b.sync.owned_sent;
            let states = b.status.bridge.is_some_and(|v| v >= STATE_BRIDGE);
            let shared = b.status.bridge.is_some_and(|v| v >= SHARED_BRIDGE);
            let next = match b.sync.at {
                // A protected target's Studios are matched, never sent file changes; one choosing a
                // side gets nothing until it has.
                Some(_) if target.protected || b.sync.choosing => Ok(None),
                Some(at) if at >= target.revision => Ok(None),
                Some(at) => target.patches.iter().find(|q| q.revision == at + 1).map(Some).ok_or(()),
                None => Err(()),
            };
            match next {
                Ok(next) => {
                    let next = next.map(|q| (q.revision, q.for_bridge(bridge)));
                    if let Some((revision, mut patch)) = next {
                        // The bridge a patch's shared changes need; older ones skip them (or fail on a new service).
                        let needs = patch["updated"].as_array().into_iter().flatten().filter_map(|u| {
                            let keys = u.get("keys").map(|_| SHARED_BRIDGE);
                            let attributes = u.get("attributes").map(|_| SERVICE_ATTRIBUTES_BRIDGE);
                            keys.or(attributes).or(u.get("properties").map(|_| PROPERTIES_BRIDGE))
                        });
                        let added = patch["added"].as_array().into_iter().flatten();
                        let services = added.filter(|a| a.get("service").is_some()).map(|_| NEW_SERVICE_BRIDGE);
                        let needs = needs.chain(services).max();
                        // An older bridge would copy the whole model over an instance the files share
                        // with the place, so it skips those updates as it skips what it cannot read.
                        if let Some(Value::Array(updated)) = patch.get_mut("updated").filter(|_| !shared) {
                            updated.retain(|u| u.get("keys").is_none());
                        }
                        if let Some(b) = state.bridges.get_mut(&bridge) {
                            b.sync.sent = Some(revision);
                            b.sync.outdated |= needs.is_some_and(|needs| b.status.bridge.is_some_and(|v| v < needs));
                            if let Some(ahead) = b.sync.ahead.as_mut().filter(|ahead| revision <= ahead.revision) {
                                Arc::make_mut(ahead).trim(&mut patch);
                            }
                        }
                        answer.insert("sync".into(), patch);
                    }
                    if !owned {
                        return answer;
                    }
                    (sync, false, states)
                }
                Err(()) => (sync, true, states),
            }
        };
        let (revision, mut tree) = {
            let tree = sync.tree();
            match hydrate {
                true => (tree.revision(), tree.hydrate()),
                false => (tree.revision(), json!(tree.owned())),
            }
        };
        if hydrate && !states {
            stateless(&mut tree);
        }
        let mut state = self.lock();
        // A hydrate can take long enough for a stop, restart or reroute.
        let active = state
            .bridges
            .get(&bridge)
            .and_then(|b| b.target.as_ref())
            .and_then(|id| state.targets.get(id))
            .and_then(|t| t.hangar.as_ref());
        if !active.is_some_and(|active| Arc::ptr_eq(active, &sync)) {
            return Map::new();
        }
        let Some(b) = state.bridges.get_mut(&bridge) else { return Map::new() };
        b.sync.owned_sent = true;
        if hydrate {
            // Optimistic for patches: a hydrate that fails leaves the old map, so the next patch fails
            // and asks again. The barrier waits for the poll that says how it went (`hydrating`).
            (b.sync.at, b.sync.sent, b.sync.hydrating, b.sync.ahead) = (Some(revision), None, true, None);
            b.sync.outdated |= !states;
            answer.insert("hydrate".into(), tree.get_mut("children").map(Value::take).unwrap_or_else(|| json!([])));
            // What the nodes' states cover, empty for a bridge before STATE_BRIDGE.
            answer.insert("hydrateKeys".into(), tree.get_mut("keySets").map(Value::take).unwrap_or_else(|| json!([])));
        } else {
            answer.insert("owned".into(), tree);
        }
        answer
    }

    /// The project's `placeId` and `gameId` for an Edit Studio that syncs it, matched the files and
    /// picked its side, while it reports others (see `Host::sets_place_ids`).
    fn place_ids_for(&self, bridge: u64) -> Option<Value> {
        if !self.host.sets_place_ids() {
            return None;
        }
        let state = self.lock();
        let b = state.bridges.get(&bridge)?;
        let target = b.target.as_ref().and_then(|t| state.targets.get(t)).filter(|t| t.hangar.is_some())?;
        if !b.syncs() || b.sync.at.is_none() || b.sync.hydrating || b.sync.choosing {
            return None;
        }
        let (place, game) = (target.places.place, target.places.game);
        let differs = place.is_some_and(|place| place != b.place.0) || game.is_some_and(|game| game != b.place.1);
        differs.then(|| json!({ "place": place, "game": game }))
    }

    /// Whether a bridge that sends its Studio's edits back should: its target syncs with two-way
    /// sync on, and it is not hydrating or choosing a side. False for a Studio without a target (a
    /// removed place, a restarted host), so it stops watching. None for a bridge that does not send
    /// them.
    fn writeback_for(&self, bridge: u64) -> Option<bool> {
        let state = self.lock();
        let watches =
            |b: &&Bridge| b.context == Context::Edit && b.status.bridge.is_some_and(|v| v >= WRITEBACK_BRIDGE);
        let b = state.bridges.get(&bridge).filter(watches)?;
        let Some(target) = b.target.as_ref().and_then(|id| state.targets.get(id)) else { return Some(false) };
        // A Studio locked out in Team Create, or by the place rules, stops watching too.
        let settled = !b.sync.hydrating && !b.sync.choosing;
        let refused = b.locked_by.is_some() || b.place_refused.is_some();
        Some(target.writeback && target.hangar.is_some() && !refused && settled)
    }

    /// What every poll answer carries: the Rojo server to connect Rojo to, and what the widget shows
    /// of its connection: the host, the target, its revision and the one this Studio applied while it takes file changes, and the counts to
    /// choose on while it chooses a side.
    fn connection_answer(&self, bridge: u64) -> Map<String, Value> {
        let mut answer = Map::new();
        answer.insert("host".into(), json!(self.host.name()));
        let rojo = self.host.rojo_offer(bridge);
        let (target, revision, pending) = {
            let state = self.lock();
            let Some(b) = state.bridges.get(&bridge) else { return answer };
            let Some((id, target)) = b.target.as_ref().and_then(|id| Some((id.clone(), state.targets.get(id)?))) else {
                return answer;
            };
            if let Some(rojo) = rojo.filter(|_| b.context == Context::Edit && !target.protected) {
                answer.insert("rojo".into(), json!(rojo));
            }
            let takes = target.hangar.is_some() && b.takes_sync(target);
            let revision = takes.then_some((target.revision, b.sync.at));
            let count = |kind: DivergenceKind| b.diverged.iter().filter(|d| d.kind == kind).count();
            // The first few, so the widget shows what the choice changes (bridge 24).
            let examples: Vec<Value> = b
                .diverged
                .iter()
                .take(PENDING_EXAMPLES)
                .map(|d| json!({ "kind": d.kind, "instance": d.instance, "detail": d.detail }))
                .collect();
            let pending = b.sync.choosing.then(|| {
                json!({ "differs": count(DivergenceKind::Differs), "filesOnly": count(DivergenceKind::FilesOnly),
                    "studioOnly": count(DivergenceKind::StudioOnly), "examples": examples })
            });
            (id, revision, pending)
        };
        answer.insert("project".into(), json!(self.host.label(&target)));
        if let Some((revision, applied)) = revision {
            answer.insert("revision".into(), json!(revision));
            answer.insert("applied".into(), json!(applied));
        }
        if let Some(pending) = pending {
            answer.insert("pending".into(), pending);
        }
        answer
    }

    /// Edits made in a bridge's Studio (POST /changes): write them to the target's files and queue
    /// the change for its other Studios. Answers the bridge with the new ids of what it renamed,
    /// moved and added, and what was not written.
    pub(crate) fn studio_changes(&self, bridge: u64, body: Changes) -> Value {
        let refused = |why: String| {
            let all: Vec<usize> = (1..=body.changes.len()).collect();
            json!({ "remap": [], "adopted": [], "skipped": [why], "unwritten": all })
        };
        let sync = {
            let state = self.lock();
            let target = state.bridges.get(&bridge).filter(|b| b.writes()).and_then(|b| b.target.as_ref());
            target.and_then(|id| state.targets.get(id)?.hangar.clone())
        };
        let Some(sync) = sync else { return refused("This Studio is not syncing with Hangar".into()) };
        // Drain reported saves before taking the tree lock (the watcher needs it). Hold the
        // same guard from reading pending revisions through writeback and patch publication.
        if let Some(watcher) = sync.watcher.get() {
            watcher.flush();
        }
        let tree = sync.tree();
        let found = {
            let state = self.lock();
            let b = state.bridges.get(&bridge).filter(|b| b.writes());
            match b.and_then(|b| Some((b, b.target.clone()?))) {
                None => Err("This Studio is not syncing with Hangar".to_string()),
                Some((b, id)) => match state.targets.get(&id) {
                    Some(t) if !t.writeback => Err(format!("Two-way sync is off for {id}")),
                    Some(_) if b.sync.choosing => {
                        Err("This Studio has not picked Use files or Keep Studio yet".to_string())
                    }
                    Some(t) if t.hangar.as_ref().is_some_and(|h| Arc::ptr_eq(h, &sync)) => {
                        let protected = t.protected;
                        // What this Studio has not applied yet: there the files win.
                        let at = body.synced.or(b.sync.at);
                        if at.is_some_and(|at| at > t.revision) || !t.covers(bridge, at.unwrap_or(0)) {
                            return refused("Studio's revision is outside the saved patch history. Match the files again before writing.".into());
                        }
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
                        Ok((id, pending, differs, protected))
                    }
                    _ => Err(format!("{id} does not sync with Hangar right now")),
                },
            }
        };
        let (id, pending, differs, protected) = match found {
            Ok(found) => found,
            Err(why) => return refused(why),
        };
        // The changes to write, with their places in what the bridge sent: it matches new ids to
        // its changes by position.
        let (mut changes, mut positions, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
        // Those refused here, counted from 1 as the reply counts them.
        let mut unwritten = Vec::new();
        {
            let named = |id: &str| tree.instance_path(id).unwrap_or_else(|| id.to_string());
            for (index, value) in body.changes.iter().enumerate() {
                match Change::from_json(value) {
                    // An addition under a parent the files removed meanwhile fails on its own.
                    Ok(change) if !matches!(change, Change::Added { .. }) && pending.contains(change.id()) => skipped
                        .push(match protected {
                            true => format!(
                                "{}: its file changed after this Studio matched it, and the place is protected, so \
                                 neither side wins on its own; reopen the Studio to match again",
                                named(change.id())
                            ),
                            false => {
                                format!(
                                    "{}: its file changed meanwhile, so Studio gets the file's version",
                                    named(change.id())
                                )
                            }
                        }),
                    Ok(change) if differs.contains(change.id()) => skipped
                        .push(format!("{}: Studio and the files disagree here; resolve it first", named(change.id()))),
                    Ok(change) => {
                        changes.push(change);
                        positions.push(index);
                        continue;
                    }
                    Err(error) => skipped.push(format!("A change Studio sent: {error}")),
                }
                unwritten.push(index + 1);
            }
        }
        let mut done = match self.write_changes(&id, &sync, tree, &changes, Some(bridge), skipped.clone()) {
            Ok(done) => done,
            Err(error) => return refused(error),
        };
        let adopted = done.adopted.iter_mut().map(|(change, _)| change);
        for change in adopted.chain(&mut done.unwritten).chain(&mut done.studio_only) {
            *change = positions.get(*change).copied().unwrap_or(*change);
        }
        let mut reply = done.reply();
        if let Some(Value::Array(lines)) = reply.get_mut("skipped") {
            lines.splice(0..0, skipped.into_iter().map(Value::String));
        }
        if let Some(Value::Array(changes)) = reply.get_mut("unwritten") {
            changes.extend(unwritten.into_iter().map(Value::from));
        }
        reply
    }

    /// Write changes made in a Studio (`origin`, its bridge) to the target's files, refresh its
    /// tree, queue the patch for its Studios, and log what was written. `skipped` are changes
    /// refused before writing, logged with the rest.
    fn write_changes(
        &self,
        id: &TargetId,
        sync: &Arc<WatchedTree>,
        mut tree: MutexGuard<'_, Tree>,
        changes: &[Change],
        origin: Option<u64>,
        skipped: Vec<String>,
    ) -> Result<WriteBack, String> {
        let Some((folder, journal)) = self
            .lock()
            .targets
            .get(id)
            .filter(|t| t.writeback && t.hangar.as_ref().is_some_and(|h| Arc::ptr_eq(h, sync)))
            .map(|t| (t.folder.clone(), self.journal(id, t)))
        else {
            return Err(format!("Two-way sync for {id} stopped or restarted before Studio's edits could be written"));
        };
        let mut done = tree.write_back(changes, Some(&journal), &|path| {
            if let Some(watcher) = sync.watcher.get() {
                watcher.ignore_next_write(path);
            }
        });
        self.after_refresh(id, sync, tree, done.patch.as_ref(), origin);
        // What a project file declares, or roblox-ts output, is refused on every edit there: the log
        // and the Studio hear it once per Studio session, a call collecting its edits' writes every
        // time, so an agent never takes a refused edit for written.
        let mut seen = HashSet::new();
        let every: Vec<_> = done
            .declared
            .iter()
            .filter(|&s| seen.insert((s.instance.as_str(), s.reason.as_str())))
            .map(|s| format!("{}: {}", s.instance, s.reason))
            .collect();
        let mut declared = std::mem::take(&mut done.declared);
        if let Some(bridge) = origin {
            let mut state = self.lock();
            if let Some(b) = state.bridges.get_mut(&bridge) {
                declared.retain(|s| b.sync.refused.insert(format!("{}: {}", s.instance, s.reason)));
            }
        }
        done.skipped.extend(declared);
        let shown = |path: &Path| relative_to(&folder, path);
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
            .then(|| edit_line(&files))
            .into_iter()
            .chain(skipped.iter().map(|line| format!("Not written: {line}")))
            .collect();
        let write = StudioWrite { files, skipped };
        // A command collecting what its edits wrote (see `run_writing`).
        if let Some(bridge) = origin
            && let Some((_, collected)) = self.lock().writes.get_mut(&bridge)
        {
            collected.files.extend(write.files.iter().cloned());
            collected.skipped.extend(write.skipped.iter().cloned());
            let already: HashSet<_> = write.skipped.iter().collect();
            collected.skipped.extend(every.into_iter().filter(|line| !already.contains(line)));
        }
        let mut write = Some(write);
        for line in &lines {
            self.log_with(id, line, write.take());
        }
        Ok(done)
    }

    /// The journal folder for a target's writeback (see `journal_folder`).
    fn journal(&self, id: &TargetId, target: &Target) -> PathBuf {
        journal_folder(&self.data_dir, id, &target.folder)
    }

    /// Resolve divergences (by `Divergence::key`, see `Status::sync`) in favor of the files,
    /// pushed to Studio, or of Studio, written to the files. Blocks until Studio has done its part;
    /// a Studio that fails keeps its divergences and its choice. A Studio choosing a side stops
    /// choosing: what is left stays listed, its edits held. No keys resolves every divergence,
    /// except that keeping Studio then leaves the files Studio lacks: deleting those takes their
    /// keys. Using the files first keeps the Source of each script it replaces in the journal,
    /// which Studio's undo cannot bring back.
    pub fn resolve(&self, id: &TargetId, keys: &[String], keep: Keep) -> Result<String, String> {
        self.resolve_keys(id, keys, keep, keys.is_empty())
    }

    /// `resolve`, with `all` when the keys stand for every divergence (see there).
    fn resolve_keys(&self, id: &TargetId, keys: &[String], keep: Keep, all: bool) -> Result<String, String> {
        let started = Instant::now();
        let (sync, mut by_bridge) = {
            let state = self.lock();
            let target = state.targets.get(id).ok_or_else(|| missing(id))?;
            let sync = target.hangar.clone().ok_or_else(|| format!("{id} does not sync with Hangar right now"))?;
            if target.protected && keep == Keep::Files {
                return Err(format!(
                    "{id} is protected: files never reach its Studio. Keep Studio, or turn protection off."
                ));
            }
            if !target.writeback && keep == Keep::Studio {
                return Err(format!(
                    "Two-way sync is off for {id}, so Studio's side cannot be written to the files. Turn it on, or \
                     use the files."
                ));
            }
            let bridges = state.bridges_of(id, Context::Edit, &self.link);
            let keys: Vec<String> = match keys.is_empty() {
                // No keys: every divergence.
                true => bridges.iter().flat_map(|(_, b)| b.diverged.iter().map(|d| d.key.clone())).collect(),
                false => keys.to_vec(),
            };
            // Each key's first divergence, in the order of the bridges.
            let mut listed: HashMap<&str, (u64, &Divergence)> = HashMap::new();
            for (bridge, b) in &bridges {
                for d in &b.diverged {
                    listed.entry(d.key.as_str()).or_insert((*bridge, d));
                }
            }
            let mut by_bridge: BTreeMap<u64, Vec<Divergence>> = BTreeMap::new();
            let mut seen = HashSet::new();
            for key in &keys {
                if !seen.insert(key) {
                    continue;
                }
                let (bridge, divergence) =
                    listed.get(key.as_str()).ok_or_else(|| format!("{id} has no divergence {key}"))?;
                by_bridge.entry(*bridge).or_default().push((*divergence).clone());
            }
            (sync, by_bridge)
        };
        let local = |d: &Divergence| d.key.split_once(':').map_or(String::new(), |(_, local)| local.to_string());
        let (mut resolved, mut left, mut kept) = (0, 0, Vec::new());
        // An older bridge's resolve neither sets references nor fails when Studio's side went unwritten.
        for bridge in by_bridge.keys() {
            self.require(*bridge, STATE_BRIDGE, "Resolving")?;
        }
        for (bridge, mut items) in std::mem::take(&mut by_bridge) {
            if all && keep == Keep::Studio {
                let before = items.len();
                items.retain(|d| d.kind != DivergenceKind::FilesOnly);
                left += before - items.len();
            }
            let of = |kind: DivergenceKind| items.iter().filter(move |d| d.kind == kind).map(local);
            let done = match keep {
                Keep::Files => {
                    match self.keep_studio_scripts(id, bridge, &sync, &items) {
                        Ok(copy) => kept.extend(copy),
                        Err(error) => {
                            self.changed(id);
                            return Err(error);
                        }
                    }
                    let (args, ahead) = {
                        let tree = sync.tree();
                        // The files' whole version: source, properties, attributes, tags and refs.
                        let (differs, missing): (Vec<String>, Vec<String>) =
                            (of(DivergenceKind::Differs).collect(), of(DivergenceKind::FilesOnly).collect());
                        let updated: Vec<Value> = differs.iter().filter_map(|id| tree.file_update(id)).collect();
                        let added: Vec<Value> =
                            missing.iter().flat_map(|id| tree.subtree(id)).map(|added| added.to_json()).collect();
                        let refs: Vec<Value> =
                            tree.use_files_refs(&differs, &missing).iter().map(SetRef::to_json).collect();
                        let discard: Vec<String> = of(DivergenceKind::StudioOnly).collect();
                        // Built from the tree as it is now, which may have moved on since the Studio's
                        // hydrate: the patches it still gets up to now then skip what this gives it.
                        let at = self.lock().bridges.get(&bridge).and_then(|b| b.sync.at);
                        let ahead = at.filter(|at| *at < tree.revision()).map(|_| Ahead::of(&tree, &missing));
                        let args = json!({ "keep": "files", "updated": updated, "added": added, "refs": refs,
                            "discard": discard });
                        (args, ahead)
                    };
                    // Studio takes in every model at once: a missing map can take a while.
                    let megabytes = args.to_string().len() / (1024 * 1024);
                    let timeout = COMMAND_TIMEOUT + RESOLVE_PER_MEGABYTE * megabytes as u32;
                    let done = self.link.run(bridge, "resolve", args, timeout).map(drop);
                    // Still choosing, so no patch went out meanwhile: the next is the one after `at`.
                    if let (Ok(()), Some(mut ahead)) = (&done, ahead)
                        && let Some(b) = self.lock().bridges.get_mut(&bridge)
                    {
                        if let Some(before) = b.sync.ahead.take() {
                            ahead.added.extend(before.added.iter().cloned());
                        }
                        b.sync.ahead = Some(Arc::new(ahead));
                    }
                    done
                }
                Keep::Studio => {
                    // Studio sends its side as edits, written only once its Studio stops choosing (the
                    // answer carrying the command turns writeback on) and they are off the list.
                    let choosing = self.settle(bridge, &items);
                    let send: Vec<String> = of(DivergenceKind::Differs).collect();
                    let extra: Vec<String> = of(DivergenceKind::StudioOnly).collect();
                    let count = send.len() + extra.len();
                    let sent = if count == 0 {
                        Ok(())
                    } else if let Some(timeout) = keep_studio_timeout(count, started.elapsed()) {
                        let args = json!({ "keep": "studio", "send": send, "extra": extra });
                        self.link.run(bridge, "resolve", args, timeout).map(drop)
                    } else {
                        Err(format!(
                            "Kept Studio for {resolved} differences. Check sync status and resolve the remaining \
                             Studios separately to stay within the time limit."
                        ))
                    };
                    // Files Studio lacks go only once Studio has kept its side.
                    let sent = sent.and_then(|()| {
                        let removed: Vec<Change> =
                            of(DivergenceKind::FilesOnly).map(|id| Change::Removed { id }).collect();
                        if !removed.is_empty() {
                            self.write_changes(id, &sync, sync.tree(), &removed, None, Vec::new())?;
                        }
                        Ok(())
                    });
                    if sent.is_err() {
                        self.unsettle(bridge, &items, choosing);
                    }
                    sent
                }
            };
            if let Err(error) = done {
                self.changed(id);
                return Err(error);
            }
            self.settle(bridge, &items);
            self.list_the_rest(bridge);
            self.link.nudge(bridge);
            resolved += items.len();
        }
        self.changed(id);
        let side = if keep == Keep::Files { "the files" } else { "Studio" };
        let mut message = format!("Resolved {resolved} in favor of {side}");
        if left > 0 {
            message.push_str(&format!("; {left} only in files stay listed (resolve each to delete its files)"));
        }
        for copy in kept {
            message.push_str(&format!("; the scripts Studio had are in {}", copy.display()));
        }
        Ok(message)
    }

    /// Before Use files replaces scripts in a bridge's Studio, keep them as an rbxm in the target's
    /// journal: Studio's undo does not bring back a script's Source. Answers where, None when no
    /// script differs or the bridge cannot copy instances (before bridge 15). A copy that fails
    /// stops Use files, so nothing is lost unkept.
    fn keep_studio_scripts(
        &self,
        id: &TargetId,
        bridge: u64,
        sync: &Arc<WatchedTree>,
        items: &[Divergence],
    ) -> Result<Option<PathBuf>, String> {
        use base64::Engine as _;
        let scripts: Vec<&Divergence> = {
            let tree = sync.tree();
            let script = |d: &&Divergence| d.key.split_once(':').is_some_and(|(_, id)| tree.source(id).is_some());
            items.iter().filter(|d| d.kind == DivergenceKind::Differs).filter(script).collect()
        };
        let copies = self.lock().bridges.get(&bridge).and_then(|b| b.status.bridge).is_some_and(|v| v >= ROJO_BRIDGE);
        if scripts.is_empty() || !copies {
            return Ok(None);
        }
        let failed = |e: String| format!("Could not keep a copy of Studio's scripts first, so nothing changed: {e}");
        let roots: Vec<Vec<String>> = scripts.iter().map(|d| hangar_core::path_names(&d.instance)).collect();
        let upload = self.run_for_upload(bridge, "capture", json!({ "roots": roots })).map_err(failed)?;
        let data = upload.get("data").and_then(Value::as_str).unwrap_or_default();
        if data.is_empty() {
            return Ok(None);
        }
        let model = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| failed(e.to_string()))?;
        let journal = self.lock().targets.get(id).map(|t| self.journal(id, t)).ok_or_else(|| missing(id))?;
        let replaced = |d: &&Divergence| format!("Use files replaced {} in Studio", d.instance);
        let lines: Vec<String> = scripts.iter().map(replaced).collect();
        hangar_sync::keep_in_journal(&journal, "studio-scripts.rbxm", &model, &lines)
            .map(Some)
            .map_err(|e| failed(e.to_string()))
    }

    /// Resolve every divergence of one bridge's Studio: the widget's Use files and Keep Studio
    /// (which leaves the files Studio lacks, as `resolve` with no keys does).
    pub(crate) fn resolve_bridge(&self, bridge: u64, keep: Keep) -> Result<String, String> {
        let (target, keys) = {
            let state = self.lock();
            let b = state.bridges.get(&bridge).ok_or("This Studio is not connected")?;
            let target = b.target.clone().ok_or("This Studio's place does not sync")?;
            (target, b.diverged.iter().map(|d| d.key.clone()).collect::<Vec<_>>())
        };
        if keys.is_empty() {
            return Ok("Nothing to resolve".into());
        }
        self.resolve_keys(&target, &keys, keep, true)
    }

    /// Take resolved divergences off a bridge's list and end its choosing. Answers whether it was
    /// choosing, for `unsettle`.
    fn settle(&self, bridge: u64, items: &[Divergence]) -> bool {
        let mut state = self.lock();
        let Some(b) = state.bridges.get_mut(&bridge) else { return false };
        let resolved: HashSet<&str> = items.iter().map(|i| i.key.as_str()).collect();
        b.diverged.retain(|d| !resolved.contains(d.key.as_str()));
        std::mem::take(&mut b.sync.choosing)
    }

    /// Once a bridge's listed divergences are resolved (bar files-only ones Keep Studio leaves),
    /// match its Studio again when its hydrate listed only the first ones, so the rest are listed.
    fn list_the_rest(&self, bridge: u64) {
        let mut state = self.lock();
        let Some(b) = state.bridges.get_mut(&bridge) else { return };
        if b.sync.capped && b.diverged.iter().all(|d| d.kind == DivergenceKind::FilesOnly) {
            (b.sync.at, b.sync.capped) = (None, false);
        }
    }

    /// Put back what `settle` took, after Studio failed to resolve.
    fn unsettle(&self, bridge: u64, items: &[Divergence], choosing: bool) {
        let mut state = self.lock();
        let Some(b) = state.bridges.get_mut(&bridge) else { return };
        let listed: HashSet<&str> = b.diverged.iter().map(|d| d.key.as_str()).collect();
        let back: Vec<Divergence> = items.iter().filter(|i| !listed.contains(i.key.as_str())).cloned().collect();
        b.diverged.extend(back);
        b.sync.choosing |= choosing;
    }

    /// Flush the target's watcher, then wait (`timeout` at most) until the Studio a call uses (see
    /// `edit_bridge`) has applied the target's latest revision. Answers that revision; errors name
    /// why that Studio has not, such as Team Create's lock or the place rules keeping it from
    /// syncing. The target's other Studios show in its status.
    pub fn sync_barrier(&self, id: &TargetId, timeout: Duration) -> Result<u64, String> {
        let sync = {
            let state = self.lock();
            let target = state.targets.get(id).ok_or_else(|| missing(id))?;
            let Some(sync) = &target.hangar else { return Ok(target.revision) };
            Arc::clone(sync)
        };
        sync.settle();
        drop(sync);
        self.wait_until(timeout, || !matches!(self.synced_revision(id), Ok(None)));
        match self.synced_revision(id)? {
            Some(revision) => Ok(revision),
            None => {
                let bridge = self.call_bridge(id).ok().flatten();
                let (revision, at) = {
                    let state = self.lock();
                    let revision = state.targets.get(id).map_or(0, |t| t.revision);
                    let bridge = bridge.and_then(|bridge| state.bridges.get(&bridge));
                    (revision, bridge.and_then(|b| studio_sync(b, revision).applied))
                };
                let at = at.map_or("none yet".into(), |at| at.to_string());
                Err(format!(
                    "{id}'s Studio has not applied revision {revision} after {} seconds (it has applied {at}). Its \
                     Output may say why.",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// Whether the Studio a call uses (see `edit_bridge`) has applied its syncing target's latest
    /// revision: Ok(true) yes (or nothing is sent to wait for), Ok(false) not yet, Err why it cannot.
    pub fn synced(&self, id: &TargetId) -> Result<bool, String> {
        self.synced_revision(id).map(|revision| revision.is_some())
    }

    // Sample the applied revision and the target's revision together. A concurrent
    // save must not make a barrier report a newer revision than the one it checked.
    fn synced_revision(&self, id: &TargetId) -> Result<Option<u64>, String> {
        let bridge = self.call_bridge(id)?;
        let state = self.lock();
        let target = state.targets.get(id).ok_or_else(|| missing(id))?;
        let Some(b) = bridge.and_then(|bridge| state.bridges.get(&bridge)) else { return Ok(Some(target.revision)) };
        if target.hangar.is_none() || target.protected {
            return Ok(Some(target.revision));
        }
        if let Some(why) = b.excluded() {
            return Err(format!("{id}'s Studio does not sync: {why}"));
        }
        let studio = studio_sync(b, target.revision);
        match studio.problem {
            Some(problem) => Err(format!("{id}'s Studio {problem}")),
            None => Ok((studio.applied >= Some(target.revision)).then_some(target.revision)),
        }
    }

    /// What the Studio a call uses keeps as its own when it did not open Hangar's build of the files
    /// (see `kept_note`), said once a Studio: for the sync barrier's reply.
    pub fn kept_once(&self, id: &TargetId) -> Option<String> {
        let bridge = self.call_bridge(id).ok().flatten()?;
        let mut guard = self.lock();
        let state = &mut *guard;
        let target = state.targets.get(id).filter(|t| t.hangar.is_some())?;
        let b = state.bridges.get_mut(&bridge).filter(|b| b.syncs() && !b.built && !b.sync.told_kept)?;
        let note = kept_note(&target.unscriptable)?;
        b.sync.told_kept = true;
        Some(note)
    }

    /// The Edit bridge a call uses (see `edit_bridge`); None when none reports and the call aims at
    /// none.
    fn call_bridge(&self, id: &TargetId) -> Result<Option<u64>, String> {
        match self.edit_bridge(id) {
            Ok(bridge) => Ok(Some(bridge)),
            Err(_) if AIMED.with(Cell::get).is_none() => Ok(None),
            Err(error) => Err(error),
        }
    }

    // ------------------------------------------------------------- Studio tools

    /// The target's Edit-mode bridge, if one reports: the one this thread aims at (see `aimed`),
    /// else its first.
    pub fn edit_bridge(&self, id: &TargetId) -> Result<u64, String> {
        let state = self.lock();
        let mut bridges = state.bridges_of(id, Context::Edit, &self.link).into_iter().map(|(bridge, _)| bridge);
        match AIMED.with(Cell::get) {
            Some(aimed) => bridges.find(|bridge| *bridge == aimed).ok_or_else(|| {
                format!("The Studio you picked (number {aimed}) is no longer connected for {id}. Pick one again.")
            }),
            None => bridges.next().ok_or_else(|| format!("No Studio with Hangar's bridge is connected for {id}")),
        }
    }

    /// Whether a command for `bridge` is still running.
    pub fn busy(&self, bridge: u64) -> bool {
        self.link.busy(bridge)
    }

    fn command(&self, id: &TargetId, action: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        self.link.run(self.edit_bridge(id)?, action, args, timeout)
    }

    /// The bridge in the server of the playtest running in the Studio a call uses (see
    /// `edit_bridge`), never another Studio's that shares the target.
    fn server_bridge(&self, id: &TargetId) -> Result<u64, String> {
        let edit = self.call_bridge(id)?;
        let state = self.lock();
        let found = state.server_of(id, edit, &self.link).map(|(bridge, _)| bridge);
        found.ok_or_else(|| no_playtest(id))
    }

    /// The playtest running in the Studio a call uses (see `edit_bridge`).
    pub fn playtest(&self, id: &TargetId) -> Result<Option<Playtest>, String> {
        let edit = self.call_bridge(id)?;
        Ok(self.lock().playtest(id, edit, &self.link))
    }

    /// Run Luau in the target's Studio with plugin permissions: in Edit mode, once every file change
    /// has synced (see `sync_barrier`), or in a running playtest's server or client, there among the
    /// game's scripts with `game`, stopped once it runs past `call.limit()`. Answers {"success",
    /// "returnValue", "output"}: what it returned and printed, and `wrote` (a `StudioWrite`) when
    /// two-way sync wrote files for its edits.
    pub fn run_luau(&self, id: &TargetId, call: &RunLuau) -> Result<Value, String> {
        let context = crate::context(call.context);
        let mut args = json!({ "code": call.code });
        if call.game {
            args["game"] = json!(true);
        }
        if context == Context::Client {
            args["client"] = client(call.player.as_deref());
        }
        let version = if call.game { CLIENT_BRIDGE } else { 0 };
        let (bridge, unsynced) = self.bridge_for(id, context, version, "Luau", false)?;
        let (reply, wrote) = self.run_writing(bridge, "luau", args, call.limit());
        let mut reply = reply?;
        if let Some(object) = reply.as_object_mut() {
            if let Some(wrote) = wrote {
                object.insert("wrote".into(), json!(wrote));
            }
            if let Some(unsynced) = unsynced {
                object.insert("unsynced".into(), json!(unsynced));
            }
        }
        Ok(reply)
    }

    /// Run one of Hangar MCP's Studio tools (Tools.luau, bridge 8) in the target's Studio, as
    /// `run_luau` runs Luau: `tool` names it, `args` are its arguments. Answers its result, with
    /// each synced instance's `id` swapped for the file it comes from, `unsynced` when a tool that
    /// only reads ran without the latest file edits (see `bridge_for`), and what two-way sync wrote
    /// for its edits.
    pub fn studio(
        &self,
        id: &TargetId,
        tool: &str,
        args: Value,
        context: Context,
    ) -> Result<(Value, Option<StudioWrite>), String> {
        let mut args = match args {
            Value::Object(args) => args,
            Value::Null => Map::new(),
            _ => return Err("A Studio tool's arguments are an object".into()),
        };
        let changes = CHANGE_TOOLS.contains(&tool);
        let (bridge, unsynced) = self.bridge_for(id, context, tool_bridge(tool, &args), "This Studio tool", changes)?;
        // A client is named as the server's bridge passes the tool on to it.
        let player = args.remove("player");
        if context == Context::Client {
            args.insert("client".into(), client(player.as_ref().and_then(Value::as_str)));
        }
        args.insert("tool".into(), Value::String(tool.into()));
        // A saved model is too large for a poll, so the bridge posts it. So is a MicroProfiler
        // capture, which Edit mode and a server post with their summary, and a server a client's,
        // read from it in parts (a dump's summary comes back alone).
        let note = |mut reply: Value| {
            if let (Some(unsynced), Some(object)) = (&unsynced, reply.as_object_mut()) {
                object.insert("unsynced".into(), json!(unsynced));
            }
            reply
        };
        let starts = args.get("record").is_some_and(|record| record == "start");
        let posts = tool == "microprofiler" && !args.contains_key("data") && !starts;
        if tool == "save" || posts {
            let timeout = if posts { PROFILE_TIMEOUT } else { EXPORT_TIMEOUT };
            let upload = self.run_for_upload_within(bridge, "tool", Value::Object(args), timeout);
            return Ok((note(upload.map_err(|error| self.unknown_to_old(bridge, error))?), None));
        }
        let timeout = if tool == "generate" { GENERATE_TIMEOUT } else { LUAU_TIMEOUT };
        let (reply, wrote) = self.run_writing(bridge, "tool", Value::Object(args), timeout);
        let mut reply = reply.map_err(|error| self.unknown_to_old(bridge, error))?;
        let sync = self.lock().targets.get(id).and_then(|t| t.hangar.clone());
        files_for_ids(&mut reply, sync.as_ref().map(|sync| sync.tree()).as_deref());
        Ok((note(reply), wrote))
    }

    /// The answer to a command whose caller stopped waiting while Studio ran it (see `Link::collect`),
    /// once Studio gives it within `wait`: {"action", "tool", "result"}, the result as `run_luau`
    /// (a `LuauResult`) or `studio` answer it, without what two-way sync wrote for it.
    pub fn late(&self, id: &TargetId, command: u64, wait: Duration) -> Result<Value, String> {
        let (ran, result) = match self.link.collect(command, wait) {
            Some(Late::Answered(ran, result)) => (ran, result),
            Some(Late::Running) => {
                return Err(format!(
                    "Studio has not answered command {command} yet. Call wait with command {command} again to keep \
                     waiting."
                ));
            }
            None => {
                return Err(format!(
                    "Hangar keeps no answer for command {command}: it was collected already, or its caller stopped \
                     waiting more than {} minutes ago.",
                    KEPT.as_secs() / 60
                ));
            }
        };
        let (mut result, mut uploads) = result?;
        // A large result was posted (see `run_for_upload`).
        if let Some(upload) = uploads.pop() {
            result = upload;
        }
        let result = match ran.action.as_str() {
            "luau" => json!(crate::luau_result(Ok(result))),
            _ => {
                let sync = self.lock().targets.get(id).and_then(|t| t.hangar.clone());
                files_for_ids(&mut result, sync.as_ref().map(|sync| sync.tree()).as_deref());
                result
            }
        };
        Ok(json!({ "action": ran.action, "tool": ran.args.get("tool"), "result": result }))
    }

    /// The bridge Luau and Studio tools run on: the target's Edit Studio, once every file change has
    /// synced, or the server of the playtest running in it, which passes a client's on. Fails at
    /// once when that bridge is older than `version`, which `what` needs. In Edit mode a change
    /// (`changes`) fails with the sync barrier; anything else runs anyway and answers why Studio may
    /// lack the latest file edits, so an agent can still look into a sync that is stuck.
    fn bridge_for(
        &self,
        id: &TargetId,
        context: Context,
        version: u32,
        what: &str,
        changes: bool,
    ) -> Result<(u64, Option<String>), String> {
        let (bridge, version) = match context {
            Context::Edit => (self.edit_bridge(id)?, version),
            Context::Server => (self.server_bridge(id)?, version),
            Context::Client => (self.server_bridge(id)?, version.max(CLIENT_BRIDGE)),
        };
        let what = if context == Context::Client { format!("{what} in a client") } else { what.to_string() };
        self.require(bridge, version, &what)?;
        if context != Context::Edit {
            return Ok((bridge, None));
        }
        // A Studio that takes no file changes has none to wait for, so even a change runs there.
        let excluded = {
            let state = self.lock();
            let syncs = state.targets.get(id).is_some_and(|t| t.hangar.is_some());
            state.bridges.get(&bridge).and_then(Bridge::excluded).filter(|_| syncs)
        };
        if let Some(why) = excluded {
            return Ok((bridge, Some(format!("This Studio does not sync files: {why}."))));
        }
        match self.sync_barrier(id, SYNC_TIMEOUT) {
            Ok(_) => Ok((bridge, None)),
            Err(problem) if changes => Err(problem),
            Err(problem) => Ok((bridge, Some(format!("Studio may not have your latest file edits: {problem}")))),
        }
    }

    /// Run a command on `bridge`, with what two-way sync wrote for the edits it made. A bridge 8
    /// sends its edits before it answers and runs one command at a time, so what was collected when
    /// the answer comes is this command's, even with others for the bridge waiting their turn.
    fn run_writing(
        &self,
        bridge: u64,
        action: &str,
        args: Value,
        timeout: Duration,
    ) -> (Result<Value, String>, Option<StudioWrite>) {
        self.lock().writes.entry(bridge).or_default().0 += 1;
        let reply = self.link.run(bridge, action, args, timeout);
        let mut state = self.lock();
        let Some((calls, collected)) = state.writes.get_mut(&bridge) else { return (reply, None) };
        let wrote = std::mem::take(collected);
        *calls -= 1;
        if *calls == 0 {
            state.writes.remove(&bridge);
        }
        (reply, Some(wrote).filter(|w| !w.files.is_empty() || !w.skipped.is_empty()))
    }

    /// Start a playtest in the target's Studio once every file change has synced. Returns once its
    /// server's bridge reports, so Luau can run there, or as soon as Studio says it could not start
    /// one (bridge 20) or closes.
    pub fn start_playtest(&self, id: &TargetId, mode: Playtest) -> Result<(), String> {
        let args = match mode {
            Playtest::Play => json!({ "mode": "play" }),
            Playtest::Run => json!({ "mode": "run" }),
            Playtest::Multiplayer(players) => json!({ "mode": "multi", "players": players }),
        };
        let edit = self.edit_bridge(id)?;
        let (playing, excluded) = {
            let state = self.lock();
            (state.playtest(id, Some(edit), &self.link).is_some(), state.bridges.get(&edit).and_then(Bridge::excluded))
        };
        if playing {
            return Err(format!("A playtest already runs in {id}'s Studio. End it first with playtest stop."));
        }
        // A Studio that takes no file changes has none to wait for.
        if excluded.is_none() {
            self.sync_barrier(id, SYNC_TIMEOUT)?;
        }
        // A server still reporting from an earlier playtest is not this one's, nor is the server of
        // another Studio's playtest on the same target.
        let servers = |server: &Self| -> HashSet<u64> {
            let state = server.lock();
            let studio = state.bridges.get(&edit).and_then(|b| b.pid);
            let found = state.bridges_of(id, Context::Server, &server.link).into_iter();
            found.filter(|(_, b)| b.plays_in(studio)).map(|(bridge, _)| bridge).collect()
        };
        let earlier = servers(self);
        self.link.run(edit, "playtest", args, COMMAND_TIMEOUT)?;
        let outcome = || -> Option<Result<(), String>> {
            if servers(self).difference(&earlier).next().is_some() {
                return Some(Ok(()));
            }
            let state = self.lock();
            let Some(found) = state.bridges.get(&edit).filter(|b| live(edit, b, &self.link)) else {
                return Some(Err(format!("{id}'s Studio closed before its playtest's server reported")));
            };
            let error = found.status.playtest_error.as_ref()?;
            Some(Err(format!("Studio did not start it: {error}")))
        };
        self.wait_until(PLAYTEST_TIMEOUT, || outcome().is_some());
        outcome().unwrap_or_else(|| {
            Err(format!(
                "The playtest in {id}'s Studio did not report its server within {} seconds. It may still be \
                 starting: playtest status shows when it is up, and playtest stop ends it then. Studio's Output may \
                 say why.",
                PLAYTEST_TIMEOUT.as_secs()
            ))
        })
    }

    /// End the playtest running in the target's Studio, through the bridge in its server. Returns
    /// once its Studio reports the playtest over. Commands the server is running or has waiting go
    /// first, and a bridge stops one that runs past its time, so stop waits as long as they may take.
    pub fn stop_playtest(&self, id: &TargetId) -> Result<(), String> {
        let edit = self.call_bridge(id)?;
        let server = self.server_bridge(id).map_err(|error| {
            let playing = edit.and_then(|edit| Some(self.lock().bridges.get(&edit)?.status.playtest.is_some()));
            match playing {
                Some(true) => format!(
                    "The playtest in {id}'s Studio runs, but its server stopped answering (paused at a breakpoint, \
                     or frozen). Show that Studio and press Stop there, or close the lane."
                ),
                _ => error,
            }
        })?;
        self.link.run(server, "stop", json!({}), COMMAND_TIMEOUT + self.link.backlog(server))?;
        // It is ending; a playtest started next must not find it while it still counts as live. A
        // command another call sent it never answers, so it fails now, as when the playtest ends
        // in Studio (see `report_bridge`).
        self.lock().bridges.remove(&server);
        self.link.abandon(server, PLAYTEST_ENDED);
        let stopped = self.wait_until(STOP_TIMEOUT, || self.lock().playtest(id, edit, &self.link).is_none());
        stopped.then_some(()).ok_or_else(|| {
            format!(
                "{id}'s Studio was told to stop its playtest but is not back in Edit mode after {} seconds. It may \
                 still be ending: playtest status shows when it is over. A game:BindToClose handler that yields \
                 holds a playtest open until it returns.",
                STOP_TIMEOUT.as_secs()
            )
        })
    }

    /// The target's Studio Output for `read`, oldest first: of the lines after its `after` at least
    /// as severe as its `level`, the newest `limit` (the oldest with `oldest`), and `next`, the
    /// `after` for the next read. Warnings and errors outlast other lines (PROBLEMS_CAP), so a
    /// game that prints a lot never pushes out its first errors. Only the lines of the Studio a call
    /// uses (see `edit_bridge`) and its playtest, while another Studio shares the target.
    pub fn output(&self, id: &TargetId, read: &ReadOutput) -> Result<OutputPage, String> {
        let since = read.after.unwrap_or(0);
        let level = read.level.unwrap_or(Level::Output);
        let count = read.limit.unwrap_or(OUTPUT_READ).clamp(1, OUTPUT_READ_MAX) as usize;
        let edit = self.call_bridge(id)?;
        let state = self.lock();
        let target = state.targets.get(id).ok_or_else(|| missing(id))?;
        let studio = edit.and_then(|edit| state.bridges.get(&edit)?.pid);
        let theirs = |line: &OutputLine| studio.is_none() || line.studio.is_none() || line.studio == studio;
        let needle = read.contains.as_deref().map(str::to_lowercase);
        let holds = |line: &OutputLine| needle.as_ref().is_none_or(|needle| line.text.to_lowercase().contains(needle));
        let next = target.output.back().map_or(since, |line| line.seq.max(since));
        if next == since {
            return Ok(OutputPage { lines: Vec::new(), next });
        }
        // Evicted warnings precede every line still in output. Seek past the cursor
        // before filtering and clone only the requested page, in chronological order.
        let problems = target.problems.partition_point(|line| line.seq <= since);
        let output = target.output.partition_point(|line| line.seq <= since);
        let matching = target
            .problems
            .range(problems..)
            .chain(target.output.range(output..))
            .filter(|line| line.level >= level && theirs(line) && holds(line));
        let lines = if read.oldest {
            matching.take(count).cloned().collect()
        } else {
            let mut lines: Vec<_> = matching.rev().take(count).cloned().collect();
            lines.reverse();
            lines
        };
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

    /// Fails with what to do when a bridge counts as older than `version` (see `effective_version`),
    /// which `what` needs.
    fn require(&self, bridge: u64, version: u32, what: &str) -> Result<(), String> {
        self.require_by(bridge, version, what, |status| status.bridge)
    }

    /// `require`, with the version a bridge counts as read from what it reports by `loaded`.
    fn require_by(
        &self,
        bridge: u64,
        version: u32,
        what: &str,
        loaded: fn(&Reported) -> Option<u32>,
    ) -> Result<(), String> {
        let state = self.lock();
        let b = state.bridges.get(&bridge).ok_or("That Studio's Hangar bridge is gone")?;
        match loaded(&b.status).unwrap_or(0) < version {
            true => Err(format!(
                "{what} needs Hangar bridge {version}; this Studio runs {}. {UPDATE_BRIDGE}",
                b.status.runs()
            )),
            false => Ok(()),
        }
    }

    /// A command's error, said as the old bridge it is when an older bridge did not know the
    /// command (a tool added after it).
    fn unknown_to_old(&self, bridge: u64, error: String) -> String {
        let loaded = self.lock().bridges.get(&bridge).map(|b| b.status.clone());
        let unknown = error.starts_with("Unknown Studio tool") || error.starts_with("Unknown Hangar bridge action");
        match loaded {
            Some(loaded) if unknown && loaded.bridge.unwrap_or(0) < crate::plugin::BRIDGE_VERSION => format!(
                "This Studio runs Hangar {}, older than this Hangar's ({error}). {UPDATE_BRIDGE}",
                loaded.runs()
            ),
            _ => error,
        }
    }

    /// The file behind the script Studio names `full_name` in a target's Output, when the target
    /// syncs and the script comes from a Luau file.
    pub fn script_file(&self, id: &TargetId, full_name: &str) -> Option<PathBuf> {
        let sync = self.lock().targets.get(id)?.hangar.clone()?;
        let tree = sync.tree();
        let file = tree.owner_of_full_name(full_name)?;
        let luau = file.extension().is_some_and(|ext| ext == "luau" || ext == "lua");
        luau.then(|| file.to_path_buf())
    }

    /// A bridge's large result, posted to /upload (see `run_for_upload`): kept for the command it
    /// runs, while someone waits on that.
    pub(crate) fn upload(&self, bridge: u64, upload: Value) {
        self.link.upload(bridge, upload);
    }

    /// Run a command whose result is too large for a poll: the bridge posts it to /upload, then
    /// answers the command.
    fn run_for_upload(&self, bridge: u64, action: &str, args: Value) -> Result<Value, String> {
        self.run_for_upload_within(bridge, action, args, EXPORT_TIMEOUT)
    }

    /// `run_for_upload`, waiting up to `timeout`.
    fn run_for_upload_within(
        &self,
        bridge: u64,
        action: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (_, mut uploads) = self.link.run_uploading(bridge, action, args, timeout)?;
        uploads.pop().ok_or_else(|| "Studio did not send its result".to_string())
    }

    /// Make a Rojo project named `name` in `folder` (missing or empty) from the place open in the
    /// Studio of `bridge` (see `studios`): its containers' children, written as two-way sync
    /// would write them, and a default.project.json. Terrain and service properties stay in Studio.
    pub fn import(&self, bridge: u64, folder: &Path, name: &str) -> Result<hangar_sync::Imported, String> {
        if std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err(format!("{} is not empty; import into an empty folder", folder.display()));
        }
        hangar_sync::import(folder, name, &self.export(bridge)?)
    }

    /// The containers of the place open in the Studio of `bridge`, with every child Studio can
    /// serialize and each service's own properties, all but Terrain.
    pub fn export(&self, bridge: u64) -> Result<Vec<ImportRoot>, String> {
        self.export_all(bridge).map(|(roots, _)| roots)
    }

    /// `export`, with the full names of the children Studio could not serialize, which are missing.
    pub fn export_all(&self, bridge: u64) -> Result<(Vec<ImportRoot>, Vec<String>), String> {
        self.require(bridge, PLAYTEST_BRIDGE, "Import place")?;
        let (reply, mut uploads) = self.link.run_uploading(bridge, "export", json!({}), EXPORT_TIMEOUT)?;
        let export = uploads.pop().ok_or("Studio did not send its result")?;
        let skipped = reply.get("skipped").and_then(Value::as_array);
        let skipped = skipped.into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        Ok((export_roots(&export)?, skipped))
    }

    /// What `export` leaves out of Workspace in the Studio of `bridge`, as a model of one Folder: all of
    /// Terrain as a TerrainRegion with its Corner, as `studio_only` saves a changed one, what is inside
    /// Terrain, and the Cameras;
    /// None without any. Fails when that is over 22 MB.
    pub fn terrain_and_cameras(&self, bridge: u64) -> Result<Option<Vec<u8>>, String> {
        use base64::Engine as _;
        let luau = |code: &str| self.link.run(bridge, "luau", json!({ "code": code }), LUAU_TIMEOUT);
        let copied = luau(COPY_REST)?;
        if copied.get("returnValue") != Some(&Value::Bool(true)) {
            return Ok(None);
        }
        let args = json!({ "tool": "save", "paths": [format!("CoreGui/{COPIED_REST}")] });
        let saved = self.run_for_upload(bridge, "tool", args);
        let _ = luau(&format!("game.CoreGui.{COPIED_REST}:Destroy()"));
        let saved = saved.map_err(|error| self.unknown_to_old(bridge, error))?;
        let data = saved.get("data").and_then(Value::as_str).ok_or("Studio did not send its Terrain")?;
        let model = base64::engine::general_purpose::STANDARD.decode(data);
        model.map(Some).map_err(|e| format!("Studio sent a damaged Terrain: {e}"))
    }

    /// Run `tool`, a Studio tool that only reads, in the Studio of `bridge` as it is, waiting for no sync.
    pub fn look(&self, bridge: u64, tool: &str, mut args: Value) -> Result<Value, String> {
        args["tool"] = json!(tool);
        let reply = self.link.run(bridge, "tool", args, COMMAND_TIMEOUT);
        reply.map_err(|error| self.unknown_to_old(bridge, error))
    }

    /// Ask the Rojo in the target's Studio for something (see `actions` in HangarRojo.luau).
    pub fn ask_rojo(&self, id: &TargetId, ask: &str) -> Result<(), String> {
        let bridge = self.edit_bridge(id)?;
        self.require(bridge, ROJO_BRIDGE, "This")?;
        self.link.run(bridge, "rojo", json!({ "ask": ask }), ROJO_TIMEOUT).map(drop)
    }

    /// Read the instances at `roots`, paths of names under the DataModel, from the target's Studio.
    pub fn capture(&self, id: &TargetId, roots: &[Vec<String>]) -> Result<Capture, String> {
        use base64::Engine as _;
        let bridge = self.edit_bridge(id)?;
        self.require(bridge, ROJO_BRIDGE, "Pull")?;
        let upload = self.run_for_upload(bridge, "capture", json!({ "roots": roots }))?;
        let mut capture: Capture =
            serde_json::from_value(upload).map_err(|e| format!("Studio sent an unreadable capture: {e}"))?;
        // Untrusted: only what was asked for may reach the files.
        if capture.entries.iter().any(|entry| !roots.contains(&entry.path)) {
            return Err("Studio sent instances the project does not sync".into());
        }
        capture.missing = hangar_core::rojo::clip(capture.missing);
        let model = base64::engine::general_purpose::STANDARD.decode(&capture.data);
        capture.model = model.map_err(|e| format!("Studio sent a damaged capture: {e}"))?;
        capture.data = String::new();
        Ok(capture)
    }

    /// Put a backup's copies back where they were, in the target's Studio: (restored, left out
    /// because their parent is gone).
    pub fn restore(&self, id: &TargetId, model: &[u8]) -> Result<(u64, u64), String> {
        use base64::Engine as _;
        let bridge = self.edit_bridge(id)?;
        self.require(bridge, ROJO_BRIDGE, "Restoring")?;
        let data = base64::engine::general_purpose::STANDARD.encode(model);
        let result = self.link.run(bridge, "restore", json!({ "data": data }), EXPORT_TIMEOUT)?;
        let count = |key: &str| result.get(key).and_then(Value::as_u64).unwrap_or(0);
        Ok((count("restored"), count("missing")))
    }

    /// What lives only in the Studio of `bridge`, an Edit-mode one, which no file holds: asked as
    /// Hangar closes a Studio (see `unsaved` in HangarBridge.luau). Asked again `since` an earlier
    /// capture's stamp just before the Studio ends, it answers `Unchanged`, or captures anew when an
    /// edit came meanwhile. A Studio Hangar does not sync now (Rojo, Argon, no sync) has its target's
    /// files read with `rules`, its place's, as its place file was built: its bridge tells what lives
    /// only there by their paths and classes (`mapped`), since its own map holds only what that build
    /// had, and its edits are checked against them. Fails on a bridge before UNSAVED_BRIDGE, which
    /// cannot say. Any build of it can, so an older one is asked too, and closing goes by what it
    /// reports (see `Unchecked`).
    pub fn studio_only(&self, bridge: u64, since: Option<u64>, rules: Dialect) -> Result<StudioOnly, String> {
        self.ask_unsaved(bridge, since, rules, false).map(|(found, _)| found)
    }

    /// Whether the place file open in the Studio of `bridge`, which nothing syncs, was edited there
    /// since it opened or `note_saved` last said it was saved. Counts undo steps and typing in
    /// scripts, not what `run_luau` changed. Fails when its bridge cannot say.
    pub fn edited(&self, bridge: u64) -> Result<bool, String> {
        let (edits, saved) = self.edits(bridge, json!({}))?;
        Ok(edits != saved)
    }

    /// Save the place file open in the Studio of `bridge` with `save`, and have its bridge count the
    /// edits made before that as saved (see `edited`).
    pub fn note_saved<T>(&self, bridge: u64, save: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        // Read first, so an edit made while it saves still counts as unsaved. A bridge that cannot
        // say only leaves closing to ask for `discard`.
        let before = self.edits(bridge, json!({}));
        let saved = save()?;
        if let Ok((edits, _)) = before {
            let _ = self.edits(bridge, json!({ "saved": edits }));
        }
        Ok(saved)
    }

    /// How many edits the Studio of `bridge` made, and how many its place file holds.
    fn edits(&self, bridge: u64, args: Value) -> Result<(u64, u64), String> {
        let reply = self.link.run(bridge, "edits", args, COMMAND_TIMEOUT);
        let reply = reply.map_err(|error| self.unknown_to_old(bridge, error))?;
        let count = |key: &str| reply.get(key).and_then(Value::as_u64);
        count("edits").zip(count("saved")).ok_or_else(|| "Studio did not say what was edited there".into())
    }

    /// Whether the Studio of `bridge` holds anything no file does, or cannot tell, as `studio_only`
    /// would capture it, asked without sending any of it: Hangar installs a waiting bridge update
    /// only while no Studio does (see `hangar_places::Engine::update_bridge`).
    pub fn holds_studio_only(&self, bridge: u64, rules: Dialect) -> Result<bool, String> {
        let (found, counted) = self.ask_unsaved(bridge, None, rules, true)?;
        Ok(match found {
            StudioOnly::Known(found) => {
                counted
                    || found.cleared
                    || found.edited.is_some()
                    || found.unchecked.is_some()
                    || !found.models.is_empty()
                    || !found.terrain.is_empty()
            }
            StudioOnly::Unknown | StudioOnly::Unchanged => true,
        })
    }

    /// How many Cameras are right under Workspace in the Studio of `bridge`; more than one when it
    /// cannot say. Only reads, so it is no edit.
    fn cameras(&self, bridge: u64) -> usize {
        let args = json!({ "tool": "search", "class": "Camera", "under": "Workspace", "limit": 50 });
        let found = self.link.run(bridge, "tool", args, COMMAND_TIMEOUT).ok();
        cameras_of(found.as_ref()).unwrap_or(usize::MAX)
    }

    /// `studio_only`, and whether the reply counted any model or Terrain. With `check`, a bridge of
    /// this build counts them and sends none; an older build ignores it and sends them all.
    fn ask_unsaved(
        &self,
        bridge: u64,
        since: Option<u64>,
        rules: Dialect,
        check: bool,
    ) -> Result<(StudioOnly, bool), String> {
        use base64::Engine as _;
        self.require_by(bridge, UNSAVED_BRIDGE, "Saving it", Reported::said)?;
        let (sync, project) = {
            let state = self.lock();
            let target = state.bridges.get(&bridge).and_then(|b| state.targets.get(b.target.as_ref()?));
            let project = target.and_then(|t| Some(t.folder.join(t.project_file.as_ref()?)));
            (target.and_then(|t| t.hangar.clone()), project)
        };
        // Files that do not load leave the bridge its own map, and each edit unwritten.
        let read = project.filter(|_| sync.is_none()).and_then(|project| Tree::open_as(&project, rules).ok());
        let mut args = Map::new();
        if let Some(since) = since {
            args.insert("since".into(), json!(since));
        }
        if let Some(tree) = &read {
            args.insert("mapped".into(), tree.shape());
        }
        if check {
            args.insert("check".into(), json!(true));
        }
        let (reply, uploads) = self.link.run_uploading(bridge, "unsaved", Value::Object(args), UNSAVED_TIMEOUT)?;
        if reply.get("known") != Some(&Value::Bool(true)) {
            return Ok((StudioOnly::Unknown, false));
        }
        if since.is_some() && reply.get("unchanged") == Some(&Value::Bool(true)) {
            return Ok((StudioOnly::Unchanged, false));
        }
        let published = reply.get("published") == Some(&Value::Bool(true));
        let cleared = reply.get("cleared") == Some(&Value::Bool(true));
        // Untrusted: a name in a sentence, kept short.
        const MAX_CHANGED: usize = 300;
        // An older build of the bridge leaves out `accounted`: closing then goes by what that build
        // reports, as it did then (see `Unchecked`). This one says false for a record an older
        // build left before an update reloaded it, which may have missed edits.
        let older = reply.get("accounted").is_none();
        let accounted = reply.get("accounted") == Some(&Value::Bool(true));
        let tracked = reply.get("tracked") == Some(&Value::Bool(true));
        let edits = reply.get("services").and_then(Value::as_array);
        let unchecked = older.then_some(match edits {
            Some(_) => Unchecked::Unwritten,
            None => Unchecked::UnwrittenAndServices,
        });
        let edits = edits.map(Vec::as_slice).unwrap_or_default();
        let clip = |what: &str| what.chars().take(MAX_CHANGED).collect::<String>();
        let text = |key: &str| reply.get(key).and_then(Value::as_str).map(clip);
        let edited = match (text("changed"), text("unwritten")) {
            (Some(what), _) if published => Some(Edited::First(what)),
            _ if older && published && !tracked => Some(Edited::Older),
            _ if !older && !accounted => Some(Edited::Untracked),
            // An older build names its first unwritten edit, unchecked.
            (_, Some(what)) => Some(Edited::Unwritten(what, NotWritten::Refused)),
            _ => match self.unwritten_edit(bridge, &reply, sync.as_ref(), read.as_ref()) {
                Some((what, why)) => Some(Edited::Unwritten(clip(&what), why)),
                None => {
                    let synced = sync.as_ref().map(|sync| sync.tree());
                    let files = synced.as_deref().or(read.as_ref());
                    Self::service_edit(edits, files).map(|what| Edited::Service(clip(&what)))
                }
            },
        };
        let decode = |data: &str| base64::engine::general_purpose::STANDARD.decode(data);
        let (mut models, mut terrain) = (Vec::new(), Vec::new());
        // Each post holds some of the models and Terrain's tiles, as many as one post takes.
        for mut upload in uploads {
            let groups = upload.get_mut("groups").map(Value::take).unwrap_or_default();
            // Absent or null when none came.
            let groups: Option<Vec<UnsavedModel>> =
                serde_json::from_value(groups).map_err(|e| format!("Studio sent unreadable models: {e}"))?;
            for mut model in groups.unwrap_or_default() {
                let data = std::mem::take(&mut model.data);
                model.model = decode(&data).map_err(|e| format!("Studio sent a damaged model: {e}"))?;
                models.push(model);
            }
            // A list of tiles, or one string from a bridge build before tiles.
            let tiles = match upload.get_mut("terrain").map(Value::take) {
                Some(Value::Array(tiles)) => tiles,
                Some(tile) if tile.is_string() => vec![tile],
                _ => Vec::new(),
            };
            for tile in tiles {
                let tile = tile.as_str().map(decode).ok_or_else(|| "Studio sent a damaged Terrain".to_string())?;
                terrain.push(tile.map_err(|e| format!("Studio sent a damaged Terrain: {e}"))?);
            }
        }
        // What the reply counts must all have arrived, or a post Hangar did not keep loses work.
        let counted = |key: &str| reply.get(key).and_then(Value::as_u64);
        let arrived = |key: &str, count: usize| counted(key).is_none_or(|n| n == count as u64);
        if !check && (!arrived("groups", models.len()) || !arrived("terrain", terrain.len())) {
            return Err("Not all of what lives only in Studio reached Hangar, so none was saved. Close again.".into());
        }
        // A build before tiles said `terrain` as true or false.
        let any = |key: &str| counted(key).is_some_and(|n| n > 0) || reply.get(key) == Some(&Value::Bool(true));
        let camera = |model: &UnsavedModel| {
            let Ok(dom) = hangar_sync::read_binary(&model.model) else { return false };
            let mut roots = dom.root().children().iter().filter_map(|root| dom.get_by_ref(*root));
            roots.any(|root| root.class.as_str() == "Camera")
        };
        if let Some(workspace) = models.iter_mut().find(|model| model.parent == "Workspace" && camera(model)) {
            workspace.cameras = self.cameras(bridge);
        }
        let stamp = reply.get("stamp").and_then(Value::as_u64);
        let known = Unsaved { models, terrain, cleared, references: Vec::new(), published, edited, unchecked, stamp };
        Ok((StudioOnly::Known(known), any("groups") || any("terrain")))
    }

    /// The first edit a bridge's `unsaved` reply lists as unwritten (`unwrittenEdits`, see
    /// UnwrittenOf in Sync.luau) that the files of its target do not hold now (see `Tree::holds`),
    /// with why two-way sync did not write it. The files are Hangar sync's tree `sync`, once a file
    /// written just before reached it, or else those `read` as the Studio closes; every edit counts
    /// with neither. Checked once, as the Studio closes. Instances the reply left unhashed
    /// (`unhashed`) are asked for in pages of `unwrittenOf`; one Studio does not answer for stays
    /// unchecked, so unwritten. Untrusted: an entry with no id is skipped.
    fn unwritten_edit(
        &self,
        bridge: u64,
        reply: &Value,
        sync: Option<&Arc<WatchedTree>>,
        read: Option<&Tree>,
    ) -> Option<(String, NotWritten)> {
        const MAX_INSTANCES: usize = 100_000;
        // As many as one `unwrittenOf` answers (MAX_HASHED in Sync.luau).
        const PAGE: usize = 500;
        let listed = reply.get("unwrittenEdits")?.as_array()?;
        if let Some(sync) = sync.filter(|_| !listed.is_empty()) {
            sync.settle();
        }
        // The first edit of `entries`, each with its instance as Studio has it, the files do not hold.
        let unheld = |entries: Vec<(&Value, StudioState)>| {
            // Taken once the server's lock is let go (see WatchedTree), and never across a command.
            let synced = sync.map(|sync| sync.tree());
            let tree = synced.as_deref().or(read);
            entries.into_iter().find_map(|(entry, studio)| {
                let id = entry.get("id")?.as_str()?;
                entry.get("edits")?.as_object()?.iter().find_map(|(key, edit)| {
                    let held = tree.is_some_and(|tree| tree.holds(id, key, &studio));
                    let why = match edit.get("why").and_then(Value::as_str) {
                        Some("unsent") => NotWritten::Unsent,
                        Some("unanswered") => NotWritten::Unanswered,
                        _ => NotWritten::Refused,
                    };
                    let what = edit.get("what").and_then(Value::as_str).unwrap_or(key.as_str());
                    (!held).then(|| (what.to_string(), why))
                })
            })
        };
        let unhashed = |entry: &&Value| entry.get("unhashed") == Some(&Value::Bool(true));
        let (rest, hashed): (Vec<&Value>, Vec<&Value>) = listed.iter().take(MAX_INSTANCES).partition(unhashed);
        if let Some(found) = unheld(hashed.into_iter().map(|entry| (entry, studio_state(entry))).collect()) {
            return Some(found);
        }
        rest.chunks(PAGE).find_map(|page| {
            let ids: Vec<&str> = page.iter().filter_map(|entry| entry.get("id")?.as_str()).collect();
            let answer = self.link.run(bridge, "unwrittenOf", json!({ "ids": ids }), UNSAVED_TIMEOUT);
            let answer = answer.unwrap_or_default();
            let entries = answer.get("entries").and_then(Value::as_array).into_iter().flatten();
            let mut states: HashMap<&str, StudioState> =
                entries.filter_map(|state| Some((state.get("id")?.as_str()?, studio_state(state)))).collect();
            let mut state = |entry: &Value| entry.get("id").and_then(Value::as_str).and_then(|id| states.remove(id));
            unheld(page.iter().map(|&entry| (entry, state(entry).unwrap_or_else(|| studio_state(entry)))).collect())
        })
    }

    /// The first of `edits`, the service edits a bridge's `unsaved` reply lists, as `Edited::Service`
    /// names it, that the `files` do not hold: another tool (Rojo, Argon) sets a service's values
    /// from them too. Checked by the service's `id` and `hashes` as the reply has them (see
    /// `Tree::holds`). Untrusted: entries that are not a service and a property or attribute are
    /// skipped.
    fn service_edit(edits: &[Value], files: Option<&Tree>) -> Option<String> {
        const MAX_EDITS: usize = 1000;
        edits.iter().take(MAX_EDITS).find_map(|edit| {
            let service = edit.get("service")?.as_str()?;
            let text = |key: &str| edit.get(key).and_then(Value::as_str);
            let (what, key) = match (text("property"), text("attribute")) {
                (Some(property), _) => (format!("{service} ({property})"), property.to_string()),
                (None, Some(attribute)) => (format!("{service} (attribute {attribute})"), format!("@{attribute}")),
                (None, None) => return None,
            };
            let held = files.zip(text("id")).is_some_and(|(tree, id)| tree.holds(id, &key, &studio_state(edit)));
            (!held).then_some(what)
        })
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

    /// Wait for the target's file changes to reach the Studio a call uses (see `sync_barrier`), for
    /// an Edit-mode render, which shows Studio as it is: a sync that cannot finish does not stop
    /// it, and the reply says so. None when Hangar does not sync the target.
    pub fn files_synced(&self, id: &TargetId) -> Option<FilesSynced> {
        let syncs = self.lock().targets.get(id).is_some_and(|t| t.hangar.is_some());
        syncs.then(|| match self.sync_barrier(id, SYNC_TIMEOUT) {
            Ok(_) => FilesSynced::Synced,
            Err(problem) => FilesSynced::Failed(problem),
        })
    }

    /// Render the target's Studio viewport to images in the data folder's renders (see `Render`):
    /// in Edit mode, once file changes have synced as far as they can, framed on what is at
    /// `instance` (a path as the other tools take it, "Workspace/Map/Door") or what the camera sees,
    /// or what a playtest client's player sees. With `seconds`, a storyboard of that span. A
    /// failure once Studio was asked is `RenderError::Studio`.
    pub fn render(&self, id: &TargetId, call: &Render) -> Result<Rendered, RenderError> {
        if call.records() || call.saved().is_some() {
            return Err("Only Hangar's app records or reads video, as it uses Windows' media".into());
        }
        if call.fullscreen {
            return Err("fullscreen is for a video; add video true, or record start".into());
        }
        let context = crate::context(call.context);
        // A storyboard's span and frames, each frame as wide as its column of the whole width.
        let storyboard = match (call.seconds, call.frames) {
            (None, Some(_)) => return Err("frames makes a storyboard over seconds; give seconds too".into()),
            (None, None) => None,
            (Some(_), _) if call.devices.as_ref().is_some_and(|devices| !devices.is_empty()) => {
                return Err("A storyboard shows one view over time, devices one image per device; ask for one".into());
            }
            (Some(seconds), frames) => {
                let frames = frames.unwrap_or(STORYBOARD_FRAMES).clamp(2, MAX_STORYBOARD_FRAMES);
                let width = call.width.unwrap_or(STORYBOARD_WIDTH).clamp(64, MAX_STORYBOARD_WIDTH);
                let each = width / crate::render::columns(frames as usize) as u32;
                Some((seconds.clamp(0.1, MAX_STORYBOARD_SECONDS), frames, each))
            }
        };
        let (version, what) =
            if storyboard.is_some() { (PROFILER_BRIDGE, "A storyboard") } else { (RENDER_BRIDGE, "Render") };
        match context {
            Context::Server => {
                return Err("A playtest's server has no viewport; render its client (context client)".into());
            }
            Context::Client if call.instance.is_some() => {
                return Err("instance frames a render in Edit mode; a client shows what its player sees".into());
            }
            _ => {}
        }
        let edit = self.edit_bridge(id)?;
        self.require(edit, version, what)?;
        let files = if context == Context::Edit { self.files_synced(id) } else { None };
        let instance = call.instance.as_deref();
        // Bridge 20 resolves `instance` as the other tools do; older ones take names split on "/".
        let path: Option<Vec<&str>> = instance.map(|i| i.split('/').filter(|n| !n.is_empty()).collect());
        let mut args = json!({ "path": path, "instance": instance, "width": call.width });
        if let Some(angle) = call.angle {
            if instance.is_none() {
                return Err("angle is where a render of instance looks from; give instance too".into());
            }
            self.require(edit, ANGLE_BRIDGE, "A render's angle")?;
            args["angle"] = json!(angle);
        }
        if let Some(devices) = &call.devices {
            args["devices"] = json!(devices);
        }
        if let Some((seconds, frames, each)) = storyboard {
            args["seconds"] = json!(seconds);
            args["frames"] = json!(frames);
            args["width"] = json!(each);
        }
        let upload = match context {
            Context::Client => {
                // The server and the kind of playtest both come from the Studio this render uses,
                // never from another Studio sharing the target.
                let (server, playtest) = {
                    let state = self.lock();
                    let server = state.server_of(id, Some(edit), &self.link).map(|(bridge, _)| bridge);
                    (server, state.playtest(id, Some(edit), &self.link))
                };
                let server = server.ok_or_else(|| no_playtest(id))?;
                args["client"] = client(call.player.as_deref());
                match playtest {
                    // A multiplayer client's Studio has no Edit mode to read its captures, so it reads
                    // its own with StudioCaptureService, which needs the user's permission, asked in
                    // Edit mode since a playtest cannot ask.
                    Some(Playtest::Multiplayer(_)) => {
                        if storyboard.is_some() {
                            return Err("A storyboard needs a solo playtest's client; render one image here".into());
                        }
                        let what = "Render in a multiplayer client";
                        self.require(server, CAPTURE_BRIDGE, what)?;
                        self.require(edit, CAPTURE_BRIDGE, what)?;
                        let allowed = self.link.run(edit, "allowScreenshots", json!({}), EXPORT_TIMEOUT);
                        if allowed.map_err(RenderError::Studio)?.get("allowed").and_then(Value::as_bool) == Some(false)
                        {
                            return Err(RenderError::Studio(
                                "Studio does not let Hangar's plugin take screenshots (refused when Studio asked, \
                                 or its screenshot setting is off), which a multiplayer client's render needs."
                                    .into(),
                            ));
                        }
                        args["own"] = json!(true);
                        self.run_for_upload(server, "render", args).map_err(RenderError::Studio)?
                    }
                    // A client captures but cannot read its captures; Edit mode in the same Studio reads them.
                    _ => {
                        self.require(server, version, what)?;
                        let width = args["width"].clone();
                        let taken =
                            self.link.run(server, "render", args, EXPORT_TIMEOUT).map_err(RenderError::Studio)?;
                        let captures = json!({ "captures": taken["captures"], "width": width });
                        self.run_for_upload(edit, "render", captures).map_err(RenderError::Studio)?
                    }
                }
            }
            _ => self.run_for_upload(edit, "render", args).map_err(RenderError::Studio)?,
        };
        let last = instance.and_then(|i| hangar_core::path_parts(i).pop());
        let last = last.or(call.player.as_deref()).unwrap_or("view");
        let name: String =
            last.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
        let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
        let folder = self.data_dir.join("renders");
        if storyboard.is_some() {
            let (image, board) =
                crate::render::storyboard(&folder, &format!("{name}-{at}"), &upload, call.format, call.quality)?;
            return Ok(Rendered { images: vec![image], files, storyboard: Some(board), video: None, window: None });
        }
        let images = crate::render::save(&folder, &format!("{name}-{at}"), &upload, call.format, call.quality)?;
        Ok(Rendered { images, files, storyboard: None, video: None, window: None })
    }

    /// The viewport's size in pixels in the Studio a call uses (see `edit_bridge`), which a video
    /// crops that Studio's window to; None when its bridge cannot say.
    pub fn viewport(&self, id: &TargetId) -> Option<(u32, u32)> {
        let size = self.command(id, "viewport", json!({}), COMMAND_TIMEOUT).ok()?;
        let side = |key: &str| {
            let side = size.get(key)?.as_f64().filter(|side| (1.0..=16384.0).contains(side))?;
            Some(side.round() as u32)
        };
        Some((side("width")?, side("height")?))
    }

    /// Have the Studio a call uses (see `edit_bridge`) play its sound even while another window has
    /// the focus, for `span` at most, or without one as the user set it again. Studio follows as it
    /// next gains or loses the focus. Answers whether its bridge could.
    pub fn hear(&self, id: &TargetId, span: Option<Duration>) -> bool {
        let args = json!({ "seconds": span.map(|span| span.as_secs_f64()) });
        self.command(id, "hear", args, COMMAND_TIMEOUT).is_ok()
    }

    /// Open the Luau file a bridge's synced script (`id`, its Hangar id) comes from in the user's
    /// editor, when the host does (see `Host::open_script`). `id` is untrusted: only a file Hangar
    /// sync maps an instance of that bridge's tree to can open, never a path it names.
    pub(crate) fn open_script(&self, bridge: u64, id: &str) -> bool {
        let sync = {
            let state = self.lock();
            let target = state.bridges.get(&bridge).and_then(|b| b.target.clone());
            target.and_then(|t| state.targets.get(&t)?.hangar.clone())
        };
        let Some(sync) = sync else { return false };
        let Some(owner) = sync.tree().owner(id).map(Path::to_path_buf) else { return false };
        // A script made by a folder's init file is owned by the folder.
        let file = match owner.is_dir() {
            true => std::fs::read_dir(&owner).ok().and_then(|entries| {
                let mut files = entries.flatten().map(|entry| entry.path());
                files.find(|path| path.is_file() && luau(path) && path.file_name().is_some_and(is_init))
            }),
            false => Some(owner).filter(|path| path.is_file() && luau(path)),
        };
        file.is_some_and(|file| self.host().open_script(&file))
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

    // ------------------------------------------------------------- the bridge port

    /// Have every Edit-mode bridge look at `Host::bridge_keeps_cursor` again, and every playtest
    /// server at `Host::keep_cursor`, as after its Studio was hidden or shown or the keep cursor
    /// choice changed. One whose answer changed hears at once.
    pub fn recheck_keep_cursor(&self) {
        let asks: Vec<u64> =
            self.lock().bridges.iter().filter(|(_, b)| b.context != Context::Client).map(|(id, _)| *id).collect();
        asks.into_iter().for_each(|bridge| self.link.nudge(bridge));
    }

    /// A bridge whose report changed (a playtest ended, Rojo connected) asks to end its held poll,
    /// so its next poll says so. Untrusted: any program can post it, so only a known bridge counts.
    pub(crate) fn wake(&self, bridge: u64) {
        if self.lock().bridges.contains_key(&bridge) {
            self.link.wake(bridge);
        }
    }

    /// A bridge's poll: record what it says, then answer at once with a sync it lacks, or with a
    /// keepCursor it has wrong, or hold it until its next command or sync, until it asks to report
    /// again (`wake`), or BRIDGE_HOLD (SHORT_HOLD before WAKE_BRIDGE). Answers {"command",
    /// "sync"|"hydrate", "owned", "writeback", "keepCursor", "woken", "rojo", "host", "project",
    /// "revision", "applied", "pending"}; {} to a poll a newer one of the bridge replaced.
    #[cfg(test)]
    pub(crate) fn poll_bridge(self: &Arc<Self>, id: u64, poll: Poll, connection: Option<Connection>) -> Value {
        self.poll_bridge_while(id, poll, connection, &|| false)
    }

    /// `poll_bridge`, for a poll whose connection may close while it is held (see `Link::hold_while`):
    /// it then ends without taking a command, answered {}.
    pub(crate) fn poll_bridge_while(
        self: &Arc<Self>,
        id: u64,
        mut poll: Poll,
        connection: Option<Connection>,
        closed: &dyn Fn() -> bool,
    ) -> Value {
        let outcome = |result: crate::bridge::CommandResult| {
            let outcome = match result.ok {
                true => Ok(result.value),
                false => Err(result.value.as_str().unwrap_or("The command failed in Studio").to_string()),
            };
            (result.id, outcome)
        };
        // Bridge 25's server brings every result since its last poll, and what it still runs.
        let results = poll.result.take().into_iter().chain(std::mem::take(&mut poll.results));
        let mut report = Some(Report { results: results.map(outcome).collect(), running: poll.running.take() });
        // A bridge's first poll, and the one that starts it choosing a side, are answered at once,
        // so its widget shows them; so is the poll after a hydrate, so its Studio's edits are sent
        // back again (none are while it hydrates).
        let choosing = |server: &Self| server.lock().bridges.get(&id).map(|b| b.sync.choosing);
        let before = choosing(self);
        let (context, told, hydrated) = (poll.context, poll.keep_cursor, poll.hydrated.is_some());
        let finished = report.as_ref().is_some_and(|report| !report.results.is_empty());
        let wakes = poll.status.bridge.is_some_and(|v| v >= WAKE_BRIDGE);
        self.report_bridge(id, poll, connection);
        if finished {
            let quiet = self.lock().bridges.get(&id).map_or(REST_AFTER, |b| b.quiet);
            self.keep_awake(id, quiet);
        }
        let tell = before.is_none() || hydrated || (choosing(self) == Some(true) && before == Some(false));
        let deadline = Instant::now() + if wakes { BRIDGE_HOLD } else { SHORT_HOLD };
        // Whether a playtest started now keeps the user's cursor, for Edit mode, or whether the one
        // running does, for a playtest's server that takes it from its answers.
        let keep = || match context {
            Context::Edit => Some(self.host.bridge_keeps_cursor(id)),
            // Late builds of 21 already take keepCursor from the reply and report it back.
            Context::Server if wakes || told.is_some() => Some(self.host.keep_cursor(connection)),
            _ => None,
        };
        // Its Studio rests until this poll is answered, once it has had nothing to do for a while.
        let (mut resting, mut asked) = (None, false);
        loop {
            let mut answer = self.sync_answer(id);
            // A bridge with the wrong idea of keepCursor hears at once: a playtest may start any time.
            let keep = keep();
            let outdated = told.zip(keep).is_some_and(|(told, keep)| told != keep);
            let urgent = tell || outdated || !answer.is_empty();
            let mut hold = if urgent { Duration::ZERO } else { deadline.saturating_duration_since(Instant::now()) };
            if let Some(rests) = self.rests_in(id).filter(|_| !asked) {
                if rests.is_zero() && !urgent {
                    asked = true;
                    resting = self.host.rest(id);
                }
                // Until then hold only as long; a nudge with nothing new holds on.
                hold = if asked { hold } else { hold.min(rests) };
            }
            let (command, woken) = match self.link.hold_while(id, report.take(), hold, closed) {
                Held::Superseded => return json!({}),
                Held::Command(command) => (Some(command), false),
                Held::Woken => (None, true),
                Held::Nudged => (None, false),
            };
            // It polled until now, and holds on when this is a nudge with nothing new for it (another
            // Studio's patch): never one that went silent (see `expire`).
            if let Some(b) = self.lock().bridges.get_mut(&id) {
                b.seen = Instant::now();
            }
            if command.is_some() || urgent || woken || Instant::now() >= deadline {
                drop(resting.take());
                if let Some(command) = &command {
                    let quiet = if command.action == "luau" { REST_AFTER_LUAU } else { REST_AFTER };
                    if let Some(b) = self.lock().bridges.get_mut(&id) {
                        b.quiet = quiet;
                    }
                    self.keep_awake(id, quiet);
                } else if urgent {
                    self.keep_awake(id, REST_AFTER);
                }
                answer.insert("command".into(), json!(command.as_deref()));
                if let Some(keep) = keep {
                    answer.insert("keepCursor".into(), json!(keep));
                }
                // Asks the bridge to poll again at once: without it, an answer that came at once
                // and holds no sync (its first, the one after a hydrate) has it wait RETRY_SECONDS,
                // and a command sent meanwhile waits with it.
                if woken || urgent {
                    answer.insert("woken".into(), json!(true));
                }
                if let Some(on) = self.writeback_for(id) {
                    answer.insert("writeback".into(), json!(on));
                }
                if let Some(ids) = self.place_ids_for(id) {
                    answer.insert("placeIds".into(), ids);
                }
                answer.extend(self.connection_answer(id));
                // It polls again at once; its silence counts from here (see `live`).
                if let Some(b) = self.lock().bridges.get_mut(&id) {
                    b.seen = Instant::now();
                }
                return Value::Object(answer);
            }
        }
    }

    /// Keep a bridge's Studio from resting for this long, and wake it when it rests: another program
    /// than its bridge gives it something to do.
    pub fn rouse(&self, bridge: u64, time: Duration) {
        self.keep_awake(bridge, time);
        self.wake(bridge);
    }

    /// Keep a bridge's Studio from resting for this long: it has, or just had, something to do.
    fn keep_awake(&self, bridge: u64, quiet: Duration) {
        if let Some(b) = self.lock().bridges.get_mut(&bridge) {
            b.awake = b.awake.max(Instant::now() + quiet);
        }
    }

    /// How long until the Studio of a bridge may rest (see `Host::rest`), with nothing asked of it
    /// meanwhile. None while a playtest runs there, and for a playtest's own bridge.
    fn rests_in(&self, bridge: u64) -> Option<Duration> {
        // Looked at again in a while: this very poll may bring the result of what runs there.
        let busy = self.link.busy(bridge);
        let state = self.lock();
        let b = state.bridges.get(&bridge)?;
        let idle = b.context == Context::Edit && b.status.playtest.is_none() && !b.sync.hydrating;
        idle.then(|| if busy { REST_AFTER } else { b.awake.saturating_duration_since(Instant::now()) })
    }

    /// Record a bridge's poll, with how Hangar sync went in its Studio.
    pub(crate) fn report_bridge(self: &Arc<Self>, id: u64, poll: Poll, connection: Option<Connection>) {
        let route = self.host.route(id, &poll, connection);
        let target = route.target.clone();
        let place_name = poll.place_name.clone().filter(|name| name.len() <= MAX_PLACE_NAME);
        // Where its hydrate found Studio and files apart, worked out before the server's lock (the
        // tree's lock comes first).
        let diverged = poll.diverged.as_ref().filter(|_| poll.context == Context::Edit).and_then(|diverged| {
            let (sync, folder) = {
                let state = self.lock();
                let t = state.targets.get(target.as_ref()?)?;
                (t.hangar.clone()?, t.folder.clone())
            };
            let tree = sync.tree();
            Some(divergences(&tree, &folder, id, diverged))
        });
        let now = Instant::now();
        let (changed, logs, events, left, moved) = {
            let mut guard = self.lock();
            let state = &mut *guard;
            let count = state.bridges.len();
            let mut events = self.expire(state);
            let expired = state.bridges.len() < count;
            let mut changed: HashSet<TargetId> = events.iter().filter_map(event_target).collect();
            let before = state.bridges.get(&id);
            // Only a solo playtest's end counts here. A multiplayer one's server is a Studio process
            // of its own, which leaves as it ends (`forget_process`, `disconnect`), and Studio tells
            // every Studio's Edit mode that its test ended whenever any playtest ends: from another
            // lane's Studio, its server would go while it still runs, and a command there with it.
            let was_playing = before.is_some_and(|b| b.status.playtest.as_deref().is_some_and(|p| p != "multi"));
            let synced = target.as_ref().and_then(|t| state.targets.get_mut(t)).filter(|t| t.hangar.is_some());
            let syncs = synced.is_some();
            let mut logs = Vec::new();
            let mut sync = match (before.filter(|b| b.target == target), synced) {
                (_, None) => Applied::default(),
                (Some(before), Some(t)) => before.sync.clone().report(&poll, t.revision, &mut logs),
                // New to the server: a Studio opening the host's place file starts at its revision;
                // any other (a published place, a reloaded plugin, a restarted host) matches first.
                (None, Some(t)) => {
                    let fresh = if poll.context == Context::Edit && route.opened { t.fresh.take() } else { None };
                    Applied { at: fresh, ..Applied::default() }
                }
            };
            let same = before.filter(|b| b.target == target && syncs);
            let diverged = match (diverged, poll.hydrated) {
                (Some(diverged), _) => diverged,
                (None, Some(_)) => Vec::new(),
                (None, None) => same.map(|b| b.diverged.clone()).unwrap_or_default(),
            };
            let protected = target.as_ref().and_then(|t| state.targets.get(t)).is_some_and(|t| t.protected);
            // A Studio on a place the project's place rules refuse stays connected but does not sync,
            // as Rojo refuses to serve it.
            let place_refused = target
                .as_ref()
                .and_then(|t| state.targets.get(t))
                .filter(|t| t.hangar.is_some())
                .and_then(|t| t.places.refusal(poll.place_id));
            if poll.context == Context::Edit
                && let Some(why) = &place_refused
                && before.is_none_or(|b| b.place_refused.as_ref() != Some(why))
            {
                logs.push(format!("Not syncing this Studio: {why}"));
            }
            if poll.hydrated.is_some() {
                // A bridge with the widget waits for the user to pick a side; older ones list them.
                let widget = poll.status.bridge.is_some_and(|v| v >= CHOOSE_BRIDGE);
                sync.choosing = widget && syncs && !protected && !diverged.is_empty();
                if !diverged.is_empty() {
                    logs.push(match sync.choosing {
                        true => format!(
                            "Studio and the files disagree in {} places; nothing syncs until Use files or Keep Studio \
                             is picked in Studio",
                            diverged.len()
                        ),
                        false => format!(
                            "Studio and the files disagree in {} places; Studio edits there are not written until \
                             each is resolved",
                            diverged.len()
                        ),
                    });
                }
            }
            let selection = before.filter(|b| b.target == target).map(|b| b.selection.clone()).unwrap_or_default();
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
                since: before.filter(|b| b.target == target).map_or(now, |b| b.since),
                pid: route.pid.or(before.and_then(|b| b.pid)),
                studio: route.studio.or(before.and_then(|b| b.studio)),
                target: target.clone(),
                sync,
                diverged,
                place: (poll.place_id, poll.game_id.unwrap_or(0), place_name.unwrap_or_default()),
                locked_by,
                place_refused,
                selection,
                built: poll.context == Context::Edit && route.opened,
                awake: before.map_or(now + REST_AFTER, |b| b.awake),
                quiet: before.map_or(REST_AFTER, |b| b.quiet),
                outpaced: false,
            };
            let before = state.bridges.get(&id);
            if before.map(Bridge::shown) != Some(bridge.shown()) {
                changed.extend(before.and_then(|b| b.target.clone()));
                changed.extend(target.clone());
            }
            if before.is_none_or(|b| b.target != target) {
                events.extend(before.and_then(|b| b.studio_event(false)));
                events.extend(bridge.studio_event(true));
            }
            let ended = poll.context == Context::Edit && was_playing && bridge.status.playtest.is_none();
            let studio = bridge.pid;
            // A plugin loads only while its Studio runs Lua, so a bridge new to the server is not
            // in a Studio frozen applying: the old bridge of its process and mode (a reloaded plugin's)
            // is gone, not applying.
            if before.is_none() && studio.is_some() {
                let context = bridge.context;
                for b in state.bridges.values_mut().filter(|b| b.pid == studio && b.context == context) {
                    b.outpaced = true;
                }
            }
            let joined = state.bridges.insert(id, bridge).is_none();
            // The playtest its Edit Studio ran is over: its server's bridge goes now, so a playtest
            // started next never takes it for its own while it would still count as live. Another
            // Studio's playtest on the target goes on.
            let mut left = Vec::new();
            if let Some(t) = target.as_ref().filter(|_| ended) {
                state.bridges.retain(|bridge, b| {
                    let gone = b.context == Context::Server && b.target.as_ref() == Some(t) && b.plays_in(studio);
                    if gone {
                        left.push(*bridge);
                    }
                    !gone
                });
            }
            (changed, target.map(|t| (t, logs)), events, left, joined || expired)
        };
        let moved = moved || !left.is_empty();
        left.into_iter().for_each(|bridge| self.link.abandon(bridge, PLAYTEST_ENDED));
        if let Some((target, logs)) = logs {
            for line in logs {
                self.log(&target, &line);
            }
        }
        events.into_iter().for_each(|event| self.host.emit(event));
        for target in &changed {
            self.changed(target);
        }
        if moved {
            // Even a Studio not yet assigned to a target needs an expiry deadline.
            if changed.is_empty() {
                self.bump();
            }
            self.host.bridges_changed();
        }
    }

    /// Drop the bridges that stopped reporting (`live`); answers their `Event::Studio`s. The link lets
    /// go of what it kept for them too (the command a Studio that closed mid-command was handed),
    /// where no host forgets their process (hangar-sync, Hangar MCP).
    fn expire(&self, state: &mut State) -> Vec<Event> {
        let mut events = Vec::new();
        state.bridges.retain(|bridge, b| {
            let keep = b.seen.elapsed() < b.ttl(self.link.lost(*bridge)) || !self.link.let_go(*bridge);
            if !keep {
                events.extend(b.studio_event(false));
            }
            keep
        });
        events
    }

    /// Drop the bridges that stopped reporting, saying so. Answers how long until the next live one
    /// would expire, so a host's idle loop sleeps until then (None: no bridge). A bridge running a
    /// long command is looked at again after BRIDGE_TTL.
    pub fn prune(&self) -> Option<Duration> {
        let (events, left, next) = {
            let mut state = self.lock();
            let before = state.bridges.len();
            let events = self.expire(&mut state);
            let due = |(id, b): (&u64, &Bridge)| match self.link.busy(*id) || self.link.holds(*id) {
                true => BRIDGE_TTL,
                false => b.ttl(self.link.lost(*id)).saturating_sub(b.seen.elapsed()),
            };
            (events, state.bridges.len() < before, state.bridges.iter().map(due).min())
        };
        if left {
            self.after_leaving(events, true);
        }
        next
    }

    /// One iteration of a host's idle loop. Observe the generation *before* checking for
    /// shutdown and computing the next expiry so neither a join nor shutdown can be missed.
    /// Returns false when the host should leave the loop.
    pub fn prune_and_wait(&self) -> bool {
        let seen = *self.changes.0.lock().unwrap_or_else(|p| p.into_inner());
        if self.lock().closing {
            return false;
        }
        self.wait_after(seen, self.prune());
        !self.lock().closing
    }

    /// Prune on a thread of its own until `shutdown`, sleeping until a bridge is due or something
    /// changes, for a host with no idle loop of its own.
    pub fn keep_pruning(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || while weak.upgrade().is_some_and(|server| server.prune_and_wait()) {});
    }

    /// A bridge whose Studio disconnected from its widget, or whose playtest ended: forget it now.
    pub(crate) fn disconnect(&self, bridge: u64) {
        let gone = self.lock().bridges.remove(&bridge);
        let why = match gone.as_ref().map(|b| b.context) {
            Some(Context::Server) => PLAYTEST_ENDED,
            _ => BRIDGE_LEFT,
        };
        self.link.abandon(bridge, why);
        let left = gone.is_some();
        self.after_leaving(gone.and_then(|b| b.studio_event(false)).into_iter().collect(), left);
    }

    /// Forget the bridges of a Studio process that closed as `exit` says, failing the commands they
    /// had not answered with why. `Host::bridges_changed` runs even when its bridges had already
    /// timed out, now that its process is gone too.
    pub fn forget_process(&self, pid: u32, exit: Exit) {
        let (mut events, mut gone) = (Vec::new(), Vec::new());
        self.lock().bridges.retain(|id, b| {
            let closed = b.pid == Some(pid);
            if closed {
                events.extend(b.studio_event(false));
                gone.push(*id);
            }
            !closed
        });
        gone.into_iter().for_each(|bridge| self.link.abandon(bridge, exit.why()));
        self.after_leaving(events, true);
    }

    /// Say what bridges leaving changed; `left` when some did, which tells the host.
    fn after_leaving(&self, events: Vec<Event>, left: bool) {
        let targets: HashSet<TargetId> = events.iter().filter_map(event_target).collect();
        events.into_iter().for_each(|event| self.host.emit(event));
        targets.iter().for_each(|target| self.changed(target));
        if targets.is_empty() {
            self.bump();
        }
        if left {
            self.host.bridges_changed();
        }
    }

    /// Each bridge with its Studio process, sorted, while every one is a live Edit-mode bridge with a
    /// known process and no command running: what Hangar asks before it installs a waiting bridge
    /// update (see `hangar_places::Engine::update_bridge`). None while any is not, such as during a
    /// playtest.
    pub fn bridges_at_rest(&self) -> Option<Vec<(u64, u32)>> {
        let state = self.lock();
        let mut found = Vec::with_capacity(state.bridges.len());
        for (id, b) in &state.bridges {
            let at_rest = b.context == Context::Edit && live(*id, b, &self.link) && !self.link.busy(*id);
            found.push((*id, b.pid.filter(|_| at_rest)?));
        }
        found.sort_unstable();
        Some(found)
    }

    /// Keep a batch of Studio's Output under the target whose Studio printed it.
    pub(crate) fn report_output(&self, batch: OutputBatch, connection: Option<Connection>) {
        let Route { target: Some(id), studio, .. } = self.host.route_output(&batch, connection) else { return };
        let texts: Vec<&str> = batch.lines.iter().map(|line| line.text.as_str()).collect();
        let marks = noise::other_plugins(&texts);
        let lines = {
            let mut guard = self.lock();
            let state = &mut *guard;
            // What prints runs, so it is not put to rest yet.
            for b in state.bridges.values_mut().filter(|b| studio.is_some() && b.pid == studio) {
                b.awake = b.awake.max(Instant::now() + REST_AFTER);
            }
            let Some(target) = state.targets.get_mut(&id) else { return };
            let mut added = Vec::with_capacity(batch.lines.len());
            for (line, plugin) in batch.lines.into_iter().zip(marks) {
                let mut text = line.text;
                if text.len() > OUTPUT_TEXT
                    && let Some((end, _)) = text.char_indices().nth(OUTPUT_TEXT)
                {
                    text.truncate(end);
                    text.shrink_to_fit();
                }
                state.output_seq += 1;
                let line = OutputLine {
                    seq: state.output_seq,
                    at: SystemTime::now(),
                    level: line.kind,
                    context: batch.context,
                    text,
                    studio,
                    plugin,
                };
                if target.output.len() == OUTPUT_CAP {
                    let old = target.output.pop_front();
                    if let Some(old) = old.filter(|old| old.level >= Level::Warning) {
                        if target.problems.len() == PROBLEMS_CAP {
                            target.problems.pop_front();
                        }
                        target.problems.push_back(old);
                    }
                }
                target.output.push_back(line.clone());
                added.push(Event::Output { target: id.clone(), line });
            }
            added
        };
        for event in lines {
            self.host.emit(event);
        }
    }
}

/// The target an `Event::Studio` is about.
fn event_target(event: &Event) -> Option<TargetId> {
    match event {
        Event::Studio { target, .. } => Some(target.clone()),
        _ => None,
    }
}

impl Applied {
    /// Take in what a poll says of sync in a Studio already known: the revision it applied (only
    /// one of the current tree's, so once its map is known), and an error, after which it matches
    /// the tree again. Lines for the target's log go to `logs`.
    fn report(mut self, poll: &Poll, revision: u64, logs: &mut Vec<String>) -> Applied {
        // A bridge applies a hydrate before it polls again and says how it went; a poll that says
        // neither lost it (its answer never arrived), so it matches again.
        let says = poll.status.bridge.is_some_and(|v| v >= HYDRATED_BRIDGE);
        let lost = says && self.hydrating && poll.hydrated.is_none() && poll.sync_error.is_none();
        self.hydrating = false;
        if lost {
            self.at = None;
        }
        if let Some(why) = &poll.rematch {
            logs.push(format!("Studio matches the files again: {why}"));
            self.at = None;
        }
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
            self.capped = poll.diverged.as_ref().is_some_and(|d| d.capped);
        }
        // Past what Use files gave it, or matching the tree again: its patches go whole.
        if self.ahead.as_ref().is_some_and(|ahead| self.at.is_none_or(|at| at >= ahead.revision)) {
            self.ahead = None;
        }
        self
    }
}

/// What an `unwrittenEdits` entry of a bridge's `unsaved` reply says of its instance now (see
/// `StudioState`). Untrusted: a value of the wrong type is left out, a hash outside 32 bits too.
fn studio_state(entry: &Value) -> StudioState {
    let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_string);
    // Luau's numbers may arrive as floats.
    let hash = |value: &Value| {
        let n = value.as_f64().filter(|n| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(n))?;
        Some(n as u32)
    };
    let hashes = entry.get("hashes").and_then(Value::as_object).into_iter().flatten();
    StudioState {
        name: text("name"),
        parent: text("parent"),
        removed: entry.get("removed") == Some(&Value::Bool(true)),
        source: entry.get("source").and_then(hash),
        hashes: hashes.filter_map(|(key, value)| Some((key.clone(), hash(value)?))).collect(),
    }
}

/// A hydrate's divergences as the host and agents show them, keyed `<bridge>:<id or extra key>`.
/// Ids the tree no longer has are left out.
fn divergences(tree: &Tree, folder: &Path, bridge: u64, diverged: &Diverged) -> Vec<Divergence> {
    let file = |id: &str| tree.owner(id).map(|path| relative_to(folder, path));
    let details: HashMap<_, _> = diverged.details.iter().map(|d| (d.id.as_str(), d)).collect();
    let known = |kind: DivergenceKind, ids: &[String]| {
        ids.iter()
            .filter_map(|id| {
                let instance = tree.instance_path(id)?;
                let detail =
                    details.get(id.as_str()).and_then(|d| tree.difference(id, &d.property, d.studio.as_deref()));
                Some(Divergence { key: format!("{bridge}:{id}"), kind, instance, file: file(id), detail })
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
            detail: None,
        })
    }));
    let mut seen = HashSet::new();
    out.retain(|d| seen.insert(d.key.clone()));
    out
}

/// The Studio tools that change the place; the others only read it.
pub(crate) const CHANGE_TOOLS: [&str; 11] =
    ["set", "create", "delete", "clone", "move", "insert", "write", "batch", "load", "generate", "revert"];

/// The bridge a Studio tool call needs. Before bridge 20 a change resolved a name several siblings
/// share to an arbitrary one of them, so every change but a revert (by the ids of changes) needs
/// bridge 20, as does the strict source read an edit starts from (see LOAD_OPS_BRIDGE). A write
/// with `expect` needs bridge 21, since an older one would ignore it (see STATE_BRIDGE). A search
/// ignores `tag` and `attribute` before bridge 20 and `match` before 18. Tools an older bridge
/// lacks it only calls unknown.
fn tool_bridge(tool: &str, args: &Map<String, Value>) -> u32 {
    if tool == "microprofiler" {
        let long = args.get("seconds").and_then(Value::as_f64).is_some_and(|seconds| seconds > 10.0);
        return if args.contains_key("record") || long { SPIKES_BRIDGE } else { PROFILER_BRIDGE };
    } else if (tool == "selection" && args.contains_key("mode")) || (tool == "generate" && args.contains_key("groups"))
    {
        return ANGLE_BRIDGE;
    } else if (tool == "input" && args.contains_key("path"))
        || (tool == "search" && (args.contains_key("property") || args.contains_key("files")))
        || (tool == "source" && args.contains_key("paths"))
    {
        return SPIKES_BRIDGE;
    }
    let changes = CHANGE_TOOLS.contains(&tool) && tool != "revert";
    let strict = tool == "source" && args.get("strict").is_some_and(|strict| strict == true);
    let tagged = tool == "search" && (args.contains_key("tag") || args.contains_key("attribute"));
    let matching = tool == "search" && args.get("match").is_some_and(|m| m != "exact");
    if tool == "write" && args.contains_key("expect") {
        STATE_BRIDGE
    } else if changes || strict || tagged {
        LOAD_OPS_BRIDGE
    } else if matching {
        CLIENT_BRIDGE
    } else {
        TOOLS_BRIDGE
    }
}

/// How a command names the client to pass it on to: a player's name, or true for the first ready.
fn client(player: Option<&str>) -> Value {
    player.map_or(Value::Bool(true), |player| Value::String(player.into()))
}

/// Swap each `hangarId` in a Studio tool's result for `file`, the file that synced instance comes
/// from (nothing while the target does not sync, nor for roblox-ts output, which rbxtsc overwrites).
fn files_for_ids(value: &mut Value, tree: Option<&Tree>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(id)) = object.remove("hangarId")
                && let Some(tree) = tree
                && let Some(file) = tree.owner(&id).filter(|file| !tree.is_compiled(file))
            {
                object.insert("file".into(), Value::String(file.to_string_lossy().into_owned()));
            }
            object.values_mut().for_each(|value| files_for_ids(value, tree));
        }
        Value::Array(items) => items.iter_mut().for_each(|value| files_for_ids(value, tree)),
        _ => {}
    }
}

/// Whether a file's name is a folder's init file ("init.server.luau", "init.meta.json").
fn is_init(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|name| name.starts_with("init."))
}

/// Whether a file is Luau by its extension.
fn luau(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("luau") || ext == "lua")
}

/// A file error as the host and agents show it: its path inside the target's folder.
fn file_error(folder: &Path, path: &Path, message: &str) -> String {
    format!("{}: {message}", relative_to(folder, path))
}

/// `path` inside `folder`, with forward slashes, as the host and agents show it.
fn relative_to(folder: &Path, path: &Path) -> String {
    path.strip_prefix(folder).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// The direct children of Workspace among what search found; None when it did not list all it found.
fn cameras_of(found: Option<&Value>) -> Option<usize> {
    let found = found?;
    let listed = found.get("results").and_then(Value::as_array)?;
    if found.get("total").and_then(Value::as_u64)? > listed.len() as u64 {
        return None;
    }
    // A "/" in a name is escaped.
    let direct = |path: &str| path.replace(r"\\", "").replace(r"\/", "").matches('/').count() == 1;
    let paths = listed.iter().filter_map(|each| each.get("path").and_then(Value::as_str));
    Some(paths.filter(|path| direct(path)).count())
}

/// Where `Server::terrain_and_cameras` keeps its copy meanwhile: in no service a place saves or Hangar
/// syncs.
const COPIED_REST: &str = "HangarCopied";
const COPY_REST: &str = r#"
local gui = game:GetService("CoreGui")
local old = gui:FindFirstChild("HangarCopied")
if old then
	old:Destroy()
end
local folder = Instance.new("Folder")
folder.Name = "HangarCopied"
local land = workspace.Terrain
if land:CountCells() > 0 then
	local extents = land.MaxExtents
	local region = land:CopyRegion(extents)
	region.Name = "SavedTerrain"
	region:SetAttribute("Corner", Vector3.new(extents.Min.X, extents.Min.Y, extents.Min.Z))
	region.Parent = folder
end
local inside = Instance.new("Folder")
inside.Name = "In Terrain"
for _, child in land:GetChildren() do
	if child.Archivable then
		local copy = assert(child:Clone(), `{child:GetFullName()} cannot be copied`)
		copy.Parent = inside
	end
end
if #inside:GetChildren() > 0 then
	inside.Parent = folder
end
for _, camera in workspace:GetChildren() do
	if camera:IsA("Camera") then
		local copy = assert(camera:Clone(), `{camera:GetFullName()} cannot be copied`)
		copy.Parent = folder
	end
end
if #folder:GetChildren() == 0 then
	return false
end
folder.Parent = gui
return true
"#;

/// The containers an export holds: `{"roots": [{"path": ["ReplicatedStorage"], "className",
/// "children": "<base64 rbxm>", "properties": {...}}]}`, `properties` a service's own (bridge 25).
/// Untrusted: it came over the bridge port.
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
            // Read against the service's class as a project file's, which refuses what does not fit.
            let properties = root.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
            Ok(ImportRoot { path, class, children, properties })
        })
        .collect()
}

#[cfg(test)]
mod tests;

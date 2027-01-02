//! The host's state and everything that changes it: the account and its store, the settings the
//! host acts on, agent sessions over MCP, approvals agents wait on, and the places engine. The
//! window changes it with one `Command` each (`Hub::command`), HangarMCP through the
//! `control::Handler` methods, and the engine through its events. Every change saves through
//! `Store` and calls `changed`, after which the host sends the window a fresh `snapshot`.
//!
//! Locking: the engine never calls back while it holds its own lock, so the hub may call its
//! non-blocking reads (`status`, `output`) under the hub lock. Anything that can emit an event or
//! block (adding targets, serving, Studio) runs with the hub lock released.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use hangar_cloud::{ApiKey, ItemKind, Owner, Reach, key_owner, secrets};
use hangar_control::{
    Action, ActionReply, ActionRequest, AppCall, ApprovalId, AssetType, ClientInfo, CloudCall, ControlError,
    EndSession, GetSkill, Handler, HostKind, ImportFolder, ItemFields, Lane, LaneCall, LateCommand, ListPlaces,
    ListSkills, ListStudios, LuauContext, LuauResult, Notifier, OpenPlace, Output, PlaceChange, PlaceInfo, PlaceLink,
    PlaceSync, Playtest, PlaytestStatus, ReadOutput, Register, Registered, Render, Rendered, RunLuau, SessionId,
    SetTask, SettingsChange, Setup, SetupInfo, Side, Skill as SkillReply, SkillSummary, StudioCall, StudioChoice,
    StudioReply, SyncCall, SyncLog, SyncReply, TargetSync, TaskOutcome, UsedTool, VersionType, pick_studio,
};
use hangar_core::app_tool::Touches;
use hangar_core::{
    Account, Agent, AgentId, Applied, ApprovalState, Ask, BridgeStatus, ChangeOp, Command, Decision, Env, Event,
    EventKind, Finish, IdleClose, Keep, Key, LaneStudio, Level, NewStudios, Notify, OpenStudio, OutputLine, Phase,
    PlaceIds, PlaceStudio, RojoAction, RojoDone, RojoPlugin, RojoPluginState, Rule, Saver, Settings, SkillScope,
    Snapshot, Store, Studio, StudioChange, SyncMode, SyncState, SyncStatus, Unanswered, Upload, UploadKind, Workspace,
    WorkspaceId, discover, pick_key, pick_key_for, skills,
};
use hangar_places::{
    Barrier, Engine, Event as EngineEvent, FilePreview, LANE_GRACE, Look, StudioPlace, StudioState, TargetId,
    Unwritten, install, lanes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::telemetry::{Client, Usage, track};

mod app;

/// Output lines kept per agent for the window's Output panel.
const OUTPUT_KEPT: usize = 500;
/// The most experiences a key check names, a few requests to Roblox's games API.
const MAX_NAMED: usize = 200;
/// The longest task title, which the window, tray and notifications show.
const MAX_TITLE: usize = 200;
/// Days unused after which Hangar warns that Roblox expires a key nobody uses for 60.
const IDLE_WARNING: u64 = 50;
/// What an agent hears when Roblox rate-limits Luau execution.
const LUAU_LIMIT: &str =
    "Roblox takes 5 Luau tasks a minute per key owner, and 10 unfinished per place. Wait a minute, then run it again.";
/// The first bridge version that runs multiplayer playtests.
const MULTIPLAYER_BRIDGE: u32 = 3;
/// What an agent or the window hears when a Studio cannot reach Hangar for want of the bridge.
const NO_BRIDGE: &str =
    "Hangar's Studio bridge is not installed, so Studio cannot reach Hangar. Install it in Settings > Agents.";
/// The place `places open` opens for a baseplate: Studio's own Baseplate template, as Studio saved it
/// to its AutoSaves folder (open place 95206881, change something, wait for auto-recovery). Written by
/// hand it would lack what Studio sets for new places, and get Roblox's legacy defaults instead.
const BASEPLATE: &[u8] = include_bytes!("baseplate.rbxl");
/// How the engine names the target of an open Studio a session picked that no place has (see
/// `Hub::studio_lane`): "studio:<place ID>", or "studio:<file name>" for a place file.
const STUDIO_KEY: &str = "studio:";

/// How an agent works in a Studio `places open` opened that syncs nothing, once it loads.
const WORK_IN_IT: &str = "Once it connects, use lane open with its number from sync status. Closing this lane only detaches. The window stays open.";

pub struct Hub {
    state: Mutex<State>,
    /// A lane in `State::closing` closed.
    lane_closed: Condvar,
    /// The last thing that went wrong, shown in a banner until dismissed. Its own lock, so a save
    /// that fails under the state lock can still report it.
    notice: Mutex<Option<String>>,
    /// The error the last window action (a sync, resolve, import, or a Studio shown or hidden) set
    /// as the notice, so the next one clears that and leaves any other notice up.
    failed: Mutex<Option<String>>,
    store: Saver,
    engine: Arc<Engine>,
    /// The data folder the engine and the bridge install keep their files in.
    data: PathBuf,
    notifier: Notifier,
    cloud: hangar_cloud::Client,
    /// Skills' GitHub sources and what checking them found.
    pub sources: crate::sources::Sources,
    /// Tells the host the state changed; it sends the window a snapshot.
    changed: Box<dyn Fn() + Send + Sync>,
    /// Tells the host a lane Studio printed Output, which only an open window shows.
    printed: Box<dyn Fn() + Send + Sync>,
    /// Tells the host an agent changed the settings.
    resettled: Box<dyn Fn() + Send + Sync>,
    me: Weak<Hub>,
    /// Held while a project an agent started in is added as a game, so two agents starting there
    /// at once add it once.
    adopting: Mutex<()>,
    /// The window's place commands waiting their turn, by place (see `in_order`).
    queued: Mutex<HashMap<String, VecDeque<PlaceJob>>>,
    /// Each session's calls (see `Handler::calling`): how many run, and when one last started or
    /// ended. Its own lock, never held with the state's. See `agents_using`.
    activity: Mutex<HashMap<SessionId, (usize, Instant)>>,
}

/// How lately a session called for `Hub::agents_using` to count it as at work.
const RECENT: Duration = Duration::from_secs(30);

/// A window command for a place, run off the window's thread (see `Hub::in_order`).
type PlaceJob = Box<dyn FnOnce(&Hub) + Send>;

/// What changed in the hub, as the host hears it (see `Hub::new`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// Anything the window, the tray or notifications show.
    State,
    /// Only a lane Studio's Output, which only an open window shows.
    Output,
    /// An agent changed the settings: the window keeps its own copy, so it takes these.
    Settings,
}

impl State {
    /// Every session's lanes, with their session.
    fn lanes(&self) -> impl Iterator<Item = (&Session, &SessionLane)> {
        self.sessions.values().flat_map(|s| s.lanes.values().map(move |lane| (s, lane)))
    }

    /// The lanes of the sessions working on `workspace`.
    fn game_lanes(&self, workspace: WorkspaceId) -> impl Iterator<Item = &SessionLane> {
        self.lanes().filter(move |(s, _)| s.game() == Some(workspace)).map(|(_, lane)| lane)
    }

    /// `workspace`'s place `name`, with its game.
    fn place(&self, workspace: WorkspaceId, name: &str) -> Option<(&Workspace, &hangar_core::Place)> {
        let w = self.account.workspaces.iter().find(|w| w.id == workspace)?;
        Some((w, w.places.iter().find(|p| p.name == name)?))
    }

    /// The targets of the lanes of `workspace`'s place `place`.
    fn place_lanes(&self, workspace: WorkspaceId, place: &str) -> Vec<TargetId> {
        self.game_lanes(workspace).filter(|l| l.place == place).map(|l| l.target.clone()).collect()
    }

    /// The target of lane `number` of `workspace`'s place `place`, while a session has it.
    fn lane_target(&self, workspace: WorkspaceId, place: &str, number: u8) -> Option<TargetId> {
        self.game_lanes(workspace).find(|l| l.place == place && l.number == number).map(|l| l.target.clone())
    }
}

struct State {
    account: Account,
    settings: Settings,
    /// Live sessions. One that ends leaves for `ended`.
    sessions: HashMap<SessionId, Session>,
    /// Sessions ended by the agent, the user, or their process going away: every further call is
    /// refused, and HangarMCP must not register again on their behalf.
    ended: HashMap<SessionId, Ended>,
    /// The file previews sessions that ended left open (see `State::reclaim`).
    left: Vec<LeftPreview>,
    /// Approvals agents wait on, by the id the agent was given.
    approvals: HashMap<ApprovalId, Asked>,
    next_approval: u64,
    bridge: BridgeStatus,
    /// The lanes `close_lanes` closes now, whose Studios go once what lives only there is saved.
    closing: HashSet<TargetId>,
}

/// A file preview left open by a session that ended, with who in it opened the window.
struct LeftPreview {
    cwd: PathBuf,
    client: String,
    owner: Caller,
    file: FilePreview,
}

impl State {
    /// Keeps the previews a session that went left open, for `reclaim`.
    fn leave(&mut self, cwd: &Path, client: &ClientInfo, previews: BTreeMap<Caller, Preview>) {
        let open = previews.into_iter().filter_map(|(owner, preview)| match preview {
            Preview::Open(file) if file.is_open() => {
                Some(LeftPreview { cwd: normalize(cwd), client: client.name.clone(), owner, file })
            }
            _ => None,
        });
        self.left.extend(open);
    }

    /// Gives `owner` the preview in Studio `bridge` when the same owner left it open in a session of
    /// the same client and folder: an agent's client may restart HangarMCP between its turns, and
    /// the agent could not close its own window after. Never beside a preview it has.
    fn reclaim(&mut self, session: SessionId, owner: &Caller, bridge: u64) {
        self.left.retain(|left| left.file.is_open());
        let Some(s) = self.sessions.get_mut(&session) else { return };
        if s.previews.get(owner).and_then(Preview::pending).is_some() {
            return;
        }
        let cwd = normalize(&s.cwd);
        let left = self.left.iter().position(|left| {
            left.file.bridge() == bridge && left.cwd == cwd && left.client == s.client.name && left.owner == *owner
        });
        if let Some(left) = left {
            s.previews.insert(owner.clone(), Preview::Open(self.left.swap_remove(left).file));
        }
    }
}

/// One HangarMCP process: an agent's MCP client working in `cwd`. From registration it has an
/// entry named after its client and folder, where everything it does is recorded; the window lists
/// it once the agent starts a task (`Agent::started`). Naming a task renames that entry; a task
/// named after the last one finished starts a new entry. Its id is its first entry's.
///
/// A session whose folder is in no game has no game of its own: it works only with the Studio tools,
/// in a Studio connected to Hangar, which its lanes keep (see `Hub::studio_of`). While that Studio
/// is a game's, it joins that game, with an entry there (see `Hub::settle_game`). Once it names a
/// game (`named`), it is that game's session like one in its folder.
struct Session {
    id: SessionId,
    /// None outside every game folder.
    workspace: Option<WorkspaceId>,
    /// The game whose Studio a session outside every game folder works in, which records what it
    /// does there. Always None in a game folder.
    joined: Option<WorkspaceId>,
    /// `joined` as HangarMCP last heard it, when the session registered: a Studio call that finds
    /// them apart has it register again (see `Hub::told`), for that game's guidance.
    told: Option<WorkspaceId>,
    /// The game a session outside every game folder named (`Register::game`), or got as the only
    /// game (see `Hub::in_game`). It then works in that game as if from its folder: `workspace` is
    /// that game and `copy` its folder. Set without `workspace`, it registers again into that game.
    named: Option<WorkspaceId>,
    cwd: PathBuf,
    /// The game folder in the agent's working copy (`game_for`): lanes sync its places from here
    /// and publish builds them from here.
    copy: PathBuf,
    client: ClientInfo,
    /// Its entries, oldest first; the last is the current one, where what it does is recorded.
    /// Empty outside every game, unless it joined one.
    agents: Vec<AgentId>,
    /// Its lanes: the session's own, and one for each owner that opened one (see `Caller`).
    lanes: BTreeMap<Caller, SessionLane>,
    /// Only the caller that launched a standalone preview may close its window.
    previews: BTreeMap<Caller, Preview>,
    /// The experience a cloud call that names none reaches, fixed when the session registered
    /// (`Workspace::default_env`), so a game changed in Hangar never sends such a call elsewhere.
    default_env: Option<Env>,
    /// The background diff refresh calls ask for (`refresh_diff_soon`).
    diffing: Diffing,
    /// When the next background diff refresh may start (see `DIFF_GAP`).
    diff_due: Option<Instant>,
    /// When the diff last recorded was started, so an older one finishing later never replaces it.
    diffed: Option<Instant>,
}

/// The most a lane that is opened again waits for its Studio to close (see `Hub::await_close`).
const LANE_CLOSE: Duration = Duration::from_secs(60);

/// The least time between two background diff refreshes of a session (`Hub::refresh_diff_soon`):
/// each runs git twice, and a busy agent makes several Studio calls a second. In a folder where one
/// takes long, ten times as long as it took.
const DIFF_GAP: Duration = Duration::from_secs(5);

/// Whether a background diff refresh runs for a session, and whether another was asked for
/// while it ran.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Diffing {
    Idle,
    Running,
    Again,
}

impl Session {
    /// Its current entry; None outside every game.
    fn agent(&self) -> Option<AgentId> {
        self.agents.last().copied()
    }

    /// The game it works on: its folder's, or the one whose Studio it joined.
    fn game(&self) -> Option<WorkspaceId> {
        self.workspace.or(self.joined)
    }

    /// Where the agent works, which every file it names must be inside and a relative one starts
    /// from: its own folder, or the game's (`copy`) once it named a game from outside every game
    /// folder, as it works there as if from that folder. HangarMCP's `Session::folder` matches it.
    fn folder(&self) -> &Path {
        match self.named.and(self.workspace) {
            Some(_) => &self.copy,
            None => &self.cwd,
        }
    }

    /// The lane `owner`'s calls work in: its own, else the session's.
    fn lane(&self, owner: &Caller) -> Option<&SessionLane> {
        self.lanes.get(owner).or_else(|| self.lanes.get(&None))
    }

    /// Makes `lane` `owner`'s, or ends `owner`'s with None; answers the one it had.
    fn set_lane(&mut self, owner: &Caller, lane: Option<SessionLane>) -> Option<SessionLane> {
        match lane {
            Some(lane) => self.lanes.insert(owner.clone(), lane),
            None => self.lanes.remove(owner),
        }
    }

    /// Whether `owner`'s own lane is `lane`.
    fn has_lane(&self, owner: &Caller, lane: &SessionLane) -> bool {
        self.lanes.get(owner) == Some(lane)
    }

    /// Only the original caller (see `State::reclaim`) and bridge can close a standalone window.
    fn preview_bridge(&self, owner: &Caller, lane: &SessionLane) -> Option<u64> {
        let Preview::Open(file) = self.previews.get(owner)? else { return None };
        lane.bridge.filter(|&bridge| lane.target.place.starts_with(STUDIO_KEY) && file.bridge() == bridge)
    }

    /// Whether any of its lanes is on `target`.
    fn works_in(&self, target: &TargetId) -> bool {
        self.lanes.values().any(|lane| &lane.target == target)
    }
}

/// Who in a session a lane is for: None for the session itself, else the owner its calls name (see
/// `hangar_control::owner`), so agents sharing one MCP connection, such as subagents, can each have
/// a lane of their own.
type Caller = Option<String>;

/// Reserve a preview under the hub lock, then release the lock while Studio opens or closes.
enum Preview {
    Opening(String),
    Open(FilePreview),
    Closing(u64),
}

impl Preview {
    fn pending(&self) -> Option<String> {
        match self {
            Self::Open(file) if file.is_open() => Some(format!(
                "Your last preview is still open in Studio {0}, and you can have one at a time. Pick it with lane open \
                 studio={0}, then use it or lane close it.",
                file.bridge()
            )),
            Self::Open(_) => None,
            Self::Opening(_) | Self::Closing(_) => Some("Your file preview is already opening or closing.".into()),
        }
    }
}

/// The owner the control call this thread runs names (see `hangar_control::owner`), in lower case:
/// it names a lane's Studio of its own too (`separate_name`), which Windows compares in any case.
fn caller() -> Caller {
    hangar_control::owner().map(|owner| owner.to_ascii_lowercase())
}

/// The lane name of a Studio of the session's own (`lane open` with separate) in working copy
/// `copy`, for `owner`, which `Hub::relanes` reads back after Hangar restarts.
fn separate_name(copy: &Path, session: SessionId, owner: &Caller) -> String {
    match owner {
        None => format!("{}-{}", lane_key(copy), session.0),
        Some(owner) => format!("{}-{}-{owner}", lane_key(copy), session.0),
    }
}

/// The game whose place `target` is: a place's or lane's, or a picked Studio's (see `STUDIO_KEY`)
/// whose place ID is one of the game's places.
fn game_of(account: &Account, target: &TargetId) -> Option<WorkspaceId> {
    let published = target.place.strip_prefix(STUDIO_KEY).and_then(|id| id.parse::<u64>().ok());
    let holds = |w: &Workspace, p: &hangar_core::Place| match published {
        Some(id) => [Env::Live, Env::Test].into_iter().any(|env| p.ids.get(env) == Some(id)),
        None => place_key(w.id, &p.name) == target.place,
    };
    account.workspaces.iter().find(|w| w.places.iter().any(|p| holds(w, p))).map(|w| w.id)
}

/// What an agent hears once the Studio it picked by number (`SessionLane::bridge`) stops
/// answering: it picks again, and never works in another Studio unasked.
fn picked_gone(bridge: u64) -> String {
    format!(
        "Studio {bridge}, which you picked, stopped answering Hangar: it closed, or its plugin reloaded under a new \
         number. sync status lists the open Studios; pick one again with lane open."
    )
}

/// Why `place`'s own Studio has a place built from its files (`Workspace::published` has none),
/// for its lane's reply. With no place ID it names the open Studios of published places in no
/// game, from `studios`: the user may have the place open there.
fn built_note(place: &hangar_core::Place, studios: &[OpenStudio]) -> String {
    let name = &place.name;
    let built = "so this Studio has a place built from its files, not a published place: services that need one, \
                 such as DataStores, fail here";
    if place.ids.live.or(place.ids.test).is_some() {
        return format!(
            "{name}'s game has no universe for its place ID, {built}. The user sets it on the game's page in Hangar."
        );
    }
    let unlinked: Vec<String> = studios
        .iter()
        .filter(|s| s.place_id != 0 && s.syncs.as_deref().is_none_or(|target| target.starts_with(STUDIO_KEY)))
        .map(|s| {
            let named = if s.name.is_empty() { String::new() } else { format!("{}, ", s.name) };
            let experience =
                if s.universe_id == 0 { String::new() } else { format!(" in experience {}", s.universe_id) };
            format!("{named}place {}{experience} (Studio {})", s.place_id, s.bridge)
        })
        .collect();
    match unlinked.as_slice() {
        [] => format!("{name} has no place ID, {built}."),
        _ => format!(
            "{name} has no place ID, {built}. Open in Studio and in no game: {}. If that is {name}, link its ID to \
             {name} with places action link, which the user approves.",
            unlinked.join("; ")
        ),
    }
}

/// The lane a session opened: the place's folder inside its working copy, as an engine target.
/// Sessions with the same working copy share it.
#[derive(Clone, PartialEq)]
struct SessionLane {
    place: String,
    number: u8,
    folder: PathBuf,
    target: TargetId,
    /// The Studio picked by its number, which calls go to (see `hangar_server::aimed`): the lane
    /// ends with that Studio even while another Studio shares its target. None for a lane's or a
    /// place's own Studio.
    bridge: Option<u64>,
}

impl SessionLane {
    /// Runs `call` on its target, aimed at the Studio it picked (see `hangar_server::aimed`).
    fn run<R>(&self, call: impl FnOnce(&TargetId) -> R) -> R {
        hangar_server::aimed(self.bridge, || call(&self.target))
    }
}

/// A resumed session's lane from before Hangar restarted, with its place's switches.
struct Relane {
    owner: Caller,
    lane: SessionLane,
    mode: SyncMode,
    /// Its place's chosen project file (see `Place::project`).
    project: Option<String>,
    /// Two-way sync, and playtest sync with the setting applied.
    flags: (bool, bool),
    minutes: Option<u32>,
}

/// A cloud call waiting on the user, or allowed and running, until the agent's `wait` takes its
/// result.
struct Asked {
    session: SessionId,
    workspace: WorkspaceId,
    agent: AgentId,
    event: usize,
    env: Env,
    job: Job,
    /// The session's working copy, which a publish builds from.
    copy: PathBuf,
    /// The file it uploads, as it was when the agent asked (`Approval::upload`).
    upload: Option<Upload>,
    at: Instant,
    run: Run,
}

/// What an approval runs once allowed.
#[derive(Clone)]
enum Job {
    Cloud(CloudCall),
    /// A change to the game's places, already resolved (see `Hub::place_change`).
    Places(PlaceEdit),
    /// A change to Hangar itself, planned again when it runs (see `Hub::run_app`).
    App(AppCall),
}

/// A place change an agent asked for, checked against the game as it was then and again when it
/// runs. Only place entries and their IDs: never a place's sync mode or Protected switch.
#[derive(Clone, Debug)]
enum PlaceEdit {
    /// `ids` are the place's; `universes` the game's experiences it links.
    Add {
        name: String,
        folder: PathBuf,
        ids: PlaceIds,
        universes: PlaceIds,
    },
    Link {
        place: String,
        ids: PlaceIds,
        universes: PlaceIds,
    },
}

/// Where an asked call's run stands (see `Hub::start`).
enum Run {
    /// Not started: the user has not allowed it.
    Waiting,
    Running,
    /// Finished, for the agent's next `wait`.
    Done(Result<Value, ControlError>),
}

/// What a pasted key turned out to be, from Roblox, for the key form.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyCheck {
    pub name: String,
    /// The user who generated the key's secret.
    pub user: Option<u64>,
    pub expires: Option<SystemTime>,
    /// The universes it reaches; None for every one the user has.
    pub reach: Option<Vec<u64>>,
    pub scopes: Vec<hangar_core::Scope>,
    /// Expired, or turned off in Creator Hub: Roblox refuses it either way.
    pub expired: bool,
    /// Whose key it is, named: "@user" or the group's name, or the ID when Roblox would not name
    /// it. None when Roblox said neither.
    pub owner: Option<String>,
    /// The group that owns it, for a group's key.
    pub group: Option<u64>,
    /// The names of the experiences it reaches that Roblox named.
    pub experience_names: BTreeMap<u64, String>,
}

impl KeyCheck {
    /// `key` as Roblox now says it is, keeping the name the user gave it. A key that reaches every
    /// experience lists `account`'s games' experiences, for showing.
    pub fn update(self, key: Key, account: &Account) -> Key {
        let all = account.workspaces.iter().flat_map(|w| w.experiences.iter().map(|e| e.universe_id));
        Key {
            user: self.user,
            group: self.group,
            owner: self.owner.unwrap_or_else(|| key.owner.clone()),
            all_universes: self.reach.is_none(),
            universes: self.reach.unwrap_or_else(|| all.collect()),
            scopes: self.scopes,
            expires: self.expires,
            experience_names: self.experience_names,
            ..key
        }
    }
}

/// An approval waiting on the user, for the tray and notifications.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Waiting {
    pub workspace: WorkspaceId,
    pub agent: AgentId,
    pub event: usize,
    pub text: String,
}

/// What the host may notify about, read under one lock (see `Host::alerts`).
pub struct Alerts {
    pub notify: Notify,
    pub waiting: Vec<Waiting>,
    /// Agents that ended their session done or failed, as (agent, failed, text).
    pub finished: Vec<(AgentId, bool, String)>,
    /// Keys within the expiry warning, as (warning id, text). A key that has expired is a warning of
    /// its own, so it notifies once more.
    pub expiring: Vec<(String, String)>,
}

impl Hub {
    /// The hub over `account`, saved in `store`, with its engine keeping files in `engine_dir`.
    /// `changed` hears each change, from any thread.
    pub fn new(
        store: Store,
        account: Account,
        settings: Settings,
        engine_dir: PathBuf,
        changed: impl Fn(Change) + Send + Sync + 'static,
    ) -> Arc<Hub> {
        let changed = Arc::new(changed);
        let (printed, resettled) = (Arc::clone(&changed), Arc::clone(&changed));
        Arc::new_cyclic(|me: &Weak<Hub>| {
            let events = me.clone();
            let bridge = bridge_status(&engine_dir);
            let engine = Engine::new(engine_dir.clone(), move |event| {
                if let Some(hub) = events.upgrade() {
                    hub.on_engine(event);
                }
            });
            let seeding = me.clone();
            engine.on_lane_base(move |target| seeding.upgrade().map_or(Ok(None), |hub| hub.lane_base(target)));
            engine.set_keep_cursor(settings.keep_cursor);
            engine.set_mute_hidden(!settings.hidden_sound);
            engine.set_hidden_desktop(settings.hidden_desktop);
            engine.set_rest_all(settings.rest_all_studios);
            engine.set_open_scripts(settings.open_scripts);
            let saved = me.clone();
            engine.on_saved(move |target, said| {
                if let Some(hub) = saved.upgrade() {
                    hub.lane_saved(target, said);
                }
            });
            let saving = me.clone();
            let store = Saver::new(store, move |agent, error| {
                if let Some(hub) = saving.upgrade() {
                    hub.not_saved(agent, &error);
                }
            });
            let state = State {
                account,
                settings,
                sessions: HashMap::new(),
                ended: HashMap::new(),
                left: Vec::new(),
                approvals: HashMap::new(),
                next_approval: 0,
                bridge,
                closing: HashSet::new(),
            };
            Hub {
                state: Mutex::new(state),
                lane_closed: Condvar::new(),
                notice: Mutex::new(None),
                failed: Mutex::new(None),
                store,
                engine,
                data: engine_dir,
                notifier: Notifier::default(),
                cloud: hangar_cloud::Client::new(),
                sources: crate::sources::Sources::default(),
                changed: Box::new(move || changed(Change::State)),
                printed: Box::new(move || printed(Change::Output)),
                resettled: Box::new(move || resettled(Change::Settings)),
                me: me.clone(),
                adopting: Mutex::new(()),
                queued: Mutex::default(),
                activity: Mutex::default(),
            }
        })
    }

    /// The saved account, or an empty one on the first launch (with where an unreadable
    /// account.json went, `Store::load_or_new`). Agents left working or asking by a host that
    /// stopped have no session any more, so they leave (`Agent::leave`) until their sessions come
    /// back. With no session connected yet, every agent starts settled (see `Workspace::at_work`). Working
    /// entries that never started and recorded nothing go. An agent file that cannot be written or
    /// removed (a full disk, a file another program holds) is logged, never a reason not to start.
    pub fn load(store: &Store) -> std::io::Result<(Account, Option<hangar_core::SetAside>)> {
        let now = SystemTime::now();
        let unreadable = |path: &std::path::Path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            crate::log::line(&format!("could not read agent file {name}, so that agent is left out"));
        };
        let Some(mut account) = store.load_noting(unreadable).unwrap_or(None) else { return store.load_or_new(now) };
        let empty = |a: &Agent| a.live() && !a.started && a.idle();
        for workspace in &mut account.workspaces {
            let (gone, left): (Vec<Agent>, Vec<Agent>) =
                std::mem::take(&mut workspace.agents).into_iter().partition(empty);
            workspace.agents = left;
            for agent in gone {
                if let Err(error) = store.remove_agent(agent.id) {
                    crate::log::line(&format!("could not remove agent {}'s file: {error}", agent.id.0));
                }
            }
            for agent in workspace.agents.iter_mut().filter(|a| a.live() || a.pending().next().is_some()) {
                agent.leave(now);
                if let Err(error) = store.save_agent(workspace.id, agent) {
                    crate::log::line(&format!("could not save agent {}'s file: {error}", agent.id.0));
                }
            }
        }
        Ok((account, None))
    }

    pub fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    pub fn notifier(&self) -> Notifier {
        self.notifier.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, state: &State) {
        if let Err(error) = self.store.save(&state.account) {
            self.save_failed(format!("Could not save your keys and games: {error}"));
        }
    }

    fn save_agent(&self, state: &State, workspace: WorkspaceId, agent: AgentId) {
        if let Some((w, a)) = find(&state.account, workspace, agent) {
            let workspace = &state.account.workspaces[w];
            if let Err(error) = self.store.save_agent(workspace.id, &workspace.agents[a]) {
                self.save_failed(format!("Could not save {}: {error}", workspace.agents[a].title));
            }
        }
    }

    /// Appends the agent's last event to its file.
    fn append_last(&self, state: &State, workspace: WorkspaceId, agent: AgentId) {
        if let Some((w, a)) = find(&state.account, workspace, agent)
            && let Some(event) = state.account.workspaces[w].agents[a].events.last()
            && let Err(error) = self.store.append_event(agent, event)
        {
            self.save_failed(format!("Could not save {}: {error}", state.account.workspaces[w].agents[a].title));
        }
    }

    /// The saver could not write an agent's file, or account.json.
    fn not_saved(&self, agent: Option<AgentId>, error: &std::io::Error) {
        let title = |id| {
            let state = self.lock();
            let mut agents = state.account.workspaces.iter().flat_map(|w| &w.agents);
            agents.find(|a| a.id == id).map(|a| a.title.clone())
        };
        self.save_failed(match agent.map(title) {
            None => format!("Could not save your keys and games: {error}"),
            Some(Some(title)) => format!("Could not save {title}: {error}"),
            // It is out of the list, so its file was to go.
            Some(None) => format!("Could not remove an agent's file: {error}"),
        });
        (self.changed)();
    }

    /// Shows a failed save in the banner, and logs it unless it is the one shown already, so a
    /// file that stays unwritable logs once, not on every call.
    fn save_failed(&self, message: String) {
        if self.current_notice().as_ref() != Some(&message) {
            crate::log::line(&message);
        }
        self.set_notice(message);
    }

    fn push_event(&self, state: &mut State, workspace: WorkspaceId, agent: AgentId, kind: EventKind) {
        if let Some((w, a)) = find(&state.account, workspace, agent) {
            state.account.workspaces[w].agents[a].events.push(Event { at: SystemTime::now(), kind });
            self.append_last(state, workspace, agent);
        }
    }

    // ------------------------------------------------------------- the window

    /// The GitHub sources of workspace `workspace`'s skills, read from its folder.
    pub fn skill_sources(&self, workspace: WorkspaceId) -> Vec<String> {
        let folder = self.lock().account.workspaces.iter().find(|w| w.id == workspace).and_then(|w| w.folder.clone());
        let mut urls: Vec<String> =
            skills::load(folder.as_deref()).into_iter().filter_map(|s| s.source.map(|s| s.url)).collect();
        urls.sort();
        urls.dedup();
        urls
    }

    /// The window's state, encoded for the pipe: the account with runtime state, lane Studios, and
    /// the last notice. Each agent's events go from the first one `sent`, what the window has,
    /// lacks, and its Output lines from the first it lacks.
    pub fn snapshot(&self, sent: &mut hangar_core::Sent) -> String {
        let mut state = self.lock();
        let state = &mut *state;
        let connected: HashSet<_> = state.sessions.values().flat_map(|s| s.agents.iter().copied()).collect();
        for workspace in &mut state.account.workspaces {
            let id = workspace.id;
            for place in &mut workspace.places {
                place.sync = sync_status(self.engine.status(&TargetId::place(&place_key(id, &place.name))));
            }
            for agent in &mut workspace.agents {
                // Only the demo's entries work without a session: real ones always have one, and
                // `load` makes old ones leave. They show as connected, so the demo has agents at work.
                agent.connected = connected.contains(&agent.id) || agent.session.is_none() && agent.live();
            }
        }
        let mut studios: Vec<LaneStudio> = Vec::new();
        for (session, lane) in state.lanes().filter(|(_, lane)| lane.target.lane.is_some()) {
            let Some(workspace) = session.game() else { continue };
            let status = self.engine.status(&lane.target);
            let open = status.as_ref().map(|s| studio(s.studio)).filter(|s| *s != Studio::Closed);
            let known =
                studios.iter().any(|s| s.workspace == workspace && s.place == lane.place && s.lane == lane.number);
            if let Some(studio) = open.filter(|_| !known) {
                let playtest = status.as_ref().and_then(|s| s.playtest).map(|p| match p {
                    hangar_places::Playtest::Play => 1,
                    hangar_places::Playtest::Run => 0,
                    hangar_places::Playtest::Multiplayer(players) => players,
                });
                studios.push(LaneStudio {
                    workspace,
                    place: lane.place.clone(),
                    lane: lane.number,
                    folder: lane.folder.clone(),
                    studio,
                    sync: sync_status(status),
                    playtest,
                    reopens: self.engine.unseen(&lane.target),
                    stuck: self.engine.kept(&lane.target),
                });
            }
        }
        let open = self.engine.studios();
        // The Studios that sync a place themselves, by the place target they sync.
        let places: Vec<PlaceStudio> = open
            .iter()
            .filter_map(|open| {
                let syncs = open.syncs.as_deref()?;
                let (workspace, place) = state.account.workspaces.iter().find_map(|w| {
                    let p = w.places.iter().find(|p| place_key(w.id, &p.name) == syncs)?;
                    Some((w.id, p.name.clone()))
                })?;
                let id = TargetId::place(syncs);
                let status = self.engine.status(&id)?;
                let opened = self.engine.opened_by_hangar(&id);
                Some(PlaceStudio { bridge: open.bridge, workspace, place, studio: studio(status.studio), opened })
            })
            .collect();
        let open: Vec<OpenStudio> = open
            .into_iter()
            .map(|studio| OpenStudio { syncs: studio.syncs.as_deref().and_then(|t| target_label(state, t)), ..studio })
            .collect();
        let notice = self.notice.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Snapshot::encode(&state.account, &studios, notice.as_deref(), &state.bridge, &open, &places, sent)
    }

    /// The open lane Studios, once each (sessions in one working copy share one), as (game, place,
    /// lane, target, whether it is hidden).
    fn lane_studios(&self) -> Vec<(WorkspaceId, String, u8, TargetId, bool)> {
        let state = self.lock();
        let mut lanes: Vec<(WorkspaceId, String, u8, TargetId, bool)> = Vec::new();
        for (session, lane) in state.lanes().filter(|(_, lane)| lane.target.lane.is_some()) {
            let Some(workspace) = session.game() else { continue };
            let Some(status) = self.engine.status(&lane.target) else { continue };
            let open = studio(status.studio);
            if open != Studio::Closed && !lanes.iter().any(|(.., target, _)| *target == lane.target) {
                let hidden = open == Studio::Hidden;
                lanes.push((workspace, lane.place.clone(), lane.number, lane.target.clone(), hidden));
            }
        }
        lanes
    }

    /// The memory each open lane Studio uses, with its playtest Studios. Read when asked, never
    /// polled.
    pub fn lane_memory(&self) -> Vec<crate::ipc::LaneMemory> {
        let lanes = self.lane_studios().into_iter();
        let read = |(workspace, place, lane, target, _): (WorkspaceId, String, u8, TargetId, bool)| {
            Some(crate::ipc::LaneMemory { workspace, place, lane, bytes: self.engine.memory(&target)? })
        };
        lanes.filter_map(read).collect()
    }

    /// The hidden lane Studios for the tray, as (game, place, lane, "MyGame: Lobby lane 2").
    pub fn hidden_lanes(&self) -> Vec<(WorkspaceId, String, u8, String)> {
        let lanes = self.lane_studios().into_iter().filter(|(.., hidden)| *hidden);
        let state = self.lock();
        let game = |id: WorkspaceId| state.account.workspaces.iter().find(|w| w.id == id).map(|w| w.name.clone());
        lanes
            .map(|(workspace, place, lane, ..)| {
                let label = format!("{}: {place} lane {lane}", game(workspace).unwrap_or_default());
                (workspace, place, lane, label)
            })
            .collect()
    }

    /// Whether showing this lane's Studio would end a playtest there, which takes the user's word.
    pub fn show_ends_playtest(&self, workspace: WorkspaceId, place: &str, lane: u8) -> bool {
        let target = self.lock().lane_target(workspace, place, lane);
        target.is_some_and(|target| {
            self.engine.unseen(&target) && self.engine.status(&target).is_some_and(|s| s.playtest.is_some())
        })
    }

    /// Every game's places for the tray's Sync submenu, with whether each syncs and needs the user.
    pub fn tray_places(&self) -> Vec<crate::tray::TrayPlace> {
        let state = self.lock();
        // A place with no sync has nothing to start.
        let syncs = |p: &&hangar_core::Place| p.mode != SyncMode::None;
        let games = state.account.workspaces.iter().filter(|w| w.places.iter().any(|p| syncs(&p))).count();
        let places = state.account.workspaces.iter().flat_map(|w| w.places.iter().filter(syncs).map(move |p| (w, p)));
        places
            .map(|(w, p)| {
                let sync = sync_status(self.engine.status(&TargetId::place(&place_key(w.id, &p.name))));
                crate::tray::TrayPlace {
                    workspace: w.id,
                    place: p.name.clone(),
                    label: if games > 1 { format!("{}: {}", w.name, p.name) } else { p.name.clone() },
                    on: sync.state != hangar_core::SyncState::Off,
                    problem: sync.state == hangar_core::SyncState::Error
                        || !sync.errors.is_empty()
                        || !sync.diverged.is_empty(),
                }
            })
            .collect()
    }

    /// The command the tray's Sync entry for `place` runs: start its sync, or stop it while it runs.
    pub fn toggle_sync(&self, workspace: WorkspaceId, place: &str) -> Option<Command> {
        let state = self.lock();
        let w = state.account.workspaces.iter().find(|w| w.id == workspace)?;
        let index = w.places.iter().position(|p| p.name == place)?;
        let id = TargetId::place(&place_key(workspace, place));
        let on = sync_status(self.engine.status(&id)).state == hangar_core::SyncState::Off;
        Some(Command::Sync { workspace, place: index, on })
    }

    /// Reads the bridge plugin and the tools its install needs again, such as when a window opens.
    pub fn refresh_bridge(&self) {
        let fresh = bridge_status(&self.data);
        let update_waits = self.engine.bridge_update_waits();
        let mut state = self.lock();
        let before = std::mem::take(&mut state.bridge);
        let rojo = RojoPlugin { state: fresh.rojo.state.clone(), ..before.rojo };
        state.bridge = BridgeStatus { installing: before.installing, last: before.last, rojo, update_waits, ..fresh };
    }

    /// Builds and installs the bridge plugin off this thread; Settings follows it in snapshots.
    fn install_bridge(&self) {
        {
            let mut state = self.lock();
            if state.bridge.installing {
                return;
            }
            state.bridge.installing = true;
            state.bridge.last = None;
        }
        (self.changed)();
        let hub = self.me.upgrade();
        std::thread::spawn(move || {
            if let Some(hub) = hub {
                let _ = hub.install_bridge_now();
            }
        });
    }

    /// Builds and installs the bridge plugin on this thread, then Settings shows how it went. The
    /// window's Update bridge and the setup tool both end here.
    fn install_bridge_now(&self) -> Result<String, String> {
        let result = match install::plugins_dir() {
            Some(plugins) => install::install_bridge(&plugins, &self.data),
            None => Err("Studio has no plugins folder here".into()),
        };
        if result.is_ok() {
            track(Usage::BridgeInstalled { update: self.lock().bridge.installed });
        }
        self.bridge_installed(result.clone());
        result
    }

    /// Settings shows how an install of the bridge plugin went: the window's or setup's, or an
    /// update that waited for the open Studios.
    fn bridge_installed(&self, result: Result<String, String>) {
        let fresh = bridge_status(&self.data);
        let update_waits = self.engine.bridge_update_waits();
        let mut state = self.lock();
        let rojo = std::mem::take(&mut state.bridge.rojo);
        state.bridge = BridgeStatus { last: Some(result), rojo, update_waits, ..fresh };
        drop(state);
        (self.changed)();
    }

    /// Downloads Rojo's plugin for the installed Rojo and installs it with HangarRojo, off this
    /// thread; Settings follows it in snapshots.
    fn install_rojo_plugin(&self, replace: bool) {
        {
            let rojo = &mut self.lock().bridge.rojo;
            if rojo.installing {
                return;
            }
            *rojo = RojoPlugin { installing: true, last: None, state: rojo.state.clone() };
        }
        (self.changed)();
        let hub = self.me.upgrade();
        std::thread::spawn(move || {
            let Some(hub) = hub else { return };
            // Rojo answers for the version a Rojo place serves in its own folder.
            let project = {
                let state = hub.lock();
                let mut places = state.account.workspaces.iter().flat_map(|w| &w.places);
                places.find(|p| p.mode == SyncMode::Rojo && p.folder.is_dir()).map(|p| p.folder.clone())
            };
            let result = crate::rojo::install(&hub.data, replace, project.as_deref());
            let state = bridge_status(&hub.data).rojo.state;
            hub.lock().bridge.rojo = RojoPlugin { state, installing: false, last: Some(result) };
            (hub.changed)();
        });
    }

    /// Why a Studio Hangar opens could not reach it, when the bridge plugin is missing.
    fn bridge_missing() -> Option<&'static str> {
        let installed = install::plugins_dir().is_some_and(|dir| dir.join(install::BRIDGE_PLUGIN).is_file());
        (!installed).then_some(NO_BRIDGE)
    }

    /// Approvals waiting on the user, finished agents and expiring keys, across workspaces, with
    /// the Notifications settings.
    pub fn alerts(&self, now: SystemTime) -> Alerts {
        let state = self.lock();
        let (mut waiting, mut finished) = (Vec::new(), Vec::new());
        for workspace in &state.account.workspaces {
            for (a, event) in workspace.pending() {
                let agent = &workspace.agents[a];
                let EventKind::Approval(approval) = &agent.events[event].kind else { continue };
                let on = match approval.action {
                    hangar_core::Action::App => String::new(),
                    _ => format!(" on {}", approval.env.label().to_lowercase()),
                };
                let text = format!("{} wants to {} {}{on}", agent.title, verb(approval.action), approval.target);
                waiting.push(Waiting { workspace: workspace.id, agent: agent.id, event, text });
            }
            for agent in workspace.agents.iter().filter(|a| matches!(a.phase, Phase::Done | Phase::Failed)) {
                let failed = agent.phase == Phase::Failed;
                let summary = agent.events.iter().rev().find_map(|e| match &e.kind {
                    EventKind::Finished { summary: Some(summary), .. } => Some(format!(": {summary}")),
                    _ => None,
                });
                let word = if failed { "failed" } else { "finished" };
                finished.push((agent.id, failed, format!("{} {word}{}", agent.title, summary.unwrap_or_default())));
            }
        }
        let warn = state.settings.expiry_warning.days();
        let mut expiring = state
            .account
            .keys
            .iter()
            .filter_map(|key| {
                let text = match key.days_left(now)? {
                    _ if key.expired(now) => {
                        return Some((format!("{} expired", key.id), format!("Key {} has expired", key.name)));
                    }
                    days if days >= warn => return None,
                    0 => format!("Key {} expires today", key.name),
                    1 => format!("Key {} expires tomorrow", key.name),
                    days => format!("Key {} expires in {days} days", key.name),
                };
                Some((key.id.clone(), text))
            })
            .collect::<Vec<_>>();
        // Roblox expires a key nobody used for 60 days, whatever its expiry.
        expiring.extend(state.account.keys.iter().filter(|key| !key.expired(now)).filter_map(|key| {
            let days = now.duration_since(key.last_used?).ok()?.as_secs() / 86_400;
            let text =
                format!("Hangar has not used key {} in {days} days; Roblox expires keys unused for 60", key.name);
            (days >= IDLE_WARNING).then(|| (format!("{} idle", key.id), text))
        }));
        Alerts { notify: state.settings.notify.clone(), waiting, finished, expiring }
    }

    /// What Roblox says about a pasted secret. Blocks.
    pub fn check_key(&self, secret: String) -> Result<KeyCheck, String> {
        self.introspect(&ApiKey::new(secret))
    }

    /// What Roblox says now about the secret stored for key `id`, which never leaves the host. Blocks.
    pub fn recheck_key(&self, id: &str) -> Result<KeyCheck, String> {
        let secret =
            secrets::load(id).map_err(|error| format!("Could not read it from {}: {error}", secrets::STORE))?;
        self.introspect(
            &secret.ok_or_else(|| format!("Its secret is missing from {}. Paste it again.", secrets::STORE))?,
        )
    }

    /// Introspects the key, then names its experiences and owner from Roblox's public APIs. Only a
    /// failed introspection fails it; a name Roblox does not give falls back to the ID.
    fn introspect(&self, secret: &ApiKey) -> Result<KeyCheck, String> {
        let info = self.cloud.introspect(secret).map_err(|error| error.to_string())?;
        let reach = match info.reach() {
            Reach::All => None,
            Reach::Universes(universes) => Some(universes.into_iter().collect::<Vec<_>>()),
        };
        let experiences = reach
            .as_deref()
            .filter(|ids| !ids.is_empty())
            .and_then(|ids| self.cloud.experiences(&ids[..ids.len().min(MAX_NAMED)]).ok())
            .unwrap_or_default();
        let owner = key_owner(&info, &experiences);
        let group = match owner {
            Some(Owner::Group(id)) => Some(id),
            _ => None,
        };
        let owner = owner.map(|owner| match owner {
            Owner::User(id) => {
                self.cloud.user_name(id).map_or_else(|_| format!("User {id}"), |name| format!("@{name}"))
            }
            Owner::Group(id) => experiences
                .values()
                .find_map(|e| e.creator.clone().filter(|(o, _)| *o == owner).and_then(|(_, name)| name))
                .or_else(|| self.cloud.group_name(id).ok())
                .unwrap_or_else(|| format!("Group {id}")),
        });
        Ok(KeyCheck {
            name: info.name.clone(),
            user: info.authorized_user_id,
            expires: info.expires_at(),
            reach,
            scopes: info
                .scopes
                .iter()
                .map(|s| hangar_core::Scope {
                    name: s.name.clone(),
                    operations: s.operations.clone(),
                    universes: s.universes(),
                })
                .collect(),
            expired: info.expired || !info.enabled,
            owner,
            group,
            experience_names: experiences.into_iter().map(|(id, e)| (id, e.name)).collect(),
        })
    }

    /// The diff of `file` in the agent's working copy: its session's while it works, else the
    /// game's folder, where most agents work. Runs git; call it off the main thread.
    pub fn file_diff(
        &self,
        workspace: WorkspaceId,
        agent: AgentId,
        file: &str,
    ) -> (Result<Option<String>, String>, Option<PathBuf>) {
        let folder = {
            let state = self.lock();
            let w = state.account.workspaces.iter().find(|w| w.id == workspace);
            let cwd = w.and_then(|w| w.agents.iter().find(|a| a.id == agent)).and_then(|a| a.cwd.clone());
            cwd.or_else(|| w.and_then(|w| w.folder.clone()))
        };
        match folder {
            Some(folder) => (lanes::file_diff(&folder, file), Some(folder.join(file))),
            None => (Err("This game has no folder to read the diff from.".into()), None),
        }
    }

    /// Reverts the agent's Studio changes `ids` (their bridge ids) in its lane's Studio, newest
    /// first, as one undo step there; all or none. Answers what to tell the user. Blocks on Studio;
    /// call it off the main thread.
    pub fn revert(&self, workspace: WorkspaceId, agent: AgentId, ids: Vec<String>) -> Result<String, String> {
        let found = {
            let state = self.lock();
            let session = state.sessions.values().find(|s| s.game() == Some(workspace) && s.agents.contains(&agent));
            session.map(|s| (s.id, s.lanes.values().cloned().collect::<Vec<_>>()))
        };
        let (session, lanes) = found
            .filter(|(_, lanes)| !lanes.is_empty())
            .ok_or("Its Studio closed with its session, so Hangar can no longer revert these changes.")?;
        let args = json!({ "ids": ids });
        let context = hangar_server::context(LuauContext::Edit);
        // The Studio that made them takes them; any other refuses them, as one started since does.
        let mut reverted = Err(String::new());
        for lane in &lanes {
            let run = || self.engine.studio_tool(&lane.target, "revert", args.clone(), context);
            reverted = hangar_server::aimed(lane.bridge, run);
            if reverted.is_ok() {
                break;
            }
        }
        reverted.map_err(|e| format!("Nothing reverted: {e}."))?;
        // Studio's undo does not track an instance put back or a script's source.
        let mut untracked = false;
        {
            let mut state = self.lock();
            if let Some((w, a)) = find(&state.account, workspace, agent) {
                let events = &mut state.account.workspaces[w].agents[a].events;
                let ids: HashSet<_> = ids.iter().map(String::as_str).collect();
                for index in 0..events.len() {
                    if let EventKind::StudioTool { change: Some(change), .. } = &events[index].kind
                        && ids.contains(change.id.as_str())
                        && let Some(Event { kind: EventKind::StudioTool { change: Some(change), .. }, .. }) =
                            events.get_mut(index)
                    {
                        change.reverted = true;
                        untracked |= change
                            .ops
                            .iter()
                            .any(|op| matches!(op, ChangeOp::Removed { .. } | ChangeOp::Source { .. }));
                    }
                }
                self.save_agent(&state, workspace, agent);
            }
        }
        track(Usage::StudioChangesReverted { changes: ids.len() });
        // Two-way sync may have written the revert to files.
        self.refresh_diff(session);
        (self.changed)();
        let what = match ids.len() {
            1 => "Reverted".to_string(),
            n => format!("Reverted {n} changes"),
        };
        Ok(match untracked {
            false => format!("{what}. Undo in Studio brings it back."),
            true => format!("{what}. Undo in Studio brings it back, except removed instances and script edits."),
        })
    }

    /// Applies a command from the window, saves what it changed, and makes its side effects.
    pub fn command(&self, command: Command) {
        let now = SystemTime::now();
        match &command {
            // The secret goes to the credential store first, so a key is never listed without one.
            Command::SaveKey { key, secret: Some(secret) } => {
                if let Err(error) = secrets::store(&key.id, &ApiKey::new(secret.0.clone())) {
                    self.notice(format!("Could not save the key in {}: {error}", secrets::STORE));
                    return;
                }
            }
            Command::RemoveKey { key } => {
                if let Err(error) = secrets::delete(key) {
                    self.set_notice(format!("Could not remove the key from {}: {error}", secrets::STORE));
                }
            }
            Command::ClearNotice => {
                self.set_notice(None);
                return (self.changed)();
            }
            Command::Notice { message } => return self.notice(message.clone()),
            Command::InstallBridge => return self.install_bridge(),
            Command::InstallRojoPlugin { replace } => return self.install_rojo_plugin(*replace),
            Command::Settings(settings) => return self.set_settings(settings.clone()),
            Command::AddPlace { mode, .. } => track(Usage::PlaceAdded { sync: mode.into() }),
            Command::Sync { workspace, place, on } => {
                let (workspace, on) = (*workspace, *on);
                if let Some(name) = self.place_name(workspace, *place) {
                    self.in_order(place_key(workspace, &name), move |hub| hub.sync(workspace, &name, on));
                }
                return;
            }
            Command::Studio { workspace, place, lane, studio, confirmed } => {
                let (workspace, place, lane) = (*workspace, place.clone(), *lane);
                let (studio, confirmed) = (*studio, *confirmed);
                self.in_order(place_key(workspace, &place), move |hub| {
                    hub.lane_studio(workspace, &place, lane, studio, confirmed)
                });
                return;
            }
            Command::CloseStudio { studio } => {
                let studio = *studio;
                self.in_order(format!("studio {studio}"), move |hub| {
                    hub.retry();
                    if let Err(error) = hub.engine.ask_studio_to_close(studio) {
                        hub.action_failed(error);
                    }
                });
                return;
            }
            Command::ImportPlace { workspace, studio, name, folder } => {
                let (workspace, studio, name, folder) = (*workspace, *studio, name.clone(), folder.clone());
                self.in_order(place_key(workspace, &name), move |hub| {
                    hub.import_place(workspace, studio, &name, &folder)
                });
                return;
            }
            _ => {}
        }
        let mut close: Vec<TargetId> = Vec::new();
        // Places whose syncs, servers and Studios end: a removed place, or every place of a removed game.
        let mut forget: Vec<String> = Vec::new();
        // Places whose engine target may need making again, with what it was made from: an edited
        // place, or every place of a game whose experiences may have changed.
        let mut edited: Vec<(WorkspaceId, String, PlaceTarget)> = Vec::new();
        // A place whose IDs may belong to an experience its game lacks (`link_experiences`).
        let linking: Option<(WorkspaceId, String)>;
        let mut flagged: Option<(WorkspaceId, String)> = None;
        {
            let mut state = self.lock();
            if let Command::RemovePlace { workspace, place } = &command {
                let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                forget.extend(w.and_then(|w| w.places.get(*place)).map(|p| place_key(*workspace, &p.name)));
            }
            if let Command::RemoveWorkspace { workspace } = &command {
                let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                forget.extend(w.into_iter().flat_map(|w| &w.places).map(|p| place_key(*workspace, &p.name)));
            }
            if let Command::SetPlaceFlag { workspace, place, .. } = &command {
                let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                flagged = w.and_then(|w| w.places.get(*place)).map(|p| (*workspace, p.name.clone()));
            }
            if let Command::EditPlace { workspace, place, .. } = &command {
                let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                let p = w.and_then(|w| Some((w, w.places.get(*place)?)));
                edited.extend(p.map(|(w, p)| (w.id, p.name.clone(), target_of(w, p))));
            }
            if let Command::SaveWorkspace { workspace: Some(id), .. } = &command {
                edited.extend(state.account.workspaces.iter().filter(|w| w.id == *id).flat_map(place_targets));
            }
            let applied = command.apply(&mut state.account, now);
            linking = match &command {
                Command::AddPlace { workspace, .. } => {
                    let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                    w.and_then(|w| w.places.last()).map(|p| (*workspace, p.name.clone()))
                }
                Command::EditPlace { workspace, place, .. } => {
                    let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                    w.and_then(|w| w.places.get(*place)).map(|p| (*workspace, p.name.clone()))
                }
                _ => None,
            };
            match &applied {
                Applied::Nothing => {}
                Applied::Account => self.save(&state),
                Applied::Agent(workspace, agent) => {
                    self.save(&state);
                    self.save_agent(&state, *workspace, *agent);
                }
                Applied::Removed(agents) => {
                    for agent in agents {
                        self.store.remove_agent(*agent);
                    }
                    self.save(&state);
                }
            }
            match (&command, &applied) {
                // A finished entry's session may go on (to its next task or none yet): ending it
                // from that entry ends the session, and its current entry when that one still works.
                // Finished entries stay finished and leave (`Agent::leave`): what they still ask is
                // denied, and the session's Studio and allowances end with it.
                (Command::EndSession { workspace, agent }, _) => {
                    let sessions = state.sessions.values().filter(|s| s.agents.contains(agent));
                    let entries: Vec<AgentId> = sessions.flat_map(|s| s.agents.iter().copied()).collect();
                    for id in entries {
                        let Some((w, a)) = find(&state.account, *workspace, id) else { continue };
                        let entry = &mut state.account.workspaces[w].agents[a];
                        if entry.live() {
                            entry.end(now)
                        } else {
                            entry.leave(now)
                        }
                        self.save_agent(&state, *workspace, id);
                    }
                    close = end_sessions(&mut state, Ended::ByUser, |s| s.agents.contains(agent));
                    self.notifier.notify();
                }
                (_, Applied::Nothing) => {}
                (Command::Decide { workspace, agent, event, decision }, _) => {
                    // An allowed call runs now, so its result is ready even if the agent stopped waiting.
                    if *decision != Decision::Deny {
                        let asked = state.approvals.iter_mut().find(|(_, a)| {
                            a.workspace == *workspace
                                && a.agent == *agent
                                && a.event == *event
                                && matches!(a.run, Run::Waiting)
                        });
                        if let Some((&id, asked)) = asked {
                            self.start(asked, id);
                        }
                    }
                    self.notifier.notify();
                }
                (Command::RemoveWorkspace { workspace }, _) => {
                    close = end_sessions(&mut state, Ended::GameRemoved, |s| s.workspace == Some(*workspace));
                    // Sessions from outside that joined it leave it, with their entries.
                    for s in state.sessions.values_mut().filter(|s| s.joined == Some(*workspace)) {
                        (s.joined, s.agents) = (None, Vec::new());
                    }
                    self.notifier.notify();
                }
                _ => {}
            }
        }
        self.close_lanes(close);
        for key in forget {
            self.in_order(key.clone(), move |hub| {
                if let Err(error) = hub.engine.remove_place(&key) {
                    hub.notice(error);
                }
            });
        }
        if let Some((workspace, name)) = linking {
            self.in_order(place_key(workspace, &name), move |hub| hub.link_experiences(workspace, &name));
        }
        for (workspace, name, before) in edited {
            self.in_order(place_key(workspace, &name), move |hub| hub.place_edited(workspace, &name, before));
        }
        if let Some((workspace, name)) = flagged {
            self.in_order(place_key(workspace, &name), move |hub| hub.apply_flags(workspace, &name));
        }
        (self.changed)();
    }

    /// Runs `job` off this thread once the window's earlier commands for the same place (`key`, see
    /// `place_key`) are done, so a place's commands reach the engine in the order they were given.
    /// Each place with commands waiting has one thread, which ends when they are done.
    fn in_order(&self, key: String, job: impl FnOnce(&Hub) + Send + 'static) {
        let Some(hub) = self.me.upgrade() else { return };
        {
            let mut queued = self.queued.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(waiting) = queued.get_mut(&key) {
                return waiting.push_back(Box::new(job));
            }
            queued.insert(key.clone(), VecDeque::new());
        }
        std::thread::spawn(move || {
            let mut job: PlaceJob = Box::new(job);
            loop {
                // A job that panics must not hold up the place's later ones.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&hub)));
                let mut queued = hub.queued.lock().unwrap_or_else(PoisonError::into_inner);
                match queued.get_mut(&key).and_then(VecDeque::pop_front) {
                    Some(next) => job = next,
                    None => {
                        queued.remove(&key);
                        return;
                    }
                }
            }
        });
    }

    /// Passes a place's switches to the engine: two-way sync and playtest sync for the place and its
    /// lanes, protection for the place (only when it opens its live place). Off this thread; a place
    /// the engine does not have yet takes them when it is added.
    fn apply_flags(&self, workspace: WorkspaceId, name: &str) {
        let found = {
            let state = self.lock();
            state.place(workspace, name).map(|(w, place)| {
                let lanes = state.place_lanes(workspace, name);
                let playtest_sync = place.playtest_sync && state.settings.playtest_sync;
                // Its test place's Studios are the place's too while it opens the live one, unless it
                // is protected, which keeps files out of every Studio of the place.
                let opens_live = w.published_env(place) == Some(Env::Live) && !w.protects(place);
                let also = place.ids.get(Env::Test).filter(|_| opens_live && w.experience(Env::Test).is_some());
                (place.two_way, w.protects(place), playtest_sync, lanes, also)
            })
        };
        let Some((two_way, protects, playtest_sync, lanes, also)) = found else { return };
        let id = TargetId::place(&place_key(workspace, name));
        let mut errors = Vec::new();
        for target in std::iter::once(&id).chain(&lanes).filter(|t| self.engine.status(t).is_some()) {
            if self.engine.status(target).is_some_and(|s| s.writeback != two_way) {
                errors.extend(self.engine.set_writeback(target, two_way).err());
            }
            errors.extend(self.engine.set_playtest_sync(target, playtest_sync).err());
        }
        if self.engine.status(&id).is_some() {
            errors.extend(self.engine.set_protected(&id, protects).err());
            errors.extend(self.engine.set_also(&id, also).err());
        }
        match errors.into_iter().next() {
            Some(error) => self.notice(error),
            None => (self.changed)(),
        }
    }

    /// Settles a place's or lane's divergences for the window (see `ToHost::Resolve`), after its
    /// earlier commands for the place; `done` gets what was kept, or why nothing was.
    pub fn resolve(
        &self,
        workspace: WorkspaceId,
        place: String,
        lane: Option<u8>,
        keys: Vec<String>,
        keep: Keep,
        done: impl FnOnce(Result<String, String>) + Send + 'static,
    ) {
        self.in_order(place_key(workspace, &place), move |hub| {
            done(hub.resolve_now(workspace, &place, lane, &keys, keep))
        });
    }

    fn resolve_now(
        &self,
        workspace: WorkspaceId,
        place: &str,
        lane: Option<u8>,
        keys: &[String],
        keep: Keep,
    ) -> Result<String, String> {
        let target = match lane {
            None => Some(TargetId::place(&place_key(workspace, place))),
            Some(number) => self.lock().lane_target(workspace, place, number),
        };
        let target = target.ok_or_else(|| format!("{place}'s lane {} closed.", lane.unwrap_or_default()))?;
        self.engine.resolve(&target, keys, keep)
    }

    /// What the window asks of Rojo for a place (lane 0) or a lane. Blocks until it is done.
    pub fn rojo(&self, workspace: WorkspaceId, place: &str, lane: u8, action: &RojoAction) -> Result<RojoDone, String> {
        let target = match lane {
            0 => self.place_target(workspace, place)?,
            number => {
                let found = self.lock().lane_target(workspace, place, number);
                found.ok_or_else(|| format!("{place} has no lane {number}"))?
            }
        };
        let done = self.engine.rojo(&target, action);
        (self.changed)();
        done
    }

    /// Makes a project from the place open in a Studio, then adds it as a place of the workspace,
    /// with its place ID in the experience whose universe that Studio reports.
    fn import_place(&self, workspace: WorkspaceId, studio: u64, name: &str, folder: &Path) {
        self.retry();
        let imported = match self.engine.import(studio, folder, name) {
            Ok(imported) => imported,
            Err(error) => return self.action_failed(error),
        };
        let open = self.engine.studios().into_iter().find(|s| s.bridge == studio);
        let reported = open.filter(|o| o.place_id != 0 && o.universe_id != 0);
        let (ids, new_places, linked) = {
            let mut state = self.lock();
            let Some(w) = state.account.workspaces.iter_mut().find(|w| w.id == workspace) else { return };
            // The experience whose universe the Studio reports. A game without one for it takes it as
            // its live experience, or else test, so the place keeps its ID and opens published.
            let (mut env, mut linked) = (None, None);
            if let Some(open) = &reported {
                let holds = |env: &Env| w.experience(*env).is_some_and(|e| e.universe_id == open.universe_id);
                env = Env::ALL.into_iter().find(holds);
                if env.is_none()
                    && let Some(free) = Env::ALL.into_iter().find(|env| w.experience(*env).is_none())
                {
                    linked = Some(place_targets(w));
                    w.set_experience(free, Some(open.universe_id));
                    env = Some(free);
                }
            }
            let place_id = reported.as_ref().map(|o| o.place_id);
            let ids = match env {
                Some(Env::Live) => PlaceIds { live: place_id, test: None },
                Some(Env::Test) => PlaceIds { live: None, test: place_id },
                None => PlaceIds::default(),
            };
            if linked.is_some() {
                self.save(&state);
            }
            (ids, state.settings.new_places, linked.unwrap_or_default())
        };
        // The game's other places may open their published places now.
        for (workspace, name, before) in linked {
            self.in_order(place_key(workspace, &name), move |hub| hub.place_edited(workspace, &name, before));
        }
        self.command(new_places.add(workspace, name.into(), ids, folder.into(), None, None));
        if !imported.skipped.is_empty() {
            let lines: Vec<String> =
                imported.skipped.iter().take(5).map(|s| format!("{}: {}", s.instance, s.reason)).collect();
            self.notice(format!(
                "Imported {name} ({} files and folders). Not imported: {}{}",
                imported.files.len(),
                lines.join("; "),
                if imported.skipped.len() > 5 { "; ..." } else { "" }
            ));
        }
    }

    /// Shows `message` in the window's banner until the user dismisses it.
    pub fn notice(&self, message: String) {
        self.set_notice(message);
        (self.changed)();
    }

    /// Sets or clears the notice without telling the host; safe under the state lock.
    pub fn set_notice(&self, message: impl Into<Option<String>>) {
        *self.notice.lock().unwrap_or_else(PoisonError::into_inner) = message.into();
    }

    /// Clears the notice when it starts with `prefix`: what it reported is fixed.
    pub fn clear_notice(&self, prefix: &str) {
        let mut notice = self.notice.lock().unwrap_or_else(PoisonError::into_inner);
        if notice.as_deref().is_some_and(|notice| notice.starts_with(prefix)) {
            *notice = None;
            drop(notice);
            (self.changed)();
        }
    }

    /// The notice the window's banner shows, if any.
    pub fn current_notice(&self) -> Option<String> {
        self.notice.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// A window action failed: its error is the notice, until the next window action clears it.
    fn action_failed(&self, error: String) {
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.clone());
        self.notice(error);
    }

    /// A window action starts: the notice the last one failed with goes, and any other stays.
    fn retry(&self) {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut notice = self.notice.lock().unwrap_or_else(PoisonError::into_inner);
        if failed.is_some() && *notice == failed {
            *notice = None;
        }
    }

    fn set_settings(&self, settings: Settings) {
        let minutes = idle_minutes(settings.idle_close);
        self.engine.set_keep_cursor(settings.keep_cursor);
        self.engine.set_mute_hidden(!settings.hidden_sound);
        self.engine.set_hidden_desktop(settings.hidden_desktop);
        self.engine.set_rest_all(settings.rest_all_studios);
        self.engine.set_open_scripts(settings.open_scripts);
        let (lanes, places) = {
            let mut state = self.lock();
            crate::telemetry::set(&settings);
            // Playtest sync switched for every place at once: their switches apply again.
            let places: Vec<(WorkspaceId, String)> = match state.settings.playtest_sync != settings.playtest_sync {
                true => state
                    .account
                    .workspaces
                    .iter()
                    .flat_map(|w| w.places.iter().map(|p| (w.id, p.name.clone())))
                    .collect(),
                false => Vec::new(),
            };
            state.settings = settings;
            (state.lanes().map(|(_, lane)| lane.target.clone()).collect::<Vec<_>>(), places)
        };
        // Not a place's own Studio: that one is the user's.
        for lane in lanes.iter().filter(|lane| lane.lane.is_some()) {
            let _ = self.engine.set_idle_close(lane, minutes);
        }
        if !places.is_empty() {
            let hub = self.me.upgrade();
            std::thread::spawn(move || {
                let Some(hub) = hub else { return };
                for (workspace, name) in places {
                    hub.apply_flags(workspace, &name);
                }
            });
        }
    }

    /// Starts or stops a place's sync from its own folder, in its mode.
    fn sync(&self, workspace: WorkspaceId, name: &str, on: bool) {
        self.retry();
        if let Err(error) = self.set_sync(workspace, name, on) {
            self.action_failed(error);
        }
    }

    /// Starts or stops the place's own sync; the window and agents (`place_sync`) both end here.
    fn set_sync(&self, workspace: WorkspaceId, name: &str, on: bool) -> Result<(), String> {
        let result = match on {
            false => {
                self.engine.stop(&TargetId::place(&place_key(workspace, name)));
                Ok(())
            }
            true => self.place_target(workspace, name).and_then(|id| self.engine.serve(&id).map(drop)),
        };
        if on
            && result.is_ok()
            && let Some((_, place)) = self.lock().place(workspace, name)
        {
            track(Usage::SyncStarted { sync: (&place.mode).into() });
        }
        if result.is_ok() {
            (self.changed)();
        }
        result
    }

    fn place_name(&self, workspace: WorkspaceId, place: usize) -> Option<String> {
        let state = self.lock();
        let w = state.account.workspaces.iter().find(|w| w.id == workspace)?;
        w.places.get(place).map(|p| p.name.clone())
    }

    /// The place file a lane of `target`'s place is built on (see `Engine::on_lane_base`): its
    /// published place as Roblox keeps it, downloaded with Open Cloud, when the place's "Lanes start
    /// from the published place" is on. The lane's Studio opens a local copy, so nothing it does
    /// reaches the published place unless the user publishes it there. Blocks on the download.
    fn lane_base(&self, target: &TargetId) -> Result<Option<Vec<u8>>, String> {
        let found = {
            let state = self.lock();
            let mut places = state.account.workspaces.iter().flat_map(|w| w.places.iter().map(move |p| (w, p)));
            let found = places.find(|(w, p)| p.published_lanes && place_key(w.id, &p.name) == target.place);
            let Some((w, place)) = found else { return Ok(None) };
            let name = place.name.clone();
            let Some((place_id, universe)) = w.published(place) else {
                return Err(format!(
                    "{name} has no place ID, so its lanes cannot start from the published place. Link one, or turn \
                     off Lanes start from the published place in its menu."
                ));
            };
            let now = SystemTime::now();
            let key = pick_key_for(&state.account.keys, universe, hangar_core::Action::Assets, LANE_BASE_SCOPE, now);
            (name, place_id, key.map(|key| key.id.clone()))
        };
        let (name, place_id, key) = found;
        let need = "a key with the legacy-asset:manage scope under Keys";
        let key = key.ok_or_else(|| format!("{name}'s lanes start from the published place, which needs {need}."))?;
        let secret = secrets::load(&key).map_err(|error| format!("Could not read the key: {error}"))?;
        let secret = secret.ok_or_else(|| format!("The key's secret is missing from {}.", secrets::STORE))?;
        let place = self.cloud.download_place(&secret, place_id, None).map_err(|error| {
            format!("Could not download {name} from Roblox for the lane: {error}. Downloading needs {need}.")
        })?;
        Ok(Some(place))
    }

    /// The engine target of a place, added in its mode with its switches the first time it is needed.
    fn place_target(&self, workspace: WorkspaceId, name: &str) -> Result<TargetId, String> {
        let key = place_key(workspace, name);
        let id = TargetId::place(&key);
        if self.engine.status(&id).is_some() {
            return Ok(id);
        }
        let found = {
            let state = self.lock();
            let found = state.place(workspace, name);
            found
                .map(|(w, place)| (place.folder.clone(), place.project.clone(), w.published(place), place.mode.clone()))
        };
        let found = found.ok_or_else(|| format!("{name} is not one of this game's places"))?;
        let (folder, project, published, mode) = found;
        self.engine.add_place(&key, &folder, project.as_deref(), published, mode)?;
        self.apply_flags(workspace, name);
        Ok(id)
    }

    /// Opens a place's own Studio, shown, without waiting for it to load. Hangar's bridge connects it
    /// on its own for the Studio tools, and it syncs while the place's sync runs (a local place then
    /// opens the sync's place file). Fails, with Studio still opening, when the bridge is missing.
    fn place_studio(&self, workspace: WorkspaceId, name: &str) -> Result<TargetId, String> {
        let id = self.place_target(workspace, name)?;
        let syncing = self.engine.status(&id).is_some_and(|s| s.sync.state != hangar_core::SyncState::Off);
        let local = {
            let state = self.lock();
            state.place(workspace, name).map(|(w, p)| w.published(p).is_none())
        };
        match Self::bridge_missing() {
            Some(missing) => {
                self.engine.launch_studio(&id)?;
                return Err(format!("{name}: {missing}"));
            }
            None if syncing && local == Some(true) => {
                self.engine.open_studio(&id, Look::User { confirmed: false }).map(drop)?
            }
            None => self.engine.launch_studio(&id)?,
        }
        Ok(id)
    }

    /// Links the experience a place's ID belongs to when its game has none for that env yet, from
    /// Roblox's public API, which takes no key. People know a place ID from its URL but rarely the
    /// universe ID, and without it the place opens a local build and Protected does nothing. The
    /// game's places then follow (`place_edited`). Blocks on Roblox; a failed lookup changes nothing.
    fn link_experiences(&self, workspace: WorkspaceId, name: &str) {
        let missing: Vec<(Env, u64)> = {
            let state = self.lock();
            let missing = state.place(workspace, name).map(|(w, p)| {
                let free = Env::ALL.into_iter().filter(|env| w.experience(*env).is_none());
                free.filter_map(|env| Some((env, p.ids.get(env)?))).collect()
            });
            missing.unwrap_or_default()
        };
        for (env, place_id) in missing {
            let Ok(universe) = self.cloud.place_universe(place_id) else { continue };
            let before = {
                let mut state = self.lock();
                let Some(w) = state.account.workspaces.iter_mut().find(|w| w.id == workspace) else { return };
                // The user may have set it meanwhile, or the universe is the game's other experience.
                if w.experience(env).is_some() || w.experiences.iter().any(|e| e.universe_id == universe) {
                    continue;
                }
                let before = place_targets(w);
                w.set_experience(env, Some(universe));
                self.save(&state);
                before
            };
            for (workspace, name, before) in before {
                self.in_order(place_key(workspace, &name), move |hub| hub.place_edited(workspace, &name, before));
            }
            (self.changed)();
        }
    }

    /// Follows an edited place, or a change to its game's experiences: a target made from another
    /// folder, project file or published place than `before` is made again, syncing again if it
    /// was, with a Studio Hangar opened for it left open; a new mode switches it and its lanes; its
    /// switches apply again (protection follows the place it opens).
    fn place_edited(&self, workspace: WorkspaceId, name: &str, before: PlaceTarget) {
        let found = {
            let state = self.lock();
            let found = state.place(workspace, name);
            found.map(|(w, place)| (target_of(w, place), place.mode.clone(), state.place_lanes(workspace, name)))
        };
        let Some((after, mode, lanes)) = found else { return };
        let (key, mut errors) = (place_key(workspace, name), Vec::new());
        let id = TargetId::place(&key);
        if let Some(status) = self.engine.status(&id) {
            let result = if after != before {
                let running = status.sync.state != hangar_core::SyncState::Off;
                let (folder, project, published) = after;
                // An edit never closes Studio on unsaved work: the target lets go of it, and the
                // target made again takes it back.
                self.engine.release_place(&key);
                let added = self.engine.add_place(&key, &folder, project.as_deref(), published, mode.clone());
                added.and_then(|_| {
                    self.apply_flags(workspace, name);
                    match running {
                        true => self.engine.serve(&id).map(drop),
                        false => Ok(()),
                    }
                })
            } else {
                let switched = self.engine.set_mode(&id, mode.clone());
                self.apply_flags(workspace, name);
                switched
            };
            errors.extend(result.err());
        }
        for lane in lanes {
            errors.extend(self.engine.set_mode(&lane, mode.clone()).err());
        }
        match errors.into_iter().next() {
            Some(error) => self.notice(error),
            None => (self.changed)(),
        }
    }

    /// The whole sync log of a place (`lane` 0) or one of its lanes, for the window's sync
    /// diagnostics; snapshots carry only its newest lines.
    pub fn sync_log(&self, workspace: WorkspaceId, place: &str, lane: u8) -> Vec<String> {
        let target = match lane {
            0 => Some(TargetId::place(&place_key(workspace, place))),
            _ => self.lock().lane_target(workspace, place, lane),
        };
        target.map(|t| self.engine.logs(&t).into_iter().map(|line| line.text).collect()).unwrap_or_default()
    }

    /// Shows, hides or closes a lane's Studio from the window; showing a closed one opens it. Lane 0
    /// is the place's own Studio (see `place_studio`), which the Studios list hides or closes only
    /// when Hangar opened it. Closing either says what it did with what lived only there. `confirmed`:
    /// see `Command::Studio`.
    fn lane_studio(&self, workspace: WorkspaceId, place: &str, lane: u8, studio: Studio, confirmed: bool) {
        self.retry();
        if lane == 0 {
            let result = match studio {
                Studio::Shown => self.place_studio(workspace, place).map(drop),
                Studio::Hidden => {
                    self.place_target(workspace, place).and_then(|id| self.engine.set_hidden_by_user(&id, true))
                }
                Studio::Closed => {
                    let id = self.place_target(workspace, place);
                    id.and_then(|id| self.engine.close_for_user(&id, confirmed)).map(|said| {
                        if let Some(said) = said {
                            self.notice(format!("{place}: {said}"));
                        }
                    })
                }
            };
            match result {
                Ok(()) => (self.changed)(),
                Err(error) => self.action_failed(error),
            }
            return;
        }
        let Some(target) = self.lock().lane_target(workspace, place, lane) else { return };
        let open = self.engine.status(&target).is_some_and(|s| s.studio != StudioState::Closed);
        let result = match studio {
            // What lives only there is saved first; the user hears what it did.
            Studio::Closed => self.engine.close_for_user(&target, confirmed).map(|said| {
                if let Some(said) = said {
                    self.notice(format!("{place} lane {lane}: {said}"));
                    self.lane_saved(&target, &said);
                }
            }),
            Studio::Shown if open && !self.engine.unseen(&target) => self.engine.set_hidden_by_user(&target, false),
            // One on Hangar's own desktop opens again to show, with what lived only there put back.
            Studio::Shown => match Self::bridge_missing().filter(|_| !open) {
                Some(missing) => Err(missing.to_string()),
                None => self.engine.open_studio(&target, Look::User { confirmed }).map(|(_, said)| {
                    if let Some(said) = said {
                        self.notice(format!("{place} lane {lane}: {said}"));
                    }
                }),
            },
            Studio::Hidden => self.engine.set_hidden_by_user(&target, true),
        };
        match result {
            Ok(()) => (self.changed)(),
            Err(error) => self.action_failed(error),
        }
    }

    /// Gives a session that resumed after Hangar restarted its lane back while the lane's Studio,
    /// which the engine tracks across restarts, is still open, and starts the lane's sync again.
    /// Without that Studio the lane stays closed: the agent opens one as usual.
    fn resume_lane(&self, session: SessionId, relane: Relane) {
        let Relane { owner, lane, mode, project, flags: (two_way, playtest_sync), minutes } = relane;
        let target = lane.target.clone();
        let name = target.lane.clone().unwrap_or_default();
        if self.engine.add_lane(&target.place, &name, &lane.folder, project.as_deref(), mode).is_err() {
            return;
        }
        if !self.engine.status(&target).is_some_and(|s| s.studio != StudioState::Closed) {
            self.close_lanes(vec![target]);
            return;
        }
        if !two_way {
            let _ = self.engine.set_writeback(&target, false);
        }
        let _ = self.engine.set_playtest_sync(&target, playtest_sync);
        let _ = self.engine.set_idle_close(&target, minutes);
        let label = format!("{} lane {}", lane.place, lane.number);
        if let Some(s) = self.lock().sessions.get_mut(&session) {
            s.lanes.entry(owner).or_insert(lane);
        }
        // Serving can wait 30 s on a tool's server; registering answers before that.
        let hub = self.me.upgrade();
        std::thread::spawn(move || {
            let Some(hub) = hub else { return };
            if let Err(error) = hub.engine.serve(&target) {
                hub.notice(format!("{label}: {error}"));
            }
            (hub.changed)();
        });
    }

    /// The place's own Studio (lane 0) back for a session that resumed after Hangar restarted, when its
    /// entry last worked there and still may: it never closed it, it is in the game folder, and the
    /// place is not protected. The user's Studio reconnects on its own, synced or not.
    fn resumed_own(&self, w: &Workspace, entry: &Agent, copy: &Path) -> Option<SessionLane> {
        if entry.lane != 0 || entry.place.is_empty() {
            return None;
        }
        let closed = entry.events.iter().rev().find_map(|e| match &e.kind {
            EventKind::Lane { open, .. } => Some(!open),
            _ => None,
        });
        let place = w.places.iter().find(|p| p.name == entry.place)?;
        let game = w.folder.as_deref()?;
        let target = TargetId::place(&place_key(w.id, &place.name));
        let may = closed != Some(true) && lane_key(copy) == lane_key(game) && !w.protects(place);
        let folder = lane_folder(game, &place.folder, copy).filter(|_| may)?;
        Some(SessionLane { place: place.name.clone(), number: 0, folder, target, bridge: None })
    }

    /// Removes the lanes no live session uses any more, off this thread: closes their Studios, each
    /// once what lives only there is saved (see `Engine::close_studio`), which the user hears, and
    /// stops their servers. Their files stay, and a place's own Studio (lane 0) stays open, as does
    /// an open Studio a session picked (whose target goes).
    fn close_lanes(&self, lanes: Vec<TargetId>) {
        let unused: Vec<TargetId> = {
            let state = self.lock();
            let used = |lane: &TargetId| state.sessions.values().any(|s| s.works_in(lane));
            lanes.into_iter().filter(|lane| !used(lane)).collect()
        };
        if unused.is_empty() {
            return;
        }
        let hub = self.me.upgrade();
        std::thread::spawn(move || {
            let Some(hub) = hub else { return };
            for lane in unused {
                {
                    let mut state = hub.lock();
                    if state.sessions.values().any(|s| s.works_in(&lane)) {
                        continue;
                    }
                    state.closing.insert(lane.clone());
                }
                match &lane.lane {
                    Some(name) => match hub.engine.remove_lane(&lane.place, name) {
                        Ok(Some(said)) => hub.notice(format!("{}: {said}", lane_label(&lane))),
                        Ok(None) => {}
                        Err(error) => hub.notice(error),
                    },
                    None if lane.place.starts_with(STUDIO_KEY) => _ = hub.engine.remove_place(&lane.place),
                    // A place's own Studio stays open; only its agents' cursor choice goes.
                    None => _ = hub.engine.set_agent_keep_cursor(&lane, None),
                }
                hub.lock().closing.remove(&lane);
                hub.lane_closed.notify_all();
            }
        });
    }

    /// Waits for a close of `lane` that began before the session took it, so it opens a Studio of its
    /// own rather than find one that goes a moment later.
    fn await_close(&self, lane: &TargetId) {
        let closing = |state: &mut State| state.closing.contains(lane);
        drop(self.lane_closed.wait_timeout_while(self.lock(), LANE_CLOSE, closing));
    }

    /// At launch, off this thread: gives the engine every place, so what a place keeps (its journal,
    /// Rojo's backups, a Studio Hangar opened before it restarted) shows while it does not sync, and
    /// starts the sync of the places that synced when Hangar quit. Lanes end with their sessions,
    /// so none starts: a lane's Studio still open from before a restart waits `LANE_GRACE` for its
    /// session to come back (`resume_lane`), then closes.
    pub fn start_places(&self) {
        let places: Vec<(WorkspaceId, String)> = {
            let state = self.lock();
            let all = state.account.workspaces.iter().flat_map(|w| w.places.iter().map(|p| (w.id, p.name.clone())));
            all.collect()
        };
        let syncing = self.engine.syncing();
        for (workspace, name) in places {
            let key = place_key(workspace, &name);
            let resume = syncing.contains(&TargetId::place(&key));
            self.in_order(key, move |hub| {
                let resumed = hub.place_target(workspace, &name).and_then(|id| match resume {
                    true => hub.engine.serve(&id).map(drop),
                    false => Ok(()),
                });
                match resumed {
                    Ok(()) => (hub.changed)(),
                    Err(error) => hub.notice(format!("{name}: {error}")),
                }
            });
        }
        let engine = Arc::clone(&self.engine);
        std::thread::spawn(move || {
            std::thread::sleep(LANE_GRACE);
            engine.close_unclaimed_lanes();
        });
    }

    /// Stops every server. On quit, lane Studios close, each once what lives only there is saved,
    /// and hidden ones show (see `Engine::shutdown`); for a restart Studios stay, for their sessions
    /// to come back to (see `start_places`).
    pub fn shutdown(&self, quit: bool) {
        self.engine.shutdown(quit);
        self.store.flush();
    }

    /// The live sessions using Hangar at `now`, by their current entry's title: a call of theirs
    /// runs, or one started or ended within `RECENT`. Restarting into an update asks first while
    /// there are any.
    pub fn agents_using(&self, now: Instant) -> Vec<String> {
        let busy: Vec<SessionId> = {
            let activity = self.activity.lock().unwrap_or_else(PoisonError::into_inner);
            let busy = activity.iter().filter(|(_, (running, at))| *running > 0 || now.duration_since(*at) < RECENT);
            busy.map(|(session, _)| *session).collect()
        };
        let state = self.lock();
        let title = |s: &Session| {
            let entry = s.game().zip(s.agent()).and_then(|(game, agent)| find(&state.account, game, agent));
            entry.map(|(w, a)| state.account.workspaces[w].agents[a].title.clone())
        };
        let sessions = busy.iter().filter_map(|id| state.sessions.get(id));
        sessions.map(|s| title(s).unwrap_or_else(|| untitled(&s.client, &s.cwd))).collect()
    }

    // ------------------------------------------------------------- the engine

    fn on_engine(&self, event: EngineEvent) {
        match event {
            EngineEvent::Changed(target) if target.lane.is_some() => {
                let studio = self.engine.status(&target).map_or(Studio::Closed, |s| studio(s.studio));
                let mut state = self.lock();
                for (workspace, agent) in lane_agents(&state, &target) {
                    let Some((w, a)) = find(&state.account, workspace, agent) else { continue };
                    let agent_state = &mut state.account.workspaces[w].agents[a];
                    if agent_state.live() && agent_state.studio != studio {
                        agent_state.studio = studio;
                        self.save_agent(&state, workspace, agent);
                    }
                }
                drop(state);
                (self.changed)();
            }
            EngineEvent::Changed(_) => (self.changed)(),
            EngineEvent::Output { target, line } => {
                // Errors, warnings and stack lines (info) link to the synced scripts they name.
                let refs = match line.level {
                    Level::Output => Vec::new(),
                    _ => self.engine.script_refs(&target, &line.text),
                };
                let mut state = self.lock();
                let mut kept = false;
                for (workspace, agent) in lane_agents(&state, &target) {
                    let Some((w, a)) = find(&state.account, workspace, agent) else { continue };
                    let (text, refs) = (line.text.clone(), refs.clone());
                    let line = OutputLine { at: line.at, level: line.level, text, refs };
                    state.account.workspaces[w].agents[a].print(line, OUTPUT_KEPT);
                    kept = true;
                }
                drop(state);
                // A Studio no agent works in prints for no one here: no snapshot for it.
                if kept {
                    (self.printed)();
                }
            }
            EngineEvent::Notice(message) => self.notice(message),
            // Said once, in the notice and on Settings' bridge row.
            EngineEvent::BridgeUpdated(result) => {
                let result = result
                    .map(|_| "Hangar updated the bridge plugin to this build. Open Studios reload it.".to_string())
                    .map_err(|error| format!("Could not update the bridge plugin: {error}"));
                let (Ok(said) | Err(said)) = &result;
                self.set_notice(said.clone());
                self.bridge_installed(result);
            }
            EngineEvent::OpenScript(file) => {
                let editor = self.lock().settings.editor;
                crate::editor::open(editor, &file, 1);
            }
            EngineEvent::Studio { .. } => {}
            EngineEvent::Studios => (self.changed)(),
            // Studio edits two-way sync wrote show in the lane's agents' activity; a place's stay in
            // its sync log.
            EngineEvent::Log { target, wrote: Some(wrote), .. } if target.lane.is_some() => {
                let mut state = self.lock();
                for (workspace, agent) in lane_agents(&state, &target) {
                    let kind = EventKind::StudioWrote { files: wrote.files.clone(), skipped: wrote.skipped.clone() };
                    self.push_event(&mut state, workspace, agent, kind);
                }
                drop(state);
                (self.changed)();
            }
            EngineEvent::Log { .. } => {}
        }
    }

    // ------------------------------------------------------------- sessions

    /// Adds the Roblox project an agent started in as a new game, so its tools work without setup:
    /// the git repo holding `cwd` (its main working tree, from a linked worktree), or else `cwd`
    /// when it holds a project file itself, with a place for each project file New game would find
    /// there that no game has as a place yet. Never a home folder or a drive, nor a folder that only
    /// holds projects deeper down, such as a folder of games: an agent started there adds nothing.
    fn adopt(&self, cwd: &Path) {
        let _one = self.adopting.lock().unwrap_or_else(PoisonError::into_inner);
        if game_for(&self.lock().account, cwd).is_some() {
            return;
        }
        let repo = match worktree(cwd) {
            Some((_, main)) => Some(main),
            None => cwd.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf),
        };
        let root = match repo {
            Some(repo) => repo,
            None if discover::project_file(cwd).is_ok() => cwd.to_path_buf(),
            None => return,
        };
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        if root.parent().is_none() || home.is_some_and(|home| lane_key(&home) == lane_key(&root)) {
            return;
        }
        let mut folders = discover::place_folders(&root);
        let games: Vec<String> = {
            let state = self.lock();
            let places: HashSet<String> =
                state.account.workspaces.iter().flat_map(|w| &w.places).map(|p| lane_key(&p.folder)).collect();
            folders.retain(|folder| !places.contains(&lane_key(folder)));
            state.account.workspaces.iter().map(|w| w.name.clone()).collect()
        };
        if folders.is_empty() {
            return;
        }
        let named = |folder: &Path, found: Option<String>| {
            found.or_else(|| folder.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default()
        };
        // Agents pick a game by its name.
        let name = hangar_core::unique_name(&named(&root, discover::project(&root, None).name), &games);
        let folder = Some(root.clone());
        self.command(Command::SaveWorkspace { workspace: None, name, live: None, test: None, folder });
        let (workspace, new_places) = {
            let state = self.lock();
            let Some(game) = state.account.workspaces.last() else { return };
            (game.id, state.settings.new_places)
        };
        for folder in folders {
            let found = discover::project(&folder, Some(&root));
            let mode = found.adopt_mode();
            let name = named(&folder, found.name);
            self.command(new_places.add(workspace, name, PlaceIds::default(), folder, None, mode));
        }
    }

    /// The live session, or why it cannot call. A session this host never saw (it restarted) gets
    /// `UNKNOWN_SESSION`, so HangarMCP registers again; an ended one stays refused.
    fn session(state: &State, session: SessionId) -> Result<&Session, ControlError> {
        match state.sessions.get(&session) {
            Some(s) => Ok(s),
            None => match state.ended.get(&session) {
                Some(ended) => Err(ControlError::new(ended.message(), 410)),
                None => {
                    Err(ControlError::new("Hangar restarted, so this session is gone.", ControlError::UNKNOWN_SESSION))
                }
            },
        }
    }

    /// The session's game, for a call that needs one. A session outside every game is sent to
    /// register again once a game holds its folder (see `moved`), or into the only game in Hangar
    /// (see `Session::named`), and HangarMCP repeats the call there. With several games it is
    /// refused with how to name one.
    fn in_game(&self, state: &mut State, session: SessionId) -> Result<WorkspaceId, ControlError> {
        self.moved(state, session)?;
        if let Some(workspace) = Self::session(state, session)?.workspace {
            return Ok(workspace);
        }
        let Some(only) = only_game(&state.account).map(|w| w.id) else {
            return Err(ControlError::bad(format!("This needs a game. {}", unlinked(&state.account))));
        };
        if let Some(s) = state.sessions.get_mut(&session) {
            s.named = Some(only);
        }
        Err(ControlError::new("This session works in the only game now.", ControlError::UNKNOWN_SESSION))
    }

    /// Whether `lane open` of `place` works in a connected Studio, as outside every game folder,
    /// rather than in a place of the session's game, or of the only game (see `in_game`).
    /// `error` of a session outside every game whose `place` names one of the user's games or
    /// their places, which it meant to work in: it says to name that game.
    fn name_the_game(&self, error: String, place: Option<&str>) -> String {
        let Some(place) = place.map(str::trim) else { return error };
        let state = self.lock();
        let games = &state.account.workspaces;
        if let Some(w) = games.iter().find(|w| w.name.eq_ignore_ascii_case(place)) {
            return format!("{error}\n{0} is a game in Hangar: pass game {0} to work in it.", w.name);
        }
        let has = |w: &&Workspace| w.places.iter().any(|p| p.name.eq_ignore_ascii_case(place));
        let Some(w) = games.iter().find(has) else { return error };
        format!("{error}\n{place} is a place of {0} in Hangar: pass game {0} to work in it.", w.name)
    }

    fn picks_studio(&self, session: SessionId, place: Option<&str>) -> Result<bool, ControlError> {
        let state = self.lock();
        if Self::session(&state, session)?.workspace.is_some() {
            return Ok(false);
        }
        let only = only_game(&state.account);
        Ok(!only.is_some_and(|w| w.places.iter().any(|p| Some(p.name.as_str()) == place)))
    }

    /// Refuses a call of a session outside every game folder once a game holds its folder (the user
    /// set it since): the session goes as unknown, so HangarMCP registers it again, into that game,
    /// and repeats the call. Its entries in a game it joined leave and its lanes close, as at the end
    /// of a session.
    fn moved(&self, state: &mut State, session: SessionId) -> Result<(), ControlError> {
        let s = Self::session(state, session)?;
        if s.workspace.is_some() || game_for(&state.account, &s.cwd).is_none() {
            return Ok(());
        }
        if let Some(s) = state.sessions.remove(&session) {
            if let Some(joined) = s.joined {
                self.leave_entries(state, joined, &s.agents);
            }
            state.leave(&s.cwd, &s.client, s.previews);
            // Its lanes close as at the end of a session, once the caller lets go of the state.
            let lanes: Vec<TargetId> = s.lanes.into_values().map(|lane| lane.target).collect();
            let hub = self.me.clone();
            std::thread::spawn(move || {
                if let Some(hub) = hub.upgrade() {
                    hub.close_lanes(lanes);
                }
            });
        }
        Err(ControlError::new("A game holds this folder now.", ControlError::UNKNOWN_SESSION))
    }

    /// Refuses a Studio call of a session whose game changed since HangarMCP last heard (see
    /// `Session::told`): the session goes as unknown, so HangarMCP registers again, which tells it
    /// the game it joined or left and brings that game's guidance, and repeats the call, which then
    /// finds the lane it has.
    fn told(&self, session: SessionId) -> Result<(), ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        match s.joined == s.told {
            true => Ok(()),
            false => Err(ControlError::new("This session's game changed.", ControlError::UNKNOWN_SESSION)),
        }
    }

    /// The game a session registering from outside every game folder works in (see
    /// `Session::named`): the one `call` names, else the only game a live session got. None in a
    /// game folder, where a live session of that folder naming another game is refused, since its
    /// files are elsewhere.
    fn named_game(state: &State, call: &Register) -> Result<Option<WorkspaceId>, ControlError> {
        let live = call.resume.and_then(|id| state.sessions.get(&id));
        let account = &state.account;
        if let Some((index, _)) = game_for(account, &call.cwd) {
            let own = &account.workspaces[index].name;
            let in_folder = live.is_some_and(|s| s.workspace.is_some() && s.named.is_none());
            return match &call.game {
                Some(name) if in_folder && !own.eq_ignore_ascii_case(name.trim()) => Err(ControlError::bad(format!(
                    "You work in {own}'s folder, so your files are {own}'s, not {name}'s. To work on {name}, start \
                     the agent in its folder, or in a folder of no game and name it."
                ))),
                _ => Ok(None),
            };
        }
        let game = match (&call.game, live.and_then(|s| s.named)) {
            (Some(name), _) => {
                let mut found = account.workspaces.iter().filter(|w| w.name.eq_ignore_ascii_case(name.trim()));
                match (found.next(), found.next()) {
                    (Some(game), None) => game,
                    (None, _) => {
                        return Err(ControlError::bad(format!("No game named {name}. {}", unlinked(account))));
                    }
                    (Some(_), Some(_)) => {
                        return Err(ControlError::bad(format!(
                            "Several games in Hangar are named {name}. Ask the user to rename one in Hangar, or \
                             start in the game's folder."
                        )));
                    }
                }
            }
            (None, Some(named)) => match account.workspaces.iter().find(|w| w.id == named) {
                Some(w) => w,
                None => return Ok(None),
            },
            (None, None) => return Ok(None),
        };
        match game.folder {
            Some(_) => Ok(Some(game.id)),
            None => Err(ControlError::bad(format!(
                "{} has no game folder in Hangar, so it has no files to work on. Ask the user to set its folder on \
                 its Game page in Hangar.",
                game.name
            ))),
        }
    }

    /// Takes live session `session` out to register again in `game`, which it named (see
    /// `Session::named`): its entries in the game it had leave, as at the end of a session, and it
    /// keeps its lanes and preview ownership. A lane in another game refuses, so no Studio closes
    /// under an agent.
    fn leave_for(&self, state: &mut State, session: SessionId, game: WorkspaceId) -> Result<Session, ControlError> {
        let s = Self::session(state, session)?;
        let name = |id: WorkspaceId| state.account.workspaces.iter().find(|w| w.id == id).map(|w| w.name.clone());
        if s.workspace == Some(game) {
            let name = name(game).unwrap_or_default();
            return Err(ControlError::bad(format!("This session works in {name} already.")));
        }
        let elsewhere = |lane: &SessionLane| game_of(&state.account, &lane.target).filter(|other| *other != game);
        if let Some((other, lane)) = s.lanes.values().find_map(|lane| Some((elsewhere(lane)?, lane))) {
            let other = name(other).unwrap_or_default();
            return Err(ControlError::bad(format!(
                "This connection has {} lane {} open in {other}, and works in one game at a time: close its lanes \
                 with lane close (each owner its own), then name the game again.",
                lane.place, lane.number
            )));
        }
        let s = state.sessions.remove(&session).expect("checked above");
        if let Some(left) = s.game() {
            self.leave_entries(state, left, &s.agents);
        }
        Ok(s)
    }

    /// The entries `agents` of a session in `workspace` leave, as when the session ends
    /// (`Agent::leave`); one that never started or recorded anything goes.
    fn leave_entries(&self, state: &mut State, workspace: WorkspaceId, agents: &[AgentId]) {
        let now = SystemTime::now();
        for &agent in agents {
            let Some((w, a)) = find(&state.account, workspace, agent) else { continue };
            let entry = &mut state.account.workspaces[w].agents[a];
            if !entry.started && entry.idle() {
                state.account.workspaces[w].agents.remove(a);
                self.store.remove_agent(agent);
            } else {
                entry.leave(now);
                self.save_agent(state, workspace, agent);
            }
        }
    }

    /// Joins a session outside every game folder to the game whose Studio it works in, or leaves the
    /// game it joined once it works in none of that game's Studios. Its entries there leave as at
    /// the end of a session, and it starts a new one in the game it joins, listed at once since it
    /// names no task. Its lanes are in one game at most (see `enter_studio`): the first in a game
    /// decides, the session's own before an owner's.
    fn settle_game(&self, session: SessionId) {
        let mut state = self.lock();
        let Some(s) = state.sessions.get(&session).filter(|s| s.workspace.is_none()) else { return };
        let mut lanes = s.lanes.get(&None).into_iter().chain(s.lanes.values());
        let found = lanes.find_map(|lane| Some((game_of(&state.account, &lane.target)?, lane.clone())));
        let (game, lane) = found.unzip();
        if game == s.joined {
            return;
        }
        let (joined, agents) = (s.joined, s.agents.clone());
        let (client, title, cwd) = (client_label(&s.client), untitled(&s.client, &s.cwd), s.cwd.clone());
        if let Some(joined) = joined {
            self.leave_entries(&mut state, joined, &agents);
        }
        let next = AgentId(state.account.next_id());
        let s = state.sessions.get_mut(&session).expect("checked above");
        (s.joined, s.agents) = (game, Vec::new());
        if let Some((game, lane)) = game.zip(lane)
            && let Some(w) = state.account.workspaces.iter_mut().find(|w| w.id == game)
        {
            let mut entry = Agent::start(next, client, title, cwd, w.skill_names(), SystemTime::now());
            entry.session = Some(AgentId(session.0));
            entry.started = true;
            (entry.place, entry.lane) = (lane.place, lane.number);
            entry.studio = self.engine.status(&lane.target).map_or(Studio::Closed, |s| studio(s.studio));
            w.agents.push(entry);
            if let Some(s) = state.sessions.get_mut(&session) {
                s.agents.push(next);
            }
            self.save_agent(&state, game, next);
        }
        // Saved at once, so a host that restarts never hands the id out again.
        self.save(&state);
        drop(state);
        (self.changed)();
    }

    /// `task` with nothing to set: the session's own task, then the others running in its game, so
    /// an agent that just named the game sees who works there.
    fn tasks(&self, session: SessionId) -> Result<String, ControlError> {
        let mut state = self.lock();
        let (workspace, current) = self.working(&mut state, session)?;
        let (w, a) = find(&state.account, workspace, current).ok_or_else(|| ControlError::bad("The agent is gone"))?;
        let agents = &state.account.workspaces[w].agents;
        let yours = &agents[a];
        let mut text = match (yours.started, yours.phase) {
            (true, Phase::Running) if yours.goal.is_empty() => format!("Your task: {}.", yours.title),
            (true, Phase::Running) => format!("Your task: {}. Goal: {}", yours.title, yours.goal),
            (true, phase) => {
                let word = if phase == Phase::Failed { "failed" } else { "done" };
                format!("Your last task, {}, is {word}; title starts the next.", yours.title)
            }
            (false, _) => "You have no task yet; title names one when you start work on the game.".to_string(),
        };
        let others: Vec<_> = agents.iter().filter(|o| o.id != current && o.started && o.live()).collect();
        if others.is_empty() {
            text.push_str("\nNo other task runs in this game.");
        } else {
            text.push_str("\nOther tasks running in this game:");
            for other in others {
                text.push_str(&format!("\n- {} ({})", other.title, other.client));
            }
        }
        Ok(text)
    }

    /// The session's workspace and current entry. If the user removed that entry while the session
    /// went on, a fresh one under the client's name takes its place, so its work is still recorded.
    /// A session outside every game has none (see `in_game`).
    fn working(&self, state: &mut State, session: SessionId) -> Result<(WorkspaceId, AgentId), ControlError> {
        let workspace = self.in_game(state, session)?;
        self.entry(state, session, workspace)
    }

    /// `working` in `workspace`: the session's game, or the one it joined.
    fn entry(
        &self,
        state: &mut State,
        session: SessionId,
        workspace: WorkspaceId,
    ) -> Result<(WorkspaceId, AgentId), ControlError> {
        let s = Self::session(state, session)?;
        let agent = s.agent().ok_or_else(|| ControlError::bad("The session has no entry"))?;
        if find(&state.account, workspace, agent).is_some() {
            return Ok((workspace, agent));
        }
        let (client, title, cwd) = (client_label(&s.client), untitled(&s.client, &s.cwd), s.folder().to_path_buf());
        let lane = s.lane(&caller()).map(|l| (l.place.clone(), l.number, self.engine.status(&l.target)));
        let next = AgentId(state.account.next_id());
        let w = state.account.workspaces.iter_mut().find(|w| w.id == workspace);
        let w = w.ok_or_else(|| ControlError::bad("The game is gone"))?;
        let mut entry = Agent::start(next, client, title, cwd, w.skill_names(), SystemTime::now());
        entry.session = Some(AgentId(session.0));
        if let Some((place, lane, status)) = lane {
            (entry.place, entry.lane) = (place, lane);
            entry.studio = status.map_or(Studio::Closed, |s| studio(s.studio));
        }
        w.agents.push(entry);
        let s = state.sessions.get_mut(&session).expect("checked above");
        s.agents.push(next);
        self.save(state);
        self.save_agent(state, workspace, next);
        Ok((workspace, next))
    }

    /// The lane the call works in, for its owner (see `Caller`), once the session opened one. A
    /// session in the game folder that opened none gets the place the user has open in Studio, as
    /// `lane open` would give it (see `user_place`); one outside every game, a connected Studio (see
    /// `studio_of`). A place's own Studio that went away is looked for again the same way; a Studio
    /// picked by its number is the one the agent chose, so its going is an error, never another.
    fn lane_of(&self, session: SessionId) -> Result<SessionLane, ControlError> {
        let owner = caller();
        let (outside, kept) = {
            let mut state = self.lock();
            self.moved(&mut state, session)?;
            let s = Self::session(&state, session)?;
            (s.workspace.is_none(), s.lane(&owner).cloned())
        };
        if outside {
            return self.studio_of(session, &owner);
        }
        let mut left = None;
        if let Some(lane) = kept {
            if self.live(&lane) {
                return Ok(lane);
            }
            self.drop_lane(session, &lane);
            if let Some(bridge) = lane.bridge {
                return Err(ControlError::bad(picked_gone(bridge)));
            }
            left = Some(lane.place);
        }
        let first = || {
            ControlError::bad(match (&left, &owner) {
                (Some(place), _) => format!(
                    "{place}'s Studio, where you worked, closed or stopped answering Hangar, so you left it. \
                     sync status lists the open Studios; open a lane again with lane action=open."
                ),
                (None, Some(owner)) => format!(
                    "Open a lane first: lane action=open with owner {owner}. Each owner works in a lane of its own."
                ),
                (None, None) => "Open a lane first: lane action=open.".into(),
            })
        };
        let place = {
            let state = self.lock();
            let s = Self::session(&state, session)?;
            self.user_place(&state, s).map_err(ControlError::bad)?.ok_or_else(first)?
        };
        let open =
            LaneCall::Open { place: Some(place), hidden: None, keep_cursor: None, separate: false, studio: None };
        self.lane(session, open)?;
        let state = self.lock();
        Self::session(&state, session)?.lane(&owner).cloned().ok_or_else(first)
    }

    /// Whether `lane` takes calls: a lane's own Studio does (one that closed answers why, and lane
    /// open opens it again), a place's own or a picked one while it is connected, the picked one by
    /// its number.
    fn live(&self, lane: &SessionLane) -> bool {
        if lane.target.lane.is_some() && lane.bridge.is_none() {
            return true;
        }
        let id = lane.target.to_string();
        let picked = |s: &OpenStudio| lane.bridge.is_none_or(|bridge| bridge == s.bridge);
        self.engine.studios().iter().any(|s| s.syncs.as_deref() == Some(id.as_str()) && picked(s))
    }

    /// Ends `lane`, whose Studio went away, wherever the session holds it, and lets go of what no
    /// session uses any more.
    fn drop_lane(&self, session: SessionId, lane: &SessionLane) {
        if let Some(s) = self.lock().sessions.get_mut(&session) {
            s.lanes.retain(|_, held| held != lane);
        }
        self.close_lanes(vec![lane.target.clone()]);
    }

    /// The Studio a session outside every game works in, for `owner`: the one it picked or was
    /// given, while that Studio stays connected, else the only one connected, which it then keeps
    /// until it goes. Several and none picked is an error listing them (`pick_studio`). A session
    /// whose game changed with it registers again first (see `told`).
    fn studio_of(&self, session: SessionId, owner: &Caller) -> Result<SessionLane, ControlError> {
        let kept = Self::session(&self.lock(), session)?.lane(owner).cloned();
        let lane = match kept {
            Some(lane) if self.live(&lane) => Ok(lane),
            kept => {
                // Its Studio went away: the session picks again.
                if let Some(lane) = kept {
                    self.drop_lane(session, &lane);
                    self.settle_game(session);
                }
                pick_studio(&self.studio_choices(), None).map_err(ControlError::bad).and_then(|bridge| {
                    self.studio_lane(session, bridge, None)?;
                    let lane = Self::session(&self.lock(), session)?.lane(owner).cloned();
                    lane.ok_or_else(|| ControlError::bad("That Studio went away. Try again."))
                })
            }
        };
        self.told(session)?;
        lane
    }

    /// The Studios connected to Hangar a session outside every game may work in: every Edit
    /// Studio but a protected place's own, which keeps agents out.
    fn studio_choices(&self) -> Vec<StudioChoice> {
        let state = self.lock();
        let open = self.engine.studios().into_iter();
        let choice = |open: OpenStudio| {
            let lane = match open.syncs.as_deref() {
                Some(syncs) => {
                    let (label, _, target) = Self::studio_target(&state, &open, syncs).ok()?;
                    target.lane.map(|_| label)
                }
                None => None,
            };
            Some(StudioChoice { studio: open.bridge, place_id: open.place_id, name: open.name, lane })
        };
        open.filter_map(choice).collect()
    }

    /// The one place of the session's game the user has open in Studio, not a protected one, while
    /// the session works in the game folder itself. None for none, or a session in a working copy
    /// of its own; an error when the user has several open, so the agent picks with `lane open`.
    fn user_place(&self, state: &State, s: &Session) -> Result<Option<String>, String> {
        let Some(w) = state.account.workspaces.iter().find(|w| Some(w.id) == s.workspace) else { return Ok(None) };
        if lane_key(&s.copy) != lane_key(w.folder.as_deref().unwrap_or(&s.copy)) {
            return Ok(None);
        }
        let studios = self.engine.studios();
        let open = |place: &&hangar_core::Place| {
            let key = place_key(w.id, &place.name);
            !w.protects(place) && studios.iter().any(|s| s.syncs.as_deref() == Some(key.as_str()))
        };
        let open: Vec<&str> = w.places.iter().filter(open).map(|p| p.name.as_str()).collect();
        match open.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(one.to_string())),
            several => Err(format!(
                "The user has several of the game's places open in Studio ({}). Pick one with lane open.",
                several.join(", ")
            )),
        }
    }

    /// The call's lane (see `lane_of`) for Luau or a Studio tool in `context`; a playtest's server
    /// needs one running in the lane's Studio (the picked one, while several share its place).
    fn playing_lane(&self, session: SessionId, context: LuauContext) -> Result<SessionLane, ControlError> {
        let lane = self.lane_of(session)?;
        let idle = matches!(lane.run(|target| self.engine.playtest(target)), Ok(None));
        if context == LuauContext::Server && idle {
            return Err(ControlError::bad(
                "No playtest is running. Start one with playtest, then use its server (context server).",
            ));
        }
        Ok(lane)
    }

    /// Records what the session changed in its folder (`Session::folder`, where its entry's diff
    /// sheet reads too), as its agent's latest Changed event. A run of changes with nothing between
    /// updates one event instead of adding more.
    fn refresh_diff(&self, session: SessionId) {
        let found = {
            let state = self.lock();
            state.sessions.get(&session).and_then(|s| Some((s.folder().to_path_buf(), s.workspace?, s.agent()?)))
        };
        let Some((folder, workspace, agent)) = found else { return };
        let started = Instant::now();
        let Ok(diff) = lanes::diff_stats(&folder) else { return };
        let mut state = self.lock();
        // A refresh that started later already recorded a newer diff; an ended session records none.
        let Some(s) = state.sessions.get_mut(&session).filter(|s| s.diffed.is_none_or(|at| at <= started)) else {
            return;
        };
        s.diffed = Some(started);
        let Some((w, a)) = find(&state.account, workspace, agent) else { return };
        let events = &mut state.account.workspaces[w].agents[a].events;
        let lanes::DiffStats { files, more, added, removed } = diff;
        let changed = EventKind::Changed { files, more, added, removed };
        let last = events.iter().rev().find(|e| matches!(e.kind, EventKind::Changed { .. }));
        let same = last.is_some_and(|e| e.kind == changed);
        let nothing = matches!(&changed, EventKind::Changed { files, .. } if files.is_empty());
        if same || (last.is_none() && nothing) {
            return;
        }
        let event = Event { at: SystemTime::now(), kind: changed };
        if events.last().is_some_and(|e| matches!(e.kind, EventKind::Changed { .. }))
            && let Some(previous) = events.get_mut(events.len() - 1)
        {
            *previous = event;
            self.save_agent(&state, workspace, agent);
        } else {
            events.push(event);
            self.append_last(&state, workspace, agent);
        }
        drop(state);
        (self.changed)();
    }

    /// `refresh_diff` on a thread of its own, so calls never wait on git (two runs of it, 100 ms or
    /// more each, and seconds in a folder with thousands of new files). One runs per session at a
    /// time, `DIFF_GAP` or more after the one before; asked again meanwhile, it runs once more.
    fn refresh_diff_soon(&self, session: SessionId) {
        {
            let mut state = self.lock();
            let Some(s) = state.sessions.get_mut(&session) else { return };
            let idle = s.diffing == Diffing::Idle;
            s.diffing = if idle { Diffing::Running } else { Diffing::Again };
            if !idle {
                return;
            }
        }
        let hub = self.me.clone();
        std::thread::spawn(move || {
            loop {
                let wait = {
                    let Some(hub) = hub.upgrade() else { return };
                    let state = hub.lock();
                    let Some(s) = state.sessions.get(&session) else { return };
                    s.diff_due.map_or(Duration::ZERO, |due| due.saturating_duration_since(Instant::now()))
                };
                std::thread::sleep(wait);
                let Some(hub) = hub.upgrade() else { return };
                {
                    // What was asked while it waited, this run covers.
                    let mut state = hub.lock();
                    let Some(s) = state.sessions.get_mut(&session) else { return };
                    s.diffing = Diffing::Running;
                }
                let started = Instant::now();
                hub.refresh_diff(session);
                let gap = DIFF_GAP.max(started.elapsed() * 10);
                let mut state = hub.lock();
                let Some(s) = state.sessions.get_mut(&session) else { return };
                s.diff_due = Some(started + gap);
                if s.diffing != Diffing::Again {
                    s.diffing = Diffing::Idle;
                    return;
                }
                s.diffing = Diffing::Running;
            }
        });
    }

    /// Ends a session once, when its HangarMCP process goes: its entries leave (`Agent::leave`), what
    /// it waited on is denied, and its lane's Studio closes unless another session shares the lane.
    /// An entry that never started or recorded anything goes, so clients that only connect leave no
    /// trace.
    fn end_session(&self, session: SessionId) {
        // What it left in its working copy counts, unless the entry goes anyway: a working copy
        // with changes from before the session is no reason to keep it.
        let idle = {
            let state = self.lock();
            let entry = state.sessions.get(&session).and_then(|s| {
                let (w, a) = find(&state.account, s.game()?, s.agent()?)?;
                let entry = &state.account.workspaces[w].agents[a];
                Some(!entry.started && entry.idle())
            });
            entry.unwrap_or(false)
        };
        if !idle {
            self.refresh_diff(session);
        }
        let close = {
            let mut state = self.lock();
            let Some(s) = state.sessions.get(&session) else { return };
            let (game, agents) = (s.game(), s.agents.clone());
            let lanes = end_sessions(&mut state, Ended::Left, |s| s.id == session);
            if let Some(game) = game {
                self.leave_entries(&mut state, game, &agents);
            }
            lanes
        };
        self.notifier.notify();
        self.close_lanes(close);
        (self.changed)();
    }

    /// Ends the session when its HangarMCP process exits, so a client that died without ending is
    /// noticed. Waits on the process; never polls.
    fn watch(&self, session: SessionId, pid: u32) {
        let hub = self.me.clone();
        std::thread::spawn(move || {
            if crate::platform::wait_for_process(pid)
                && let Some(hub) = hub.upgrade()
            {
                hub.end_session(session);
            }
        });
    }

    /// Runs approval `approval`'s call off this thread. Its result waits in `Asked::run` for the
    /// agent's next `wait`, whose hold this wakes; an approval its session dropped meanwhile drops it.
    fn start(&self, asked: &mut Asked, approval: ApprovalId) {
        asked.run = Run::Running;
        let Some(hub) = self.me.upgrade() else { return };
        let (workspace, agent, env) = (asked.workspace, asked.agent, asked.env);
        let (copy, job, upload) = (asked.copy.clone(), asked.job.clone(), asked.upload.clone());
        std::thread::spawn(move || {
            let result = match &job {
                Job::Cloud(call) => hub.run_call(workspace, agent, env, &copy, call, upload.as_ref()),
                Job::Places(edit) => hub.edit_places(workspace, edit),
                Job::App(call) => hub.run_app(workspace, call),
            };
            if let Some(asked) = hub.lock().approvals.get_mut(&approval) {
                asked.run = Run::Done(result);
            }
            hub.notifier.notify();
        });
    }

    /// Runs an allowed cloud call with the key Hangar picks, and records how it went. Blocks. With
    /// Refuse changed uploads on, an upload whose file changed since the agent asked (`upload`) is
    /// refused instead: the user saw another file.
    fn run_call(
        &self,
        workspace: WorkspaceId,
        agent: AgentId,
        env: Env,
        cwd: &Path,
        call: &CloudCall,
        upload: Option<&Upload>,
    ) -> Result<Value, ControlError> {
        let target = describe(call);
        let refuse = self.lock().settings.refuse_changed_uploads;
        let changed = upload.filter(|upload| refuse && upload.changed()).map(|upload| {
            let file = upload.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            format!("{file} changed after the user was asked to upload it, so Hangar did not. Ask again to upload it as it is now.")
        });
        let found = {
            let state = self.lock();
            let w = state.account.workspaces.iter().find(|w| w.id == workspace);
            w.and_then(|w| {
                let universe = w.experience(env)?.universe_id;
                let now = SystemTime::now();
                let key = pick_key_for(&state.account.keys, universe, call.action(), call.scopes(), now)?;
                let key = (key.id.clone(), key.user, key.group);
                // The place in this environment's experience, checked again: it may have changed.
                let place = named_place(call)
                    .map(|place| w.place_in(place, env).map(|(p, id)| (id, source(w, p, cwd), p.mode.clone())));
                Some((key, universe, place))
            })
        };
        let result = match found.clone() {
            _ if changed.is_some() => Err(Fail::Other(changed.unwrap_or_default())),
            Some((_, _, Some(Err(missing)))) => Err(Fail::Other(missing)),
            Some(((key, user, group), universe, place)) => {
                execute(&self.cloud, &key, user, group, universe, place.and_then(Result::ok), call)
            }
            None => Err(Fail::Other("No key reaches the experience any more.".into())),
        };
        if result.is_ok() {
            track(Usage::CloudAction { action: call.action(), env });
        }
        // A key Roblox refuses may have changed there (a scope or experience added): check it again,
        // so the next call picks by what it can do now.
        let result = match result {
            Err(Fail::Cloud(error @ (hangar_cloud::Error::Unauthorized(_) | hangar_cloud::Error::Forbidden(_))))
                if !error.moderated() =>
            {
                let refreshed = found.as_ref().and_then(|((key, _, _), _, _)| self.refresh_key(key));
                Err(match refreshed {
                    Some(true) => format!(
                        "{error}. Hangar checked the key again and it changed on Roblox, so one more try may work; \
                         if Roblox refuses again, ask the user to add it to the key in Creator Hub."
                    ),
                    _ => format!("{error}. Ask the user to add it to the key in Creator Hub, then try again."),
                })
            }
            // A change that failed this way may have happened anyway: trying again could do it twice.
            Err(Fail::Cloud(error))
                if error.maybe_done()
                    && (call.action().writes()
                        || matches!(call, CloudCall::UploadAsset { .. } | CloudCall::UpdateAsset { .. })) =>
            {
                Err(format!(
                    "{error}. Roblox may have done it anyway, so check before trying again: a second try could do it \
                     twice."
                ))
            }
            result => result.map_err(|fail| fail.to_string()),
        };
        let mut state = self.lock();
        if result.is_ok()
            && let Some(((key, _, _), _, _)) = &found
            && let Some(key) = state.account.keys.iter_mut().find(|k| &k.id == key)
        {
            key.last_used = Some(SystemTime::now());
            self.save(&state);
        }
        let error = result.as_ref().err().cloned();
        self.push_event(&mut state, workspace, agent, EventKind::Cloud { action: call.action(), env, target, error });
        drop(state);
        (self.changed)();
        result.map_err(|error| ControlError::new(error, 502))
    }

    /// Checks key `id` with Roblox again and saves what it says. Whether its reach or scopes
    /// changed; None when the check failed.
    fn refresh_key(&self, id: &str) -> Option<bool> {
        let check = self.recheck_key(id).ok()?;
        let mut state = self.lock();
        let index = state.account.keys.iter().position(|k| k.id == id)?;
        let old = state.account.keys[index].clone();
        let new = check.update(old.clone(), &state.account);
        let changed =
            new.scopes != old.scopes || new.universes != old.universes || new.all_universes != old.all_universes;
        state.account.keys[index] = new;
        self.save(&state);
        drop(state);
        (self.changed)();
        Some(changed)
    }

    /// The game's skills, read fresh from its repo: every agent of the game gets them. Agents read
    /// the user's own skills, in `~/.agents/skills`, by themselves.
    /// None outside every game.
    fn session_skills(&self, session: SessionId) -> Result<Vec<hangar_core::Skill>, ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        let Some(workspace) = s.game() else { return Ok(Vec::new()) };
        let w = state.account.workspaces.iter().find(|w| w.id == workspace);
        let w = w.ok_or_else(|| ControlError::bad("The game is gone"))?;
        Ok(w.folder.as_deref().map(skills::load_game).unwrap_or_default())
    }

    /// For a DataStore write or delete waiting on the user: reads the entry off this thread, with
    /// the key the call would use when it can read entries, and shows it in the approval beside the
    /// new value. Without that key, or when the read fails, the approval says it is unavailable.
    fn show_current(&self, workspace: WorkspaceId, agent: AgentId, event: usize, env: Env, call: &CloudCall) {
        if !matches!(
            call,
            CloudCall::WriteDatastore { ordered: false, .. } | CloudCall::DeleteEntry { ordered: false, .. }
        ) {
            return;
        }
        let Some(hub) = self.me.upgrade() else { return };
        let call = call.clone();
        std::thread::spawn(move || {
            let current = hub.read_current(workspace, env, &call);
            let mut state = hub.lock();
            let Some((w, a)) = find(&state.account, workspace, agent) else { return };
            let events = &mut state.account.workspaces[w].agents[a].events;
            let Some(Event { kind: EventKind::Approval(approval), .. }) = events.get_mut(event) else { return };
            if approval.state != ApprovalState::Pending {
                return;
            }
            approval.detail = detail(&call, &current);
            hub.save_agent(&state, workspace, agent);
            drop(state);
            (hub.changed)();
        });
    }

    /// The entry a DataStore write or delete names, as it is now (see `show_current`). Blocks.
    fn read_current(&self, workspace: WorkspaceId, env: Env, call: &CloudCall) -> Current {
        let (datastore, entry, scope) = match call {
            CloudCall::WriteDatastore { datastore, entry, scope, ordered: false, .. }
            | CloudCall::DeleteEntry { datastore, entry, scope, ordered: false } => (datastore, entry, scope),
            _ => return Current::NotRead,
        };
        let found = {
            let state = self.lock();
            let w = state.account.workspaces.iter().find(|w| w.id == workspace);
            w.and_then(|w| {
                let universe = w.experience(env)?.universe_id;
                let key = pick_key_for(&state.account.keys, universe, call.action(), call.scopes(), SystemTime::now())?;
                let reads = key.has(&[("universe-datastores.objects", "read")], universe) == Some(true);
                reads.then(|| (key.id.clone(), universe))
            })
        };
        let Some((key, universe)) = found else { return Current::Unavailable };
        let Ok(Some(secret)) = secrets::load(&key) else { return Current::Unavailable };
        match self.cloud.get_entry(&secret, &data_store(universe, datastore, scope), entry) {
            Ok(found) => Current::Value(found.value),
            Err(hangar_cloud::Error::NotFound(_)) => Current::Missing,
            Err(_) => Current::Unavailable,
        }
    }
}

impl Handler for Hub {
    fn calling(&self, session: SessionId, started: bool) {
        let now = Instant::now();
        let mut activity = self.activity.lock().unwrap_or_else(PoisonError::into_inner);
        let (running, at) = activity.entry(session).or_insert((0, now));
        *running = if started { *running + 1 } else { running.saturating_sub(1) };
        *at = now;
        // A session quiet for longer than `RECENT` no longer counts; forget it.
        activity.retain(|_, (running, at)| *running > 0 || now.duration_since(*at) < RECENT);
    }

    fn register(&self, call: Register) -> Result<Registered, ControlError> {
        // A live session outside every game folder registers again when it joined or left a game
        // (see `told`): it keeps its id and lanes, and hears that game. Once a game holds its folder,
        // it goes, and registers there as a new session (see `moved`). One that names a game (see
        // `Session::named`) leaves for it with its lanes and registers as if from that game's folder.
        let (named, kept) = {
            let mut state = self.lock();
            let named = Self::named_game(&state, &call)?;
            let mut kept = None;
            let live = call.resume.and_then(|id| state.sessions.get(&id).map(|s| (id, s.workspace)));
            match (live, named) {
                (Some((id, _)), Some(game)) => kept = Some(self.leave_for(&mut state, id, game)?),
                (Some((id, None)), None) => {
                    if game_for(&state.account, &call.cwd).is_some() {
                        let _ = self.moved(&mut state, id);
                    } else if let Some(registered) = Self::outside_registered(&mut state, id) {
                        return Ok(registered);
                    }
                }
                _ => {}
            }
            (named, kept)
        };
        let switched = kept.is_some();
        if named.is_none() && game_for(&self.lock().account, &call.cwd).is_none() {
            self.adopt(&call.cwd);
        }
        let (session, registered, relanes) = {
            let mut state = self.lock();
            let found = match named {
                Some(game) => named_folder(&state.account, game),
                None => game_for(&state.account, &call.cwd),
            };
            let Some((index, copy)) = found else {
                drop(state);
                return self.register_outside(call);
            };
            // Test first: it is the default when the game has it (`Workspace::default_env`).
            let (game, now) = (&state.account.workspaces[index], SystemTime::now());
            let sides = [Env::Test, Env::Live].into_iter().filter_map(|env| {
                let experience = game.experience(env)?;
                Some(Side {
                    env,
                    rules: Action::ALL
                        .iter()
                        .map(|&action| (action, game.rule(&state.account.rules, env, action)))
                        .collect(),
                    key: pick_key(&state.account.keys, experience.universe_id, now).is_some(),
                    missing: game.gaps(&state.account.keys, &state.account.rules, env, now),
                })
            });
            let sides = sides.collect();
            let guidance =
                state.settings.guidance.iter().map(|(block, custom)| (*block, custom.text.clone())).collect();
            // A session that comes back after Hangar restarted keeps its id and entries.
            let resume = call.resume.filter(|id| !state.sessions.contains_key(id));
            let mut resumed: Vec<AgentId> = resume.map_or_else(Vec::new, |id| {
                game.agents.iter().filter(|a| a.session == Some(AgentId(id.0))).map(|a| a.id).collect()
            });
            resumed.sort();
            // One the user ended stays ended across restarts too: its entry recorded the end.
            let current = resumed.last().and_then(|id| game.agents.iter().find(|a| a.id == *id));
            if current.is_some_and(ended_by_user) {
                return Err(ControlError::new(Ended::ByUser.message(), 410));
            }
            // Saved at once, so a host that restarts never hands the id out again: HangarMCP keeps it.
            let session = match (resume, resumed.is_empty()) {
                (Some(id), false) => id,
                _ => SessionId(state.account.next_id()),
            };
            state.ended.remove(&session);
            let (studio_tools, fullscreen_recordings) =
                (studio_server(&state.settings), state.settings.fullscreen_recordings);
            let w = &mut state.account.workspaces[index];
            w.reload_skills();
            let mut registered = Registered {
                session,
                workspace: w.name.clone(),
                skills: w.skills.iter().filter(|s| s.scope == SkillScope::Game).map(summary).collect(),
                host: HostKind::App,
                sides,
                places: Vec::new(),
                guidance,
                no_game: false,
                folder: named.map(|_| copy.clone()),
                studio_tools,
                fullscreen_recordings,
            };
            if !switched {
                track(Usage::AgentConnected { client: Client::of(&call.client.name) });
            }
            let agents = match resumed.last() {
                Some(&current) => {
                    if let Some(entry) = w.agents.iter_mut().find(|a| a.id == current) {
                        entry.resume(now);
                    }
                    resumed
                }
                // Its entry goes under its client's name until it names a task.
                None => {
                    let (client, title) = (client_label(&call.client), untitled(&call.client, &call.cwd));
                    let agent = AgentId(session.0);
                    // Where it works (`Session::folder`), so its diff sheet reads its changes there.
                    let folder = if named.is_some() { copy.clone() } else { call.cwd.clone() };
                    w.agents.push(Agent::start(agent, client, title, folder, w.skill_names(), now));
                    vec![agent]
                }
            };
            let agent = *agents.last().expect("a session has an entry");
            // Where its entry last worked, for the lanes a resumed session gets back (see `relanes`).
            let last = w.agents.iter().find(|a| a.id == agent).map(|a| (a.place.clone(), a.lane));
            let own = w.agents.iter().find(|a| a.id == agent).and_then(|entry| self.resumed_own(&*w, entry, &copy));
            let (workspace, default_env) = (w.id, w.default_env());
            self.save(&state);
            self.save_agent(&state, workspace, agent);
            let (lanes, previews) = kept.map(|s| (s.lanes, s.previews)).unwrap_or_default();
            let session_state = Session {
                id: session,
                workspace: Some(workspace),
                joined: None,
                told: None,
                named,
                cwd: call.cwd.clone(),
                copy: copy.clone(),
                default_env,
                client: call.client,
                agents,
                // The lanes a session that named this game kept (see `leave_for`) win over one from before.
                lanes: own.map(|lane| (None, lane)).into_iter().chain(lanes).collect(),
                previews,
                diffing: Diffing::Idle,
                diff_due: None,
                diffed: None,
            };
            registered.places = self.place_infos(&state, &session_state);
            state.sessions.insert(session, session_state);
            // Only after a restart: a session that switched games has its lanes.
            let relanes = match (resume, last) {
                (Some(_), Some((place, lane))) if !switched => {
                    self.relanes(&state, index, session, &copy, (&place, lane))
                }
                _ => Vec::new(),
            };
            (session, registered, relanes)
        };
        for relane in relanes {
            self.resume_lane(session, relane);
        }
        (self.changed)();
        if call.pid != 0 {
            self.watch(session, call.pid);
        }
        Ok(registered)
    }

    fn import(&self, call: ImportFolder) -> Result<SyncReply, ControlError> {
        if !call.folder.is_absolute() {
            return Err(ControlError::bad("folder must be an absolute path."));
        }
        let studio = call.pick(&self.engine.studios()).map_err(ControlError::bad)?;
        let imported = self.engine.import(studio, &call.folder, &call.name).map_err(ControlError::bad)?;
        Ok(SyncReply::Imported {
            imported: call.folder,
            files: imported.files.len(),
            skipped: imported.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect(),
        })
    }

    fn approval(&self, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError> {
        let mut state = self.lock();
        // An ended session's approvals never run, even ones the user allowed before it ended.
        Self::session(&state, session)?;
        let asked = state.approvals.get(&approval).filter(|a| a.session == session);
        let gone = "This session waits on no such approval. Its result was already returned, or the session that \
                    asked ended (its client restarted), which denies what was still waiting. Check whether it ran, \
                    then make the call again if it did not.";
        let asked = asked.ok_or_else(|| ControlError::new(gone, 404))?;
        let (workspace, agent, event, env) = (asked.workspace, asked.agent, asked.event, asked.env);
        let at = asked.at;
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| ControlError::bad("The agent is gone"))?;
        let EventKind::Approval(found) = &state.account.workspaces[w].agents[a].events[event].kind else {
            return Err(ControlError::bad("No such approval"));
        };
        match found.state {
            ApprovalState::Pending => {
                let limit = match state.settings.unanswered {
                    Unanswered::Wait => None,
                    Unanswered::Deny10 => Some(Duration::from_secs(10 * 60)),
                    Unanswered::Deny60 => Some(Duration::from_secs(60 * 60)),
                };
                if !limit.is_some_and(|limit| at.elapsed() >= limit) {
                    return Ok(ActionReply::Pending { approval });
                }
                state.account.workspaces[w].agents[a].decide(event, Decision::Deny);
                state.approvals.remove(&approval);
                self.save_agent(&state, workspace, agent);
                drop(state);
                (self.changed)();
                Ok(ActionReply::Denied { reason: "Nobody answered in time.".into() })
            }
            ApprovalState::Allowed | ApprovalState::AllowedForSession | ApprovalState::ByRule(Rule::Allow) => {
                let Some(asked) = state.approvals.get_mut(&approval) else {
                    return Err(ControlError::bad("No such approval"));
                };
                match asked.run {
                    Run::Waiting => {
                        self.start(asked, approval);
                        Ok(ActionReply::Running { approval })
                    }
                    Run::Running => Ok(ActionReply::Running { approval }),
                    Run::Done(_) => match state.approvals.remove(&approval).map(|asked| asked.run) {
                        Some(Run::Done(result)) => result.map(|result| ActionReply::Done { env, result }),
                        _ => Err(ControlError::bad("No such approval")),
                    },
                }
            }
            _ => {
                state.approvals.remove(&approval);
                Ok(ActionReply::Denied { reason: "The user denied it.".into() })
            }
        }
    }

    fn task(&self, session: SessionId, call: SetTask) -> Result<String, ControlError> {
        // A task that ends has all it changed.
        match call.outcome {
            Some(_) => self.refresh_diff(session),
            None => self.refresh_diff_soon(session),
        }
        let title = call.title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        if title.as_ref().is_some_and(|title| title.chars().count() > MAX_TITLE) {
            return Err(ControlError::bad(format!("A title is at most {MAX_TITLE} characters.")));
        }
        if title.is_none() && call.outcome.is_none() {
            return self.tasks(session);
        }
        let reply = {
            let mut state = self.lock();
            let (workspace, current) = self.working(&mut state, session)?;
            let now = SystemTime::now();
            let (w, a) =
                find(&state.account, workspace, current).ok_or_else(|| ControlError::bad("The agent is gone"))?;
            let mut reply = Vec::new();
            let mut agent = current;
            if let Some(title) = title {
                let entry = &mut state.account.workspaces[w].agents[a];
                if entry.live() {
                    // A running task is renamed: refining a title is common, and its work so far is it.
                    reply.push(format!("Your task is now {title}."));
                    entry.title = title;
                    entry.goal = call.goal.unwrap_or_else(|| entry.goal.clone());
                    // The session's first task starts now, so it is at work (see
                    // `Workspace::at_work`). With nothing recorded before, its time worked counts
                    // from here too.
                    if !entry.started {
                        let start = Event { at: now, kind: EventKind::Started };
                        if entry.idle() { entry.events = vec![start].into() } else { entry.events.push(start) }
                    }
                } else {
                    // The last task finished: the next one is a new entry in the same lane and Studio.
                    let next = AgentId(state.account.next_id());
                    let w_state = &mut state.account.workspaces[w];
                    let last = &w_state.agents[a];
                    let mut entry = Agent::start(
                        next,
                        last.client.clone(),
                        title.clone(),
                        last.cwd.clone().unwrap_or_default(),
                        w_state.skill_names(),
                        now,
                    );
                    entry.goal = call.goal.unwrap_or_default();
                    entry.session = last.session;
                    (entry.place, entry.lane, entry.studio) = (last.place.clone(), last.lane, last.studio);
                    entry.session_allows = std::mem::take(&mut w_state.agents[a].session_allows);
                    w_state.agents.push(entry);
                    self.save_agent(&state, workspace, current);
                    state.sessions.get_mut(&session).expect("checked above").agents.push(next);
                    agent = next;
                    reply.push(format!("Started {title}."));
                }
                // Naming a task lists the entry.
                let (w, a) = find(&state.account, workspace, agent).expect("just found or added");
                state.account.workspaces[w].agents[a].started = true;
            }
            if let Some(outcome) = call.outcome {
                let (w, a) = find(&state.account, workspace, agent).expect("just found or added");
                let entry = &mut state.account.workspaces[w].agents[a];
                if !entry.live() {
                    return Err(ControlError::bad("No task is running. Name the next one with title."));
                }
                let (finish, word) = match outcome {
                    TaskOutcome::Done => (Finish::Done, "done"),
                    TaskOutcome::Failed => (Finish::Failed, "failed"),
                };
                entry.finish(finish, call.summary.filter(|s| !s.trim().is_empty()), now);
                entry.started = true;
                reply.push(format!("Marked {} {word}.", entry.title));
            }
            self.save(&state);
            self.save_agent(&state, workspace, agent);
            reply.join(" ")
        };
        self.notifier.notify();
        (self.changed)();
        Ok(reply)
    }

    fn request(&self, session: SessionId, mut call: ActionRequest) -> Result<ActionReply, ControlError> {
        self.refresh_diff_soon(session);
        let mut state = self.lock();
        let (workspace, agent) = self.working(&mut state, session)?;
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| ControlError::bad("The agent is gone"))?;
        let game = &state.account.workspaces[w];
        let linked = |env: Env| game.experience(env).is_some();
        let env = match (call.env, state.sessions[&session].default_env) {
            (Some(env), _) if linked(env) => env,
            (Some(env), _) => {
                let other = Env::ALL.into_iter().find(|&other| linked(other));
                let next = match other {
                    Some(other) => format!(" Pass env {}, its only one.", other.label().to_lowercase()),
                    None => " places link adds its universe ID.".into(),
                };
                return Err(ControlError::bad(format!(
                    "This game has no {} experience in Hangar.{next}",
                    env.label().to_lowercase()
                )));
            }
            // Leaving env out never changes live: a game with only live names it for anything but reads
            // and assets, save a grant, which lets that experience use an asset for good.
            (None, Some(Env::Live))
                if linked(Env::Live)
                    && (call.call.action().writes() || matches!(call.call, CloudCall::GrantAsset { .. })) =>
            {
                return Err(ControlError::bad(format!(
                    "{} changes the live experience, this game's only one, so pass env live to do it there.",
                    call.call.action().label()
                )));
            }
            (None, Some(env)) if linked(env) => env,
            (None, Some(env)) => {
                return Err(ControlError::bad(format!(
                    "This game's {} experience was removed in Hangar after you connected, so pass env to choose one.",
                    env.label().to_lowercase()
                )));
            }
            (None, None) => {
                return Err(ControlError::bad(
                    "This game has no experience in Hangar yet. places link adds its universe IDs.",
                ));
            }
        };
        let action = call.call.action();
        let copy = state.sessions[&session].copy.clone();
        // A file is the agent's, inside its folder, never Hangar's or another folder's.
        let cwd = state.sessions[&session].folder().to_path_buf();
        let file = match &mut call.call {
            CloudCall::UploadAsset { file, .. } => Some(file),
            CloudCall::UpdateAsset { file, .. } => file.as_mut(),
            CloudCall::CreateProduct { fields }
            | CloudCall::EditProduct { fields, .. }
            | CloudCall::CreatePass { fields }
            | CloudCall::EditPass { fields, .. } => fields.icon.as_mut(),
            _ => None,
        };
        if let Some(file) = file {
            let outside = || ControlError::bad("The file must be inside your working directory.");
            *file = inside(&cwd, file).ok_or_else(outside)?;
        }
        // A call that cannot work, or a place it cannot reach, is refused before the user is asked.
        unfit(&call.call).map_or(Ok(()), |problem| Err(ControlError::bad(problem)))?;
        if let Some(place) = named_place(&call.call) {
            state.account.workspaces[w].place_in(place, env).map_err(ControlError::bad)?;
        }
        let env_name = env.label().to_lowercase();
        // A publish replaces the whole place with what the files hold, which most projects do not
        // hold all of (a map kept only in the place), so the agent must say it does.
        if let CloudCall::Publish { place, replace, .. } = &call.call {
            if !replace {
                return Err(ControlError::bad(format!(
                    "publish replaces all of {place} with a build of your files alone: anything kept only in the \
                     published place (map, terrain, lighting, UI made in Studio) is lost. If the files hold the whole \
                     place, pass replace true; else ask the user to publish from Studio."
                )));
            }
            let protected = state.account.workspaces[w].places.iter().any(|p| &p.name == place && p.protected);
            if protected && env == Env::Live {
                return Err(ControlError::bad(format!(
                    "{place} is protected in Hangar: files never reach its live place. Ask the user to publish it \
                     from Studio, or to turn off Protected for it in Settings > Places."
                )));
            }
        }
        let keys = state.account.keys.clone();
        // What the approval shows comes from the call itself, never from the agent's `target`.
        let mut detail = detail(&call.call, &Current::NotRead);
        if let CloudCall::Publish { place, version_type, .. } = &call.call
            && let Ok((p, _)) = state.account.workspaces[w].place_in(place, env)
        {
            let how = match version_type {
                VersionType::Published => "Publishes",
                VersionType::Saved => "Saves, unpublished,",
            };
            let folder = source(&state.account.workspaces[w], p, &copy);
            detail = Some(format!(
                "{how} a new version of {place} on {env_name} built only from the files in {}. It replaces the whole \
                 place: anything kept only in the published place (map, terrain, lighting, UI made in Studio) is \
                 removed.",
                folder.display()
            ));
        }
        let ask = Ask { action, scopes: call.call.scopes(), env, target: describe(&call.call), detail };
        let rules = state.account.rules;
        let outcome = state.account.workspaces[w].request(a, &keys, &rules, ask, SystemTime::now());
        self.append_last(&state, workspace, agent);
        let reply = match outcome {
            hangar_core::Outcome::Denied => {
                ActionReply::Denied { reason: format!("This game's rule denies {} on {env_name}.", action.label()) }
            }
            hangar_core::Outcome::NoKey => ActionReply::Denied {
                reason: format!(
                    "No key in Hangar can do this in this game's {env_name} experience. Ask the user to add one under \
                     Keys, or, if they changed a key on Roblox, to check it again there."
                ),
            },
            hangar_core::Outcome::Allowed | hangar_core::Outcome::Asked(_) => {
                state.next_approval += 1;
                let approval = ApprovalId(state.next_approval);
                // The approval just recorded, the user's to answer or already allowed by the rule.
                let event = state.account.workspaces[w].agents[a].events.len() - 1;
                // What the user is asked to upload, read now so the Inbox can preview it.
                let upload = upload_of(&call.call).and_then(|(file, kind)| crate::uploads::read(file, kind));
                let upload = upload.map(|mut upload| {
                    if let CloudCall::UploadAsset { group, .. } = &call.call {
                        // Uploads go to the group asked for, else the key's owner (`asset_creator`).
                        let picked = match &state.account.workspaces[w].agents[a].events[event].kind {
                            EventKind::Approval(approval) => approval.key.as_str(),
                            _ => "",
                        };
                        let key = state.account.keys.iter().find(|k| k.name == picked);
                        upload.to = Some(match (group, key) {
                            (Some(group), _) => format!("group {group}"),
                            (None, Some(key)) if key.group.is_some() || key.owner != "You" => key.owner.clone(),
                            _ => "your account".into(),
                        });
                    }
                    upload
                });
                if let Some(Event { kind: EventKind::Approval(approval), .. }) =
                    state.account.workspaces[w].agents[a].events.get_mut(event)
                {
                    approval.upload = upload.clone();
                }
                let (job, at) = (Job::Cloud(call.call), Instant::now());
                let mut asked =
                    Asked { session, workspace, agent, event, env, job, copy, upload, at, run: Run::Waiting };
                let reply = match outcome {
                    hangar_core::Outcome::Allowed => {
                        self.start(&mut asked, approval);
                        ActionReply::Running { approval }
                    }
                    _ => {
                        if let Job::Cloud(call) = &asked.job {
                            self.show_current(workspace, agent, event, env, call);
                        }
                        ActionReply::Pending { approval }
                    }
                };
                state.approvals.insert(approval, asked);
                reply
            }
        };
        drop(state);
        (self.changed)();
        Ok(reply)
    }

    fn run_luau(&self, session: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        self.refresh_diff_soon(session);
        let lane = self.playing_lane(session, call.context)?;
        let mut result = hangar_server::luau_result(lane.run(|target| self.engine.run_luau(target, &call)));
        result.unverified = self.unverified(&lane.target, call.context).or(result.unverified.take());
        let error = (!result.ok).then(|| match &result.value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        self.record(session, EventKind::RanLuau { code: call.code, error });
        Ok(result)
    }

    fn studio(&self, session: SessionId, call: StudioCall) -> Result<StudioReply, ControlError> {
        self.refresh_diff_soon(session);
        let lane = self.playing_lane(session, call.context)?;
        let (tool, context) = (call.tool.name(), hangar_server::context(call.context));
        let mut ran = lane.run(|target| self.engine.studio_tool(target, tool, call.args, context));
        // What it changed is the window's to show and revert; the agent's reply already says it.
        let change = ran.as_mut().ok().and_then(|(result, _)| result.as_object_mut()?.remove("change"));
        let change: Option<StudioChange> = change.and_then(|change| serde_json::from_value(change).ok());
        self.record(session, EventKind::StudioTool { tool: tool.into(), change });
        let (result, wrote) = ran.map_err(ControlError::bad)?;
        Ok(StudioReply { result, wrote, unverified: self.unverified(&lane.target, call.context) })
    }

    fn late(&self, session: SessionId, call: LateCommand) -> Result<Value, ControlError> {
        let lane = self.lane_of(session)?;
        lane.run(|target| self.engine.late(target, call.command, call.limit())).map_err(ControlError::bad)
    }

    fn used_tool(&self, session: SessionId, call: UsedTool) -> Result<(), ControlError> {
        self.refresh_diff_soon(session);
        self.record(session, EventKind::StudioTool { tool: call.tool, change: None });
        Ok(())
    }

    fn playtest(&self, session: SessionId, call: Playtest) -> Result<PlaytestStatus, ControlError> {
        self.refresh_diff_soon(session);
        let lane = self.lane_of(session)?;
        let target = &lane.target;
        let (running, players, result) = match call {
            // No player runs the server alone and one is a solo playtest, both in the lane's Studio;
            // more start a local server and that many clients, each a Studio of its own.
            Playtest::Start { players } => {
                let mode = hangar_places::Playtest::with_players(players).map_err(ControlError::bad)?;
                // Only a connected Studio's bridge; one that never said its version predates
                // multiplayer too.
                let status = self.engine.status(target);
                let connected = status.filter(|s| matches!(s.studio, StudioState::Shown | StudioState::Hidden));
                if players > 1 && connected.is_some_and(|s| s.bridge.unwrap_or(0) < MULTIPLAYER_BRIDGE) {
                    return Err(ControlError::bad(
                        "This Studio runs an older Hangar bridge without multiplayer playtests. Update it in \
                         Settings > Agents, then close the lane and open it again.",
                    ));
                }
                (true, players, lane.run(|target| self.engine.start_playtest(target, mode)))
            }
            Playtest::Stop => {
                let playtest = lane.run(|target| self.engine.playtest(target)).ok().flatten();
                let stopped = lane.run(|target| self.engine.stop_playtest(target));
                (false, playtest.map_or(1, hangar_places::Playtest::players), stopped)
            }
        };
        result.map_err(ControlError::bad)?;
        let unverified = if running { self.engine.unverified(target).unwrap_or_default() } else { None };
        let result = if running { "started" } else { "stopped" }.to_string();
        self.record(session, EventKind::Playtest { players, result });
        Ok(PlaytestStatus { running, players, unverified })
    }

    fn output(&self, session: SessionId, call: ReadOutput) -> Result<Output, ControlError> {
        let page = self.lane_of(session)?.run(|target| self.engine.output(target, &call)).map_err(ControlError::bad)?;
        Ok(Output { lines: page.lines.into_iter().map(hangar_server::OutputLine::into_control).collect() })
    }

    fn places(&self, session: SessionId, _: ListPlaces) -> Result<Vec<PlaceInfo>, ControlError> {
        let mut state = self.lock();
        let workspace = self.in_game(&mut state, session)?;
        game(&state, workspace)?;
        Ok(self.place_infos(&state, Self::session(&state, session)?))
    }

    fn open_place(&self, session: SessionId, call: OpenPlace) -> Result<String, ControlError> {
        if call.baseplate || call.file.is_some() {
            return self.open_file(session, call.file.as_deref());
        }
        let (workspace, found) = {
            let mut state = self.lock();
            let outside = Self::session(&state, session)?.workspace.is_none();
            match (outside, call.place_id) {
                // Outside every game, a place by ID is any published place's.
                (true, Some(place_id)) if call.place.is_none() => {
                    (None, ToOpen::Elsewhere { place_id, version: call.version })
                }
                _ => {
                    let workspace = self.in_game(&mut state, session)?;
                    let w = game(&state, workspace)?;
                    (Some(w.id), to_open(w, &call).map_err(ControlError::bad)?)
                }
            }
        };
        let (place_id, universe, version) = match found {
            // Answers once Studio connects for the Studio tools, synced or not.
            ToOpen::Own { name } => {
                let workspace = workspace.ok_or_else(|| ControlError::bad("The game is gone"))?;
                let id = self.place_studio(workspace, &name).map_err(ControlError::bad)?;
                (self.changed)();
                self.engine.wait_studio(&id).map_err(ControlError::bad)?;
                return Ok(format!("Opened {name} in Studio, connected to Hangar. lane open {name} works in it."));
            }
            ToOpen::Published { place_id, universe, version } => (place_id, universe, version),
            // A place none of the game's experiences holds: Roblox says whose it is.
            ToOpen::Elsewhere { place_id, version } => match self.cloud.place_universe(place_id) {
                Ok(universe) => (place_id, universe, version),
                Err(hangar_cloud::Error::NotFound(_)) => {
                    return Err(ControlError::bad(format!("No published place has ID {place_id}.")));
                }
                Err(error) => {
                    return Err(ControlError::new(format!("Roblox did not say whose place it is: {error}"), 502));
                }
            },
        };
        crate::platform::open_link(&studio_link(place_id, universe, version))
            .map_err(|error| ControlError::bad(format!("Could not open Studio: {error}")))?;
        let opening = match version {
            Some(version) => format!("Opening version {version} of place {place_id} in Studio, as a copy"),
            None => format!("Opening place {place_id} in Studio, as it is on Roblox"),
        };
        Ok(format!("{opening}; nothing syncs it. {WORK_IN_IT}"))
    }

    fn lane(&self, session: SessionId, call: LaneCall) -> Result<Option<Lane>, ControlError> {
        // A lane that closes has all that changed there.
        match call {
            LaneCall::Close { .. } => self.refresh_diff(session),
            _ => self.refresh_diff_soon(session),
        }
        self.moved(&mut self.lock(), session)?;
        let owner = caller();
        let (place, hidden, keep_cursor, separate) = match call {
            LaneCall::Close { discard } => return self.close_lane(session, &owner, discard),
            LaneCall::Open { studio: Some(bridge), keep_cursor, .. } => {
                return self.studio_lane(session, bridge, keep_cursor);
            }
            // Outside every game a place is a connected Studio's, by its name or place ID, unless the
            // only game has a place of that name, which the session then gets (see `in_game`).
            LaneCall::Open { place, keep_cursor, .. } if self.picks_studio(session, place.as_deref())? => {
                let bridge = pick_studio(&self.studio_choices(), place.as_deref())
                    .map_err(|error| ControlError::bad(self.name_the_game(error, place.as_deref())))?;
                return self.studio_lane(session, bridge, keep_cursor);
            }
            // A game with one place needs no name; with several the error names them.
            LaneCall::Open { place: None, hidden, keep_cursor, separate, studio: None } => {
                let mut state = self.lock();
                let workspace = self.in_game(&mut state, session)?;
                match game(&state, workspace)?.places.as_slice() {
                    [only] => (only.name.clone(), hidden, keep_cursor, separate),
                    [] => return Err(ControlError::bad("The game has no places yet. See places.")),
                    places => {
                        let names: Vec<&str> = places.iter().map(|p| p.name.as_str()).collect();
                        return Err(ControlError::bad(format!(
                            "Pass place, one of {}, or studio with a Studio's number from sync status.",
                            names.join(", ")
                        )));
                    }
                }
            }
            LaneCall::Open { place: Some(place), hidden, keep_cursor, separate, studio: None } => {
                (place, hidden, keep_cursor, separate)
            }
        };
        let (lane, previous, look, minutes, (mode, project), (two_way, playtest_sync), (instead, built, open_own)) = {
            let mut state = self.lock();
            let workspace = self.in_game(&mut state, session)?;
            let s = Self::session(&state, session)?;
            let copy = s.copy.clone();
            let agent = s.agent().ok_or_else(|| ControlError::bad("The session has no entry"))?;
            let w = game(&state, workspace)?;
            let found = w.places.iter().find(|p| p.name == place);
            let found = found.ok_or_else(|| ControlError::bad(format!("No place named {place}. See places.")))?;
            // A game without a folder works from the place folder the session is in (see `game_for`).
            let game = w.folder.clone().unwrap_or_else(|| copy.clone());
            let key = place_key(workspace, &place);
            // In the game folder itself an agent works in the place's own Studio (lane 0), as the user
            // does, synced or not, and opens it when the user has not; never a protected one, which
            // keeps agents out, nor when it asks for a lane of its own. Its bridge connects for the
            // Studio tools on its own (see Host).
            let in_game = lane_key(&copy) == lane_key(&game);
            let studios = self.engine.studios();
            let user_has = studios.iter().any(|s| s.syncs.as_deref() == Some(key.as_str()));
            let own = in_game && !w.protects(found) && !separate;
            let instead = (user_has && !own && !separate).then(|| {
                let why = match in_game {
                    true => format!("{place} is protected, which keeps agents out of its Studio"),
                    false => "you work in your own working copy".to_string(),
                };
                format!("The user has {place} open in Studio, but {why}, so you got a lane of your own.")
            });
            let built = (own && w.published(found).is_none()).then(|| built_note(found, &studios));
            let folder = match lane_folder(&game, &found.folder, &copy) {
                Some(folder) => folder,
                // The place's own Studio syncs the place's own folder, wherever it is.
                None if own => found.folder.clone(),
                None => {
                    return Err(ControlError::bad(format!(
                        "{place}'s project folder is outside the game folder, so it has no lane."
                    )));
                }
            };
            let target = match (own, separate) {
                (true, _) => TargetId::place(&key),
                (false, false) => TargetId::lane(&key, &lane_key(&copy)),
                // The working copy's folder in a Studio of the session's own, or the owner's.
                (false, true) => TargetId::lane(&key, &separate_name(&copy, session, &owner)),
            };
            // Sessions in the same working copy share a lane and its number, unless separate; numbers
            // count every lane of the place, the session's other owners' too.
            let lanes: Vec<&SessionLane> = state
                .lanes()
                .filter(|(s, l)| s.game() == Some(workspace) && l.place == place)
                .filter(|(s, l)| !(s.id == session && s.has_lane(&owner, l)))
                .map(|(_, l)| l)
                .collect();
            let held = s.works_in(&target);
            let number = match own {
                true => 0,
                false => lanes.iter().find(|l| l.target == target).map(|l| l.number).unwrap_or_else(|| {
                    (1..=u8::MAX).find(|n| !lanes.iter().any(|l| l.number == *n)).unwrap_or(u8::MAX)
                }),
            };
            let mode = (found.mode.clone(), found.project.clone());
            let flags = (found.two_way, found.playtest_sync && state.settings.playtest_sync);
            let lane = SessionLane { place: place.clone(), number, folder, target, bridge: None };
            let look = look(state.settings.new_studios, hidden);
            let minutes = idle_minutes(state.settings.idle_close);
            // A lane on another place (or working copy) replaces the owner's old one once it opens;
            // until then the session and its agent show the new one, so its Studio's state reaches them.
            let before = state.sessions.get_mut(&session).expect("checked above").set_lane(&owner, Some(lane.clone()));
            let mut was = None;
            if let Some((w, a)) = find(&state.account, workspace, agent) {
                let agent_state = &mut state.account.workspaces[w].agents[a];
                was = Some((std::mem::replace(&mut agent_state.place, place.clone()), agent_state.lane));
                agent_state.lane = number;
                self.save_agent(&state, workspace, agent);
            }
            (
                lane,
                (before, was, workspace, agent, held),
                look,
                minutes,
                mode,
                flags,
                (instead, built, own && !user_has),
            )
        };
        let (before, was, workspace, agent, held) = previous;
        self.await_close(&lane.target);
        let opened = (|| -> Result<(StudioState, Option<String>), String> {
            // The place's own Studio is the user's: it stays as they left it, shown or hidden, and
            // open. One the user has not open opens shown, as the window's Open in Studio does.
            if lane.target.lane.is_none() {
                if open_own {
                    self.place_studio(workspace, &lane.place)?;
                    (self.changed)();
                    self.engine.wait_studio(&lane.target)?;
                }
                self.engine.set_agent_keep_cursor(&lane.target, keep_cursor)?;
                (self.changed)();
                let status = self.engine.status(&lane.target).ok_or("The place is gone from Hangar.")?;
                return Ok((status.studio, None));
            }
            let (place_name, lane_name) = (lane.target.place.clone(), lane.target.lane.clone().unwrap_or_default());
            self.engine.add_lane(&place_name, &lane_name, &lane.folder, project.as_deref(), mode)?;
            // A lane follows its place's switches, even while the place itself does not sync.
            if !two_way {
                self.engine.set_writeback(&lane.target, false)?;
            }
            self.engine.set_playtest_sync(&lane.target, playtest_sync)?;
            if let Some(missing) = Self::bridge_missing() {
                self.notice(format!("{}: {missing}", lane.place));
                return Err(missing.to_string());
            }
            let _ = self.engine.set_idle_close(&lane.target, minutes);
            self.engine.set_agent_keep_cursor(&lane.target, keep_cursor)?;
            (self.changed)();
            let (status, said) = self.engine.open_studio(&lane.target, look)?;
            Ok((status.studio, said))
        })();
        let (opened, saved) = match opened {
            Ok(opened) => opened,
            // A Studio still loading was shown for the user (see `Engine::wait_studio`): the lane
            // stays, and opening it again waits for that Studio.
            Err(error) if self.engine.status(&lane.target).is_some_and(|s| s.studio == StudioState::Starting) => {
                if let Some(before) = before.filter(|old| old.target != lane.target) {
                    self.close_lanes(vec![before.target]);
                }
                (self.changed)();
                return Err(ControlError::bad(error));
            }
            Err(error) => {
                // Nothing of a lane that did not open stays: the session and its agent keep what they
                // had, and its sync stops unless another session uses it.
                {
                    let mut state = self.lock();
                    if let Some(s) = state.sessions.get_mut(&session).filter(|s| s.has_lane(&owner, &lane)) {
                        s.set_lane(&owner, before);
                    }
                    if let (Some((place, number)), Some((w, a))) = (was, find(&state.account, workspace, agent)) {
                        let agent_state = &mut state.account.workspaces[w].agents[a];
                        (agent_state.place, agent_state.lane) = (place, number);
                        self.save_agent(&state, workspace, agent);
                    }
                }
                self.close_lanes(vec![lane.target]);
                (self.changed)();
                return Err(ControlError::bad(error));
            }
        };
        if let Some(before) = before.filter(|old| old.target != lane.target) {
            self.close_lanes(vec![before.target]);
        }
        self.record(
            session,
            EventKind::Lane { place: lane.place.clone(), lane: lane.number, open: true, saved: saved.clone() },
        );
        let status = self.engine.status(&lane.target);
        let syncs = lane.target.lane.is_some() || status.as_ref().is_some_and(|s| s.sync.state != SyncState::Off);
        // What a lane's files could not load, such as a gitignored folder its working copy lacks.
        let errors = match lane.target.lane {
            Some(_) => status.map(|s| s.sync.errors.into_iter().take(5).collect()).unwrap_or_default(),
            None => Vec::new(),
        };
        let shared = self.sharing(session, &lane.target);
        let (place, number, folder, studio) = (lane.place, lane.number, lane.folder, studio(opened));
        Ok(Some(Lane {
            place,
            lane: number,
            folder,
            studio,
            syncs,
            instead,
            built,
            picked: false,
            preview: None,
            shared,
            held,
            saved,
            errors,
        }))
    }

    fn log(&self, session: SessionId, call: SyncLog) -> Result<Vec<String>, ControlError> {
        let target = match call.place {
            Some(place) => {
                let workspace = self.in_game(&mut self.lock(), session)?;
                let id = TargetId::place(&place_key(workspace, &place));
                self.engine.status(&id).map(|_| id).ok_or_else(|| {
                    ControlError::bad(format!("{place} has not synced since Hangar started, or is no place here."))
                })?
            }
            None => self.lane_of(session)?.target,
        };
        let lines = self.engine.logs(&target);
        let keep = call.limit.unwrap_or(200) as usize;
        Ok(lines.into_iter().rev().take(keep).rev().map(|line| line.text).collect())
    }

    fn sync(&self, session: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
        match call {
            SyncCall::Status => {
                let (lane, places) = {
                    let mut state = self.lock();
                    self.moved(&mut state, session)?;
                    let s = Self::session(&state, session)?;
                    let w = state.account.workspaces.iter().find(|w| Some(w.id) == s.workspace);
                    let places: Vec<(String, TargetId)> = w.map_or_else(Vec::new, |w| {
                        w.places.iter().map(|p| (p.name.clone(), TargetId::place(&place_key(w.id, &p.name)))).collect()
                    });
                    (s.lane(&caller()).cloned(), places)
                };
                // Lane zero is the place itself. Query it once so even a concurrent change
                // cannot list the same Studio with two different sets of conflicts.
                let places = places.into_iter().filter(|(_, id)| lane.as_ref().is_none_or(|l| &l.target != id));
                let current = lane.as_ref().and_then(|l| {
                    let name = match l.number {
                        0 => l.place.clone(),
                        n => format!("{} lane {n}", l.place),
                    };
                    self.engine.status(&l.target).map(|s| target_sync(name, s))
                });
                let places = places
                    .filter_map(|(name, id)| self.engine.status(&id).map(|status| target_sync(name, status)))
                    .filter(|t| t.state != hangar_core::SyncState::Off);
                let studios = {
                    let state = self.lock();
                    let open = self.engine.studios().into_iter();
                    open.map(|s| OpenStudio { syncs: s.syncs.as_deref().and_then(|t| target_label(&state, t)), ..s })
                        .collect()
                };
                Ok(SyncReply::Status { targets: current.into_iter().chain(places).collect(), studios })
            }
            SyncCall::Build { path, place } => {
                let (folder, mode, cwd) = {
                    let mut state = self.lock();
                    let workspace = self.in_game(&mut state, session)?;
                    let (s, w) = (Self::session(&state, session)?, game(&state, workspace)?);
                    let name = place.or_else(|| s.lane(&caller()).map(|l| l.place.clone()));
                    let name = name.or_else(|| w.places.first().map(|p| p.name.clone()));
                    let name = name.ok_or_else(|| ControlError::bad("The game has no places."))?;
                    let found = w.places.iter().find(|p| p.name == name);
                    let found =
                        found.ok_or_else(|| ControlError::bad(format!("No place named {name}. See places.")))?;
                    let game = w.folder.as_deref();
                    let game = game.ok_or_else(|| ControlError::bad("The game has no folder set in Hangar."))?;
                    let folder = lane_folder(game, &found.folder, &s.copy).ok_or_else(|| {
                        ControlError::bad(format!(
                            "{name}'s project folder is outside the game folder, so it cannot be built."
                        ))
                    })?;
                    (folder, found.mode.clone(), s.folder().to_path_buf())
                };
                let out = inside(&cwd, &path)
                    .filter(|out| out.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rbxl")))
                    .ok_or_else(|| ControlError::bad("path must be an .rbxl file inside your working directory."))?;
                let place = hangar_places::place_file(&folder, &mode).map_err(ControlError::bad)?;
                let write = |out: &Path| {
                    std::fs::create_dir_all(out.parent().unwrap_or(out)).and_then(|()| std::fs::write(out, place))
                };
                write(&out).map_err(|e| ControlError::bad(format!("Could not write {}: {e}", out.display())))?;
                Ok(SyncReply::Built { built: out })
            }
            SyncCall::Barrier => {
                let (lane, engine) = (self.lane_of(session)?, &self.engine);
                let barrier = lane.run(|target| engine.barrier(target).map(|b| (b, engine.kept_once(target))));
                Ok(match barrier.map_err(ControlError::bad)? {
                    (Barrier::Synced(synced), note) => SyncReply::Synced { synced, note },
                    (Barrier::Unverified(unverified), _) => SyncReply::Unverified { unverified },
                })
            }
            // Only the session's own lane: a place's divergences are the user's to settle.
            SyncCall::Resolve { keys, keep } => {
                let resolved = self.lane_of(session)?.run(|target| self.engine.resolve(target, &keys, keep));
                let resolved = resolved.map_err(ControlError::bad)?;
                Ok(SyncReply::Resolved { resolved })
            }
            // Likewise only its own lane. A pull writes inside the working copy, like import.
            SyncCall::Rojo(action) => {
                let rojo = self.lane_of(session)?.run(|target| self.engine.rojo(target, &action));
                let rojo = rojo.map_err(ControlError::bad)?;
                self.refresh_diff(session);
                Ok(SyncReply::Rojo { rojo })
            }
            SyncCall::Select { path } => {
                let lane = self.lane_of(session)?;
                let folder = self.engine.status(&lane.target).map(|s| s.folder).unwrap_or_default();
                let cwd = Self::session(&self.lock(), session)?.folder().to_path_buf();
                let file = inside(&cwd, &path).filter(|file| inside(&folder, file).is_some()).ok_or_else(|| {
                    ControlError::bad(
                        "path must be a file or folder inside your lane's folder, from your working directory.",
                    )
                })?;
                let selected = lane.run(|target| self.engine.select(target, &file)).map_err(ControlError::bad)?;
                Ok(SyncReply::Selected { selected })
            }
            // Reads a Studio and writes only inside the session's working directory, like build, so
            // no rule gates it: rules gate keyed Open Cloud actions.
            SyncCall::Import { studio, path, name } => {
                let cwd = Self::session(&self.lock(), session)?.folder().to_path_buf();
                let folder = inside(&cwd, &path)
                    .ok_or_else(|| ControlError::bad("path must be a folder inside your working directory."))?;
                let name = name
                    .or_else(|| folder.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "Imported".into());
                let imported = self.engine.import(studio, &folder, &name).map_err(ControlError::bad)?;
                self.refresh_diff(session);
                Ok(SyncReply::Imported {
                    imported: folder,
                    files: imported.files.len(),
                    skipped: imported.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect(),
                })
            }
        }
    }

    fn render(&self, session: SessionId, call: Render) -> Result<Rendered, ControlError> {
        // A saved video needs no Studio, only the agent's folder (or Hangar's videos) to read it from.
        if call.saved().is_some() {
            let folder = Self::session(&self.lock(), session)?.folder().to_path_buf();
            return self.engine.storyboard(&folder, &call).map_err(ControlError::bad);
        }
        if call.fills_screen() && !self.lock().settings.fullscreen_recordings {
            return Err(ControlError::bad(
                "Full-screen recordings are off in Hangar's Settings (Agents, Studio). Record without fullscreen, or \
                 ask the user to turn them on.",
            ));
        }
        self.lane_of(session)?.run(|target| self.engine.render(target, &call)).map_err(ControlError::bad)
    }

    fn skills(&self, session: SessionId, _: ListSkills) -> Result<Vec<SkillSummary>, ControlError> {
        Ok(self.session_skills(session)?.iter().map(summary).collect())
    }

    fn skill(&self, session: SessionId, call: GetSkill) -> Result<SkillReply, ControlError> {
        let all = self.session_skills(session)?;
        let skill = all.into_iter().find(|skill| skill.name == call.name);
        let skill = skill.ok_or_else(|| ControlError::new(format!("No skill named {}", call.name), 404))?;
        // What the last update check found; agents only read it, the user updates in Hangar.
        let update = skill.source.as_ref().and_then(|source| {
            let remote = self.sources.cached(&source.url)?.remote?;
            Some(skills::update(&skill, &remote.hash()) != Some(skills::Update::Current))
        });
        let source = skill.source.map(|source| source.url);
        Ok(SkillReply { name: skill.name, summary: skill.summary, body: skill.body, source, update })
    }

    fn end(&self, session: SessionId, _: EndSession) -> Result<(), ControlError> {
        self.end_session(session);
        Ok(())
    }

    fn place_sync(&self, session: SessionId, call: PlaceSync) -> Result<String, ControlError> {
        let (workspace, name) = {
            let mut state = self.lock();
            let workspace = self.in_game(&mut state, session)?;
            let (s, w) = (Self::session(&state, session)?, game(&state, workspace)?);
            let only = || match w.places.as_slice() {
                [only] => Some(only.name.clone()),
                _ => None,
            };
            let name = call.place.or_else(|| s.lane(&caller()).map(|l| l.place.clone())).or_else(only);
            let name = name.ok_or_else(|| ControlError::bad("Pass place: the game has several. See places."))?;
            let found = w.places.iter().find(|p| p.name == name);
            let found = found.ok_or_else(|| ControlError::bad(format!("No place named {name}. See places.")))?;
            if w.protects(found) {
                return Err(ControlError::bad(format!(
                    "{name} is protected, so its sync is the user's. lane open gives you a Studio of your own."
                )));
            }
            (w.id, name)
        };
        // After the window's commands for the place, so the user's last click and this stay in order.
        let (tx, rx) = std::sync::mpsc::channel();
        let (on, key) = (call.on, place_key(workspace, &name));
        let place = name.clone();
        self.in_order(key, move |hub| _ = tx.send(hub.set_sync(workspace, &place, on)));
        let done = rx.recv().map_err(|_| ControlError::new("The sync did not answer", 500))?;
        done.map_err(ControlError::bad)?;
        Ok(match on {
            true => format!("{name} syncs now. Studios that open it connect as the user's do."),
            false => format!("{name}'s sync is off."),
        })
    }

    fn setup(&self, session: SessionId, call: Setup) -> Result<SetupInfo, ControlError> {
        Self::session(&self.lock(), session)?;
        let mut installed = match call.install {
            true => Some(self.install_bridge_now().map_err(ControlError::bad)?),
            false => None,
        };
        if call.rojo {
            self.install_rojo_plugin(false);
            let rojo = "Hangar's Rojo plugin is installing. Call setup again to see it there.";
            installed = Some(installed.map_or(rojo.to_string(), |bridge| format!("{bridge} {rojo}")));
        }
        let bridge = bridge_status(&self.data);
        Ok(SetupInfo {
            bridge_installed: bridge.installed,
            bridge_version: bridge.version,
            bridge_older_build: bridge.older_build,
            bridge_bundled: bridge.bundled,
            rojo: bridge.rojo.state,
            studio: studio_installed(),
            installed,
        })
    }

    fn studios(&self, session: SessionId, _: ListStudios) -> Result<Vec<StudioChoice>, ControlError> {
        self.moved(&mut self.lock(), session)?;
        Ok(self.studio_choices())
    }

    fn save_place(&self, session: SessionId, call: hangar_control::SaveStudio) -> Result<String, ControlError> {
        let lane = self.lane_of(session)?;
        let saved = lane.run(|target| self.engine.save_studio(target, call.notes.as_deref()));
        let saved = saved.map_err(ControlError::bad)?;
        self.record(session, EventKind::StudioTool { tool: "save".into(), change: None });
        Ok(saved)
    }

    fn games(
        &self,
        session: SessionId,
        _: hangar_control::ListGames,
    ) -> Result<Vec<hangar_control::GameInfo>, ControlError> {
        let state = self.lock();
        Self::session(&state, session)?;
        let info = |w: &Workspace| hangar_control::GameInfo {
            name: w.name.clone(),
            places: w.places.iter().map(|p| p.name.clone()).collect(),
        };
        Ok(state.account.workspaces.iter().filter(|w| w.folder.is_some()).map(info).collect())
    }

    fn add_game(&self, session: SessionId, call: hangar_control::AddGame) -> Result<String, ControlError> {
        let (cwd, inside) = {
            let state = self.lock();
            let s = Self::session(&state, session)?;
            (s.cwd.clone(), s.workspace.is_some() && s.named.is_none())
        };
        let folder = normalize(&cwd.join(call.folder));
        let known = game_for(&self.lock().account, &folder).is_some();
        if !known {
            self.adopt(&folder);
        }
        let state = self.lock();
        let Some((index, _)) = game_for(&state.account, &folder) else {
            return Err(ControlError::bad(format!(
                "Found no Roblox project to add in {}. Pass the folder that holds its project file \
                 (default.project.json), or a folder in its git repo.",
                folder.display()
            )));
        };
        let w = &state.account.workspaces[index];
        let places: Vec<&str> = w.places.iter().map(|p| p.name.as_str()).collect();
        let (name, places) = (&w.name, places.join(", "));
        let added = match known {
            true => format!("The game {name} is in Hangar already. Places: {places}."),
            false => format!("Added the game {name} to Hangar. Places: {places}."),
        };
        Ok(match inside {
            true => format!("{added} Agents started in its folder work on it; you stay in your own game."),
            false => format!("{added} To work on it, pass game {name} to lane open or task."),
        })
    }

    fn place_change(&self, session: SessionId, call: PlaceChange) -> Result<ActionReply, ControlError> {
        let mut state = self.lock();
        let (workspace, agent) = self.working(&mut state, session)?;
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| ControlError::bad("The agent is gone"))?;
        let s = &state.sessions[&session];
        let (cwd, copy) = (s.folder().to_path_buf(), s.copy.clone());
        let game = &state.account.workspaces[w];
        let edit = place_edit(game, call, &cwd, &copy).map_err(ControlError::bad)?;
        let (env, target, detail) = edit.describe(&game.name);
        let new = |env| edit.universes().get(env).is_some() && game.experience(env).is_none();
        let frees = Env::ALL.into_iter().any(|env| new(env) && state.account.frees(game, env));
        let touches = [Some(Touches::Places), frees.then_some(Touches::Safeguards)];
        let rule = state.settings.agent_changes.strictest(touches.into_iter().flatten());
        let change = hangar_core::Change { action: hangar_core::Action::Places, env, target, detail, rule };
        Ok(self.ask_change(state, session, (w, a), copy, change, Job::Places(edit)))
    }

    fn app(&self, session: SessionId, call: AppCall) -> Result<ActionReply, ControlError> {
        self.change_app(session, call)
    }
}

impl Hub {
    /// Records that the agent at `at` of the account asks for `change`, and starts `job` when the
    /// user's rule for it allows it; with Ask it starts once the user allows it.
    fn ask_change(
        &self,
        mut state: MutexGuard<'_, State>,
        session: SessionId,
        (w, a): (usize, usize),
        copy: PathBuf,
        change: hangar_core::Change,
        job: Job,
    ) -> ActionReply {
        let env = change.env;
        let outcome = state.account.workspaces[w].request_change(a, change, SystemTime::now());
        let game = &state.account.workspaces[w];
        let (workspace, agent, event) = (game.id, game.agents[a].id, game.agents[a].events.len() - 1);
        self.append_last(&state, workspace, agent);
        if outcome == hangar_core::Outcome::Denied {
            drop(state);
            (self.changed)();
            let reason = "The user does not let agents make this change (Agents may change, in Settings > Agents).";
            return ActionReply::Denied { reason: reason.into() };
        }
        state.next_approval += 1;
        let approval = ApprovalId(state.next_approval);
        let at = Instant::now();
        let mut asked = Asked { session, workspace, agent, event, env, job, copy, upload: None, at, run: Run::Waiting };
        let reply = match outcome {
            hangar_core::Outcome::Allowed => {
                self.start(&mut asked, approval);
                ActionReply::Running { approval }
            }
            _ => ActionReply::Pending { approval },
        };
        state.approvals.insert(approval, asked);
        drop(state);
        (self.changed)();
        reply
    }

    /// Registers a session whose folder is in no game: no game and no entry, only the Studio tools
    /// on the Studios connected to Hangar (see `studio_of`).
    fn register_outside(&self, call: Register) -> Result<Registered, ControlError> {
        let registered = {
            let mut state = self.lock();
            // Saved at once, so a host that restarts never hands the id out again.
            let session = SessionId(state.account.next_id());
            self.save(&state);
            let s = Session {
                id: session,
                workspace: None,
                joined: None,
                told: None,
                named: None,
                copy: normalize(&call.cwd),
                cwd: call.cwd.clone(),
                default_env: None,
                client: call.client.clone(),
                agents: Vec::new(),
                lanes: BTreeMap::new(),
                previews: BTreeMap::new(),
                diffing: Diffing::Idle,
                diff_due: None,
                diffed: None,
            };
            state.sessions.insert(session, s);
            Self::outside_registered(&mut state, session)
        };
        let registered = registered.ok_or_else(|| ControlError::new("The session went away", 500))?;
        track(Usage::AgentConnected { client: Client::of(&call.client.name) });
        if call.pid != 0 {
            self.watch(registered.session, call.pid);
        }
        Ok(registered)
    }

    /// Makes an allowed place change, checked again against the game as it is now, as the window's
    /// Edit game, Add place and Edit place do. Answers what changed, in a sentence.
    fn edit_places(&self, workspace: WorkspaceId, edit: &PlaceEdit) -> Result<Value, ControlError> {
        let (commands, done) = {
            let state = self.lock();
            let w = game(&state, workspace)?;
            check_edit(w, edit).map_err(ControlError::bad)?;
            let mut commands = Vec::new();
            let universes = edit.universes();
            if universes != PlaceIds::default() {
                let universe = |env| universes.get(env).or_else(|| w.experience(env).map(|e| e.universe_id));
                let (live, test) = (universe(Env::Live), universe(Env::Test));
                let (name, folder) = (w.name.clone(), w.folder.clone());
                commands.push(Command::SaveWorkspace { workspace: Some(workspace), name, live, test, folder });
            }
            match edit {
                PlaceEdit::Add { name, folder, ids, .. } => {
                    let mode = discover::project(folder, w.folder.as_deref()).adopt_mode();
                    let new = state.settings.new_places;
                    commands.push(new.add(workspace, name.clone(), *ids, folder.clone(), None, mode));
                }
                PlaceEdit::Link { place, ids, .. } => {
                    let index = w.places.iter().position(|p| &p.name == place);
                    let index = index.ok_or_else(|| ControlError::bad(format!("No place named {place}.")))?;
                    let p = &w.places[index];
                    let ids = PlaceIds { live: ids.live.or(p.ids.live), test: ids.test.or(p.ids.test) };
                    let (folder, project, mode) = (p.folder.clone(), p.project.clone(), p.mode.clone());
                    commands.push(Command::EditPlace { workspace, place: index, ids, folder, project, mode });
                }
            }
            (commands, edit.describe(&w.name).1)
        };
        for command in commands {
            self.command(command);
        }
        // The approval's line, "add Lobby to MyGame ...", as done.
        let rest = done.split_once(' ').map_or(done.as_str(), |(_, rest)| rest);
        let verb = if matches!(edit, PlaceEdit::Add { .. }) { "Added" } else { "Linked" };
        Ok(Value::String(format!("{verb} {rest}.")))
    }
}

/// The game `workspace`, or why it is gone.
fn game(state: &State, workspace: WorkspaceId) -> Result<&Workspace, ControlError> {
    state.account.workspaces.iter().find(|w| w.id == workspace).ok_or_else(|| ControlError::bad("The game is gone"))
}

impl PlaceEdit {
    /// The game's experiences it links.
    fn universes(&self) -> PlaceIds {
        match self {
            PlaceEdit::Add { universes, .. } | PlaceEdit::Link { universes, .. } => *universes,
        }
    }

    /// For the approval: the experience it touches (live when anything live is), a line naming
    /// the whole change in `game`, and the folder a new place syncs from.
    fn describe(&self, game: &str) -> (Env, String, Option<String>) {
        let (ids, universes) = match self {
            PlaceEdit::Add { ids, universes, .. } | PlaceEdit::Link { ids, universes, .. } => (*ids, *universes),
        };
        let env = if ids.live.is_some() || universes.live.is_some() { Env::Live } else { Env::Test };
        let mut parts = Vec::new();
        for env in [Env::Live, Env::Test] {
            let name = env.label().to_lowercase();
            parts.extend(ids.get(env).map(|id| format!("{name} place {id}")));
            parts.extend(universes.get(env).map(|id| format!("{name} experience {id}")));
        }
        let parts = parts.join(", ");
        match self {
            PlaceEdit::Add { name, folder, .. } => {
                let with = if parts.is_empty() { String::new() } else { format!(" with {parts}") };
                (env, format!("add {name} to {game}{with}"), Some(format!("Folder: {}", folder.display())))
            }
            PlaceEdit::Link { place, ids, .. } if *ids == PlaceIds::default() => {
                (env, format!("link {parts} to {game}, for {place}"), None)
            }
            PlaceEdit::Link { place, .. } => (env, format!("link {parts} to {place} in {game}"), None),
        }
    }
}

/// The longest place name an agent may give.
const MAX_PLACE_NAME: usize = 100;

/// `call` as a change to `game`, from a session working in `cwd` (`Session::folder`) with the game
/// folder at `copy` in its working copy; or why it cannot be made. Every ID is a positive integer,
/// a new place's name is unique in the game, and a folder is one inside `cwd`.
fn place_edit(game: &Workspace, call: PlaceChange, cwd: &Path, copy: &Path) -> Result<PlaceEdit, String> {
    let ids = |link: &PlaceLink| -> Result<(PlaceIds, PlaceIds), String> {
        let ids = [link.place_id, link.live_universe, link.test_universe];
        if ids.iter().flatten().any(|id| *id == 0) {
            return Err("IDs are positive integers.".into());
        }
        let place = match (link.place_id, link.env) {
            (Some(id), Some(Env::Live)) => PlaceIds { live: Some(id), test: None },
            (Some(id), Some(Env::Test)) => PlaceIds { live: None, test: Some(id) },
            (Some(_), None) => return Err("Pass env with place_id: the experience it is a place of.".into()),
            (None, Some(_)) => return Err("env goes with place_id.".into()),
            (None, None) => PlaceIds::default(),
        };
        Ok((place, PlaceIds { live: link.live_universe, test: link.test_universe }))
    };
    let edit = match call {
        PlaceChange::Add { name, folder, link } => {
            let (ids, universes) = ids(&link)?;
            let name = name.trim().to_string();
            let bad = |c: char| c.is_control() || matches!(c, '/' | '\\');
            if name.is_empty() || name.chars().count() > MAX_PLACE_NAME || name.chars().any(bad) {
                return Err(format!("A place name is 1 to {MAX_PLACE_NAME} characters, without / or \\."));
            }
            // A folder in the working copy is the same folder in the game's.
            let root = game.folder.clone().unwrap_or_else(|| copy.to_path_buf());
            let folder = match folder {
                Some(folder) => {
                    let inside = inside(cwd, &folder).filter(|f| f.is_dir());
                    let inside = inside.ok_or("folder must be a folder inside your working directory.")?;
                    relative(copy, &inside).map_or(inside, |rest| normalize(&root).join(rest))
                }
                None => root,
            };
            PlaceEdit::Add { name, folder, ids, universes }
        }
        PlaceChange::Link { place, link } => {
            let (ids, universes) = ids(&link)?;
            if ids == PlaceIds::default() && universes == PlaceIds::default() {
                return Err("link needs place_id with env, live_universe or test_universe.".into());
            }
            PlaceEdit::Link { place, ids, universes }
        }
    };
    check_edit(game, &edit)?;
    Ok(edit)
}

/// Whether `edit` still fits `game`: a new place's name is free (in any case), a linked place is
/// there, and nothing it sets replaces an ID the game has (`app` does), or is
/// another place's.
fn check_edit(game: &Workspace, edit: &PlaceEdit) -> Result<(), String> {
    let (ids, own) = match edit {
        PlaceEdit::Add { name, ids, .. } => {
            if game.places.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
                return Err(format!("{} already has a place named {name}. Pick another name.", game.name));
            }
            (*ids, None)
        }
        PlaceEdit::Link { place, ids, .. } => {
            let found = game.places.iter().find(|p| &p.name == place);
            let found = found.ok_or_else(|| format!("No place named {place}. See places."))?;
            (*ids, Some(found))
        }
    };
    for env in [Env::Live, Env::Test] {
        let name = env.label().to_lowercase();
        if let Some(id) = ids.get(env) {
            if let Some(had) = own.and_then(|p| p.ids.get(env)).filter(|had| *had != id) {
                return Err(format!("That place already has {name} place {had}; app place changes it."));
            }
            let mut others = game.places.iter().filter(|p| own.is_none_or(|own| own.name != p.name));
            if let Some(other) = others.find(|p| p.ids.get(env) == Some(id)) {
                return Err(format!("{} already has {name} place {id}.", other.name));
            }
        }
        if let Some(id) = edit.universes().get(env)
            && let Some(had) = game.experience(env).map(|e| e.universe_id).filter(|had| *had != id)
        {
            return Err(format!("{} already has the {name} experience {had}; app game changes it.", game.name));
        }
    }
    Ok(())
}

impl Hub {
    /// How many other sessions work in `target`'s Studio.
    fn sharing(&self, session: SessionId, target: &TargetId) -> usize {
        let state = self.lock();
        state.sessions.values().filter(|s| s.id != session && s.works_in(target)).count()
    }

    /// Closes the lane `owner` works in. The last to leave a lane's Studio closes it, once what lives
    /// only there is saved (see `Engine::close_studio`), which the reply says; when that fails the
    /// lane stays, with its Studio, unless `discard`. A session from outside every game leaves the
    /// game it joined with its last lane there (see `settle_game`).
    fn close_lane(&self, session: SessionId, owner: &Caller, discard: bool) -> Result<Option<Lane>, ControlError> {
        let (lane, last, preview) = {
            let mut state = self.lock();
            let s = Self::session(&state, session)?;
            if owner.is_some() && !s.lanes.contains_key(owner) && s.lanes.contains_key(&None) {
                return Err(ControlError::bad(
                    "This owner has no lane of its own; it works in the session's lane, which stays open. \
                     Close that one without owner.",
                ));
            }
            let Some(lane) = state.sessions.get_mut(&session).and_then(|s| s.set_lane(owner, None)) else {
                if let Some(message) = state.sessions[&session].previews.get(owner).and_then(Preview::pending) {
                    return Err(ControlError::bad(message));
                }
                return Ok(None);
            };
            let last = !state.sessions.values().any(|s| s.works_in(&lane.target));
            let s = state.sessions.get_mut(&session).expect("checked above");
            let preview = if last && let Some(bridge) = s.preview_bridge(owner, &lane) {
                s.previews.insert(owner.clone(), Preview::Closing(bridge))
            } else {
                None
            };
            (lane, last, preview)
        };
        // A picked window belongs to the user unless this caller opened that exact file
        // preview. A shared Studio stays open until the last caller leaves.
        let closes = last && lane.target.lane.is_some() && self.engine.opened_by_hangar(&lane.target);
        let edits = if discard { Unwritten::Lose } else { Unwritten::Refuse };
        let saved = match (closes, preview) {
            (true, _) => match self.engine.close_studio(&lane.target, edits) {
                Ok(saved) => match (saved, self.engine.kept_journal(&lane.target)) {
                    (Some(saved), Some(kept)) => Some(format!("{saved} {kept}")),
                    (saved, kept) => saved.or(kept),
                },
                Err(error) => {
                    if let Some(s) = self.lock().sessions.get_mut(&session) {
                        s.set_lane(owner, Some(lane));
                    }
                    // Only the agent's way out: the error says how to keep what it can.
                    let hint = "lane close with discard true closes it anyway, losing that.";
                    let error = if discard { error } else { format!("{error} Or {hint}") };
                    return Err(ControlError::bad(error));
                }
            },
            _ if !last => Some("Window stays open. Another agent still uses this Studio. You detached.".into()),
            (_, Some(Preview::Open(preview))) => {
                let result = self.engine.close_preview(&preview, &lane.target, discard);
                if let Some(s) = self.lock().sessions.get_mut(&session) {
                    if result.is_err() {
                        s.previews.insert(owner.clone(), Preview::Open(preview));
                        s.lanes.entry(owner.clone()).or_insert(lane.clone());
                    } else {
                        s.previews.remove(owner);
                    }
                }
                Some(result.map_err(ControlError::bad)?)
            }
            _ if lane.target.place.starts_with(STUDIO_KEY) => {
                Some("Window stays open. You detached from a Studio you do not own. Leave it open.".into())
            }
            _ if lane.target.lane.is_none() => Some("The place's own Studio stays open. You detached.".into()),
            _ => None,
        };
        let (place, number) = (lane.place.clone(), lane.number);
        self.record(session, EventKind::Lane { place: place.clone(), lane: number, open: false, saved: saved.clone() });
        self.close_lanes(vec![lane.target]);
        self.settle_game(session);
        // A clean project close has no save note. Reserve an empty reply for no active lane.
        let report = match (closes, saved) {
            (true, Some(note)) => format!("Your project lane is closed. {note}"),
            (true, None) => "Your project lane is closed.".into(),
            (false, Some(message)) => message,
            (false, None) => "You detached from the lane. Hangar could not confirm the window closed.".into(),
        };
        Ok(Some(Lane {
            place,
            lane: number,
            folder: lane.folder,
            studio: Studio::Closed,
            syncs: false,
            instead: None,
            built: None,
            picked: lane.bridge.is_some(),
            preview: None,
            shared: 0,
            held: false,
            saved: Some(report),
            errors: Vec::new(),
        }))
    }

    /// Puts the session in the open Studio `bridge`, as `sync status` numbers it: the place or lane
    /// it belongs to, or, for a place none has (a baseplate, a place file, a place of no game), a
    /// target of its own that syncs nothing and goes once no session works there. Never a protected
    /// place's Studio, which keeps agents out.
    fn studio_lane(
        &self,
        session: SessionId,
        bridge: u64,
        keep_cursor: Option<bool>,
    ) -> Result<Option<Lane>, ControlError> {
        let missing = || ControlError::bad(format!("No open Studio is numbered {bridge}. See sync status."));
        let open = self.engine.studios().into_iter().find(|s| s.bridge == bridge).ok_or_else(missing)?;
        let (cwd, existing) = {
            let state = self.lock();
            let cwd = Self::session(&state, session)?.cwd.clone();
            match open.syncs.as_deref() {
                None => (cwd, None),
                Some(syncs) => {
                    let found = Self::studio_target(&state, &open, syncs)?;
                    (cwd, Some(found))
                }
            }
        };
        match existing {
            None => self.studio_lane_new(session, &open, cwd, keep_cursor),
            Some((place, number, target)) => {
                let lane = SessionLane { place, number, folder: cwd, target, bridge: Some(bridge) };
                self.enter_studio(session, lane, keep_cursor)
            }
        }
    }

    /// The target an open Studio's bridge reports to (`syncs`, its id), with its label and lane
    /// number, for `studio_lane`; refused for a protected place's.
    fn studio_target(state: &State, open: &OpenStudio, syncs: &str) -> Result<(String, u8, TargetId), ControlError> {
        let target = match syncs.split_once('/') {
            Some((place, lane)) => TargetId { place: place.into(), lane: Some(lane.into()) },
            None => TargetId::place(syncs),
        };
        let protects =
            |w: &Workspace| w.places.iter().any(|p| w.protects(p) && place_key(w.id, &p.name) == target.place);
        if target.lane.is_none() && state.account.workspaces.iter().any(protects) {
            return Err(ControlError::bad(format!(
                "{} is protected, which keeps agents out of its Studio.",
                open.name
            )));
        }
        let label = target_label(state, syncs).unwrap_or_else(|| open.name.clone());
        let number = state.lanes().find(|(_, l)| l.target == target).map_or(0, |(_, l)| l.number);
        Ok((label, number, target))
    }

    /// `studio_lane` for a Studio no target has: one of its own, by its place.
    fn studio_lane_new(
        &self,
        session: SessionId,
        open: &OpenStudio,
        cwd: PathBuf,
        keep_cursor: Option<bool>,
    ) -> Result<Option<Lane>, ControlError> {
        let (key, place) = match open.place_id {
            0 => (format!("{STUDIO_KEY}{}", open.name), StudioPlace::Local { file: open.name.clone() }),
            id => {
                let place = StudioPlace::Published { place_id: id, universe_id: open.universe_id };
                (format!("{STUDIO_KEY}{id}"), place)
            }
        };
        let target = self.engine.add_studio(&key, place, &cwd).map_err(ControlError::bad)?;
        let lane = SessionLane { place: open.name.clone(), number: 0, folder: cwd, target, bridge: Some(open.bridge) };
        self.enter_studio(session, lane, keep_cursor)
    }

    /// Makes `lane`, an open Studio's, the lane of the call's owner, once its bridge reports there.
    /// A session from outside every game joins the game whose Studio it is (see `settle_game`), and
    /// registers again to hear so before it carries on (see `told`).
    fn enter_studio(
        &self,
        session: SessionId,
        lane: SessionLane,
        keep_cursor: Option<bool>,
    ) -> Result<Option<Lane>, ControlError> {
        let owner = caller();
        let (before, held, preview) = {
            let mut state = self.lock();
            if state
                .sessions
                .values()
                .flat_map(|s| s.previews.values())
                .any(|p| matches!(p, Preview::Closing(bridge) if Some(*bridge) == lane.bridge))
            {
                return Err(ControlError::bad("This preview is closing. Check sync status before selecting it again."));
            }
            // A session outside every game records in the one game it joined, so its lanes stay in
            // one game (see `settle_game`). Checked and taken under one lock, so two owners entering
            // Studios of different games at once cannot both pass. A Studio target made for this one
            // goes again.
            let s = Self::session(&state, session)?;
            let game = game_of(&state.account, &lane.target).filter(|_| s.workspace.is_none());
            let others = s.lanes.iter().filter(|(held, _)| **held != owner);
            let mut games = others.filter_map(|(_, held)| game_of(&state.account, &held.target));
            let other = games.find(|other| game.is_some_and(|game| game != *other));
            let other = other.and_then(|other| state.account.workspaces.iter().find(|w| w.id == other));
            if let Some(other) = other.map(|w| w.name.clone()) {
                drop(state);
                if lane.target.place.starts_with(STUDIO_KEY) {
                    self.close_lanes(vec![lane.target]);
                }
                return Err(ControlError::bad(format!(
                    "Another agent on this connection works in {other}'s Studio. Agents sharing one connection work \
                     in one game at a time, so its activity stays with that game: close that lane first, or work in \
                     this Studio from a connection of your own."
                )));
            }
            if let Some(bridge) = lane.bridge {
                state.reclaim(session, &owner, bridge);
            }
            let s = state.sessions.get_mut(&session).expect("checked above");
            // Its own lane on the same target is not shared, as when lane open runs again after the
            // session registered anew (see `told`).
            let held = s.lanes.iter().any(|(held, l)| *held != owner && l.target == lane.target);
            let preview = s.preview_bridge(&owner, &lane);
            let before = s.set_lane(&owner, Some(lane.clone()));
            if let Some((workspace, agent)) = s.game().zip(s.agent())
                && let Some((w, a)) = find(&state.account, workspace, agent)
            {
                let entry = &mut state.account.workspaces[w].agents[a];
                (entry.place, entry.lane) = (lane.place.clone(), lane.number);
                self.save_agent(&state, workspace, agent);
            }
            (before, held, preview)
        };
        if let Some(before) = before.filter(|old| old.target != lane.target) {
            self.close_lanes(vec![before.target]);
        }
        // A Studio new to its target reaches it with its next poll, within a few seconds. The wait
        // is for the picked Studio itself, not any on its place, so a number gone stale (its plugin
        // reloaded under a new one) fails here instead of at the next call.
        let entered = lane.run(|target| self.engine.wait_studio(target));
        let entered = entered.map_err(|error| lane.bridge.map_or(error, picked_gone));
        let entered = entered.and_then(|()| self.engine.set_agent_keep_cursor(&lane.target, keep_cursor));
        if let Err(error) = entered {
            if let Some(s) = self.lock().sessions.get_mut(&session).filter(|s| s.has_lane(&owner, &lane)) {
                s.set_lane(&owner, None);
            }
            self.close_lanes(vec![lane.target]);
            self.settle_game(session);
            (self.changed)();
            return Err(ControlError::bad(error));
        }
        self.settle_game(session);
        (self.changed)();
        self.told(session)?;
        self.record(session, EventKind::Lane { place: lane.place.clone(), lane: lane.number, open: true, saved: None });
        let status = self.engine.status(&lane.target);
        let syncs = status.as_ref().is_some_and(|s| s.sync.state != SyncState::Off);
        let studio = studio(status.map_or(StudioState::Closed, |s| s.studio));
        let shared = self.sharing(session, &lane.target);
        let (place, number, folder, errors) = (lane.place, lane.number, lane.folder, Vec::new());
        let (instead, picked, saved) = (None, true, None);
        Ok(Some(Lane {
            place,
            lane: number,
            folder,
            studio,
            syncs,
            instead,
            built: None,
            picked,
            preview,
            shared,
            held,
            saved,
            errors,
        }))
    }

    /// Why an Edit-mode call, which waits on the sync barrier, cannot tell whether Studio had the
    /// latest file edits (see `Engine::unverified`). None in a playtest, which does not wait.
    fn unverified(&self, target: &TargetId, context: LuauContext) -> Option<String> {
        if context != LuauContext::Edit {
            return None;
        }
        self.engine.unverified(target).ok().flatten()
    }

    /// Opens a place file in a shown Studio, synced by nothing (`places open`): `file`, inside the
    /// session's working directory, or else a new baseplate in a folder of its own in the temp folder.
    fn open_file(&self, session: SessionId, file: Option<&Path>) -> Result<String, ControlError> {
        let cwd = Self::session(&self.lock(), session)?.folder().to_path_buf();
        let path = match file {
            Some(file) => {
                let place = |path: &PathBuf| {
                    let ext = path.extension().unwrap_or_default();
                    (ext.eq_ignore_ascii_case("rbxl") || ext.eq_ignore_ascii_case("rbxlx")) && path.is_file()
                };
                inside(&cwd, file).filter(place).ok_or_else(|| {
                    ControlError::bad("file must be an .rbxl or .rbxlx file inside your working directory.")
                })?
            }
            None => {
                // Studio reports only the file name. Give each baseplate a distinct one so two
                // agents working in different folders can still identify their own windows.
                let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
                std::env::temp_dir()
                    .join("Hangar")
                    .join(format!("baseplate-{stamp}"))
                    .join(format!("Baseplate-{stamp}.rbxl"))
            }
        };
        let owner = caller();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        {
            let mut state = self.lock();
            let s = Self::session(&state, session)?;
            if let Some(message) = s.previews.get(&owner).and_then(Preview::pending) {
                return Err(ControlError::bad(message));
            }
            if state
                .sessions
                .values()
                .flat_map(|s| s.previews.values())
                .any(|p| matches!(p, Preview::Opening(other) if other.eq_ignore_ascii_case(&name)))
            {
                return Err(ControlError::bad("A preview with that file name is already opening."));
            }
            let s = state.sessions.get_mut(&session).expect("checked above");
            s.previews.insert(owner.clone(), Preview::Opening(name.into_owned()));
        }
        let opened = (|| {
            if file.is_none() {
                let folder = path.parent().expect("temporary baseplate folder");
                std::fs::create_dir_all(folder.parent().expect("Hangar temp folder"))
                    .and_then(|()| std::fs::create_dir(folder))
                    .and_then(|()| std::fs::write(&path, BASEPLATE))
                    .map_err(|error| format!("Could not write the baseplate: {error}"))?;
            }
            self.engine.open_preview(&path)
        })();
        let mut state = self.lock();
        let s = state.sessions.get_mut(&session).ok_or_else(|| ControlError::bad("The session ended."))?;
        s.previews.remove(&owner);
        let preview = opened.map_err(ControlError::bad)?;
        let bridge = preview.bridge();
        s.previews.insert(owner, Preview::Open(preview));
        Ok(format!(
            "Opened {} in Studio {bridge}. File edits do not sync there. Pick it with lane open studio={bridge} to \
             work in it, and lane close it when done.",
            path.display()
        ))
    }

    /// Adds `kind` to the session's current entry's activity, and tells the window.
    /// Outside every game it goes to the game of the lane the call used, which is the game the
    /// session joined (see `settle_game`), and nowhere for a Studio of no game; a call with no lane
    /// left (one that closed it) goes to the joined game.
    fn record(&self, session: SessionId, kind: EventKind) {
        let mut state = self.lock();
        let Some(s) = state.sessions.get(&session) else { return };
        let used = s.lane(&caller()).map(|lane| game_of(&state.account, &lane.target));
        let game = match s.workspace {
            Some(game) => Some(game),
            None => used.map_or(s.joined, |used| used.filter(|game| s.joined == Some(*game))),
        };
        let Some(game) = game else { return };
        if let Ok((workspace, agent)) = self.entry(&mut state, session, game) {
            self.push_event(&mut state, workspace, agent, kind);
        }
        drop(state);
        (self.changed)();
    }

    /// Notes in the activity of the agents in lane `target` what closing its Studio, which none of
    /// them asked for, did with what lived only there (see `Engine::close_studio`).
    fn lane_saved(&self, target: &TargetId, said: &str) {
        let mut state = self.lock();
        let lane = state.sessions.values().flat_map(|s| s.lanes.values()).find(|l| l.target == *target);
        let Some((place, number)) = lane.map(|l| (l.place.clone(), l.number)) else { return };
        for (workspace, agent) in lane_agents(&state, target) {
            let (place, saved) = (place.clone(), Some(said.to_string()));
            self.push_event(&mut state, workspace, agent, EventKind::Lane { place, lane: number, open: false, saved });
        }
        drop(state);
        (self.changed)();
    }

    /// What a session outside every game folder hears when it registers: no game, or the game whose
    /// Studio it joined (see `settle_game`) with that game's skills. HangarMCP knows that game from
    /// then on (see `told`).
    fn outside_registered(state: &mut State, session: SessionId) -> Option<Registered> {
        let s = state.sessions.get_mut(&session)?;
        s.told = s.joined;
        let joined = s.joined;
        let game = state.account.workspaces.iter().find(|w| Some(w.id) == joined);
        let skills: Vec<SkillSummary> = game
            .map(|w| w.skills.iter().filter(|s| s.scope == SkillScope::Game).map(summary).collect())
            .unwrap_or_default();
        Some(Registered {
            session,
            workspace: game.map(|w| w.name.clone()).unwrap_or_default(),
            skills,
            host: HostKind::App,
            sides: Vec::new(),
            places: Vec::new(),
            guidance: state.settings.guidance.iter().map(|(block, custom)| (*block, custom.text.clone())).collect(),
            no_game: true,
            folder: None,
            studio_tools: studio_server(&state.settings),
            fullscreen_recordings: state.settings.fullscreen_recordings,
        })
    }

    /// The lanes session `session`, which resumed in game `index` after Hangar restarted, had in
    /// working copy `copy`, for `resume_lane` to give back: the Studios of its own still open from
    /// before (see `separate_name`), the session's and each owner's, and the working copy's shared
    /// lane its current entry last worked in (`entry`, as place and lane number). Each keeps a
    /// number another session gave its Studio, else the entry's, else the first free one.
    fn relanes(
        &self,
        state: &State,
        index: usize,
        session: SessionId,
        copy: &Path,
        (last_place, last_lane): (&str, u8),
    ) -> Vec<Relane> {
        let w = &state.account.workspaces[index];
        let Some(game) = w.folder.as_deref() else { return Vec::new() };
        let place_of = |key: &str| w.places.iter().find(|p| place_key(w.id, &p.name) == key);
        let own = separate_name(copy, session, &None);
        let mut found: Vec<(Caller, &hangar_core::Place, TargetId)> = Vec::new();
        for target in self.engine.restored_lanes() {
            let Some(place) = place_of(&target.place) else { continue };
            let owner = match target.lane.as_deref().and_then(|name| name.strip_prefix(own.as_str())) {
                Some("") => None,
                Some(rest) => match rest.strip_prefix('-') {
                    Some(owner) if hangar_control::valid_owner(owner) => Some(owner.to_string()),
                    _ => continue,
                },
                None => continue,
            };
            found.push((owner, place, target));
        }
        if last_lane > 0
            && !found.iter().any(|(owner, ..)| owner.is_none())
            && let Some(place) = w.places.iter().find(|p| p.name == last_place)
        {
            found.push((None, place, TargetId::lane(&place_key(w.id, &place.name), &lane_key(copy))));
        }
        let mut taken: Vec<(String, u8)> = state.game_lanes(w.id).map(|l| (l.place.clone(), l.number)).collect();
        let (playtest_sync, minutes) = (state.settings.playtest_sync, idle_minutes(state.settings.idle_close));
        let mut relanes = Vec::new();
        for (owner, place, target) in found {
            let Some(folder) = lane_folder(game, &place.folder, copy) else { continue };
            let free = |n: &u8| !taken.contains(&(place.name.clone(), *n));
            let shared = state.game_lanes(w.id).find(|l| l.target == target).map(|l| l.number);
            let last = Some(last_lane).filter(|n| owner.is_none() && place.name == last_place && *n > 0 && free(n));
            let first = || (1..=u8::MAX).find(free).unwrap_or(u8::MAX);
            let number = shared.or(last).unwrap_or_else(first);
            taken.push((place.name.clone(), number));
            let lane = SessionLane { place: place.name.clone(), number, folder, target, bridge: None };
            let flags = (place.two_way, place.playtest_sync && playtest_sync);
            let (mode, project) = (place.mode.clone(), place.project.clone());
            relanes.push(Relane { owner, lane, mode, project, flags, minutes });
        }
        relanes
    }
}

/// "Lobby lane", for a notice about a lane no session holds any more: its place without the
/// game's key.
fn lane_label(target: &TargetId) -> String {
    let place = target.place.split_once(':').map_or(target.place.as_str(), |(_, name)| name);
    format!("{place} lane")
}

/// Where an agent is in the account: (workspace index, agent index).
fn find(account: &Account, workspace: WorkspaceId, agent: AgentId) -> Option<(usize, usize)> {
    let w = account.workspaces.iter().position(|w| w.id == workspace)?;
    let a = account.workspaces[w].agents.iter().position(|a| a.id == agent)?;
    Some((w, a))
}

/// The bridge plugin in Studio's Plugins folder, as Settings shows it. A few file checks.
fn bridge_status(data: &Path) -> BridgeStatus {
    let plugins = install::plugins_dir().unwrap_or_default();
    let built = install::installed_bridge(&plugins, data);
    BridgeStatus {
        installed: plugins.join(install::BRIDGE_PLUGIN).is_file(),
        version: built.as_ref().map(|b| b.version()),
        older_build: built.is_some_and(|b| b.version() != b.bridge),
        bundled: install::BRIDGE_VERSION,
        installing: false,
        last: None,
        rojo: RojoPlugin { state: rojo_plugin(&plugins, data), ..RojoPlugin::default() },
        update_waits: false,
    }
}

/// Whether Roblox Studio is installed where its installer puts it. A few folder reads.
fn studio_installed() -> bool {
    if cfg!(target_os = "macos") {
        return Path::new("/Applications/RobloxStudio.app").is_dir();
    }
    let roots = ["LOCALAPPDATA", "ProgramFiles(x86)"].into_iter().filter_map(std::env::var_os);
    let versions = roots.filter_map(|root| std::fs::read_dir(Path::new(&root).join("Roblox").join("Versions")).ok());
    versions.flatten().flatten().any(|version| version.path().join("RobloxStudioBeta.exe").is_file())
}

/// Which Rojo plugin is in Studio's Plugins folder: Hangar's, Rojo Manager's, or neither.
fn rojo_plugin(plugins: &Path, data: &Path) -> RojoPluginState {
    match install::installed_rojo(plugins, data) {
        _ if install::has_rojo_manager(plugins) => RojoPluginState::RojoManager,
        Some(built) => {
            RojoPluginState::Installed { rojo: built.rojo, current: built.module == install::ROJO_MODULE_VERSION }
        }
        None => RojoPluginState::Missing,
    }
}

/// What the window shows of a target's sync; off for a target the engine does not have.
fn sync_status(status: Option<hangar_places::Status>) -> SyncStatus {
    status.map(|s| s.sync).unwrap_or_default()
}

/// The app also serves external sync tools. Report their errors as warnings here, while
/// Hangar sync reports its problems on the individual Studios.
fn target_sync(target: String, status: hangar_places::Status) -> TargetSync {
    let mut sync = status.sync;
    if status.mode != SyncMode::Hangar {
        sync.warning = sync.problem.take().or(sync.warning);
    }
    TargetSync::from_status(
        target,
        status.folder,
        status.mode,
        sync,
        status.writeback,
        status.protected,
        status.playtest_sync,
    )
}

/// How the window and agents name an engine target ("1:Lobby", "1:Lobby/a1b2c3d4"): the place's
/// name, or "Lobby lane 2" for a session's lane. None for one the hub does not know, and for an
/// open Studio a session picked, which syncs nothing.
fn target_label(state: &State, target: &str) -> Option<String> {
    if target.starts_with(STUDIO_KEY) {
        return None;
    }
    let (key, lane) = match target.split_once('/') {
        Some((key, lane)) => (key, Some(lane)),
        None => (target, None),
    };
    let (_, place) = key.split_once(':')?;
    match lane {
        None => Some(place.to_string()),
        Some(_) => {
            let id = TargetId { place: key.into(), lane: lane.map(str::to_string) };
            let found = state.lanes().find(|(_, l)| l.target == id);
            found.map(|(_, l)| format!("{} lane {}", l.place, l.number))
        }
    }
}

/// `path`, relative to `cwd` or absolute, when it stays inside `cwd` (`..` resolved).
fn inside(cwd: &Path, path: &Path) -> Option<PathBuf> {
    let out = normalize(&normalize(cwd).join(path));
    let rest = relative(cwd, &out)?;
    let plain = rest.components().all(|c| matches!(c, Component::Normal(_)));
    (plain && !rest.as_os_str().is_empty()).then_some(out)
}

/// Why a session ended, which a later call from it is told.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ended {
    /// Its HangarMCP went away or ended it.
    Left,
    /// End session in the window.
    ByUser,
    /// Its game was removed in the window.
    GameRemoved,
}

impl Ended {
    fn message(self) -> &'static str {
        match self {
            Ended::Left => "This session has ended.",
            Ended::ByUser => "The user ended this session in Hangar.",
            Ended::GameRemoved => "The user removed this game from Hangar, which ended this session.",
        }
    }
}

/// Ends the sessions `which` picks, for `why`: they leave for `State::ended` and their approvals
/// go. Answers their lanes, whose Studios may close.
fn end_sessions(state: &mut State, why: Ended, which: impl Fn(&Session) -> bool) -> Vec<TargetId> {
    let ending: Vec<SessionId> = state.sessions.values().filter(|s| which(s)).map(|s| s.id).collect();
    let mut lanes = Vec::new();
    for id in ending {
        if let Some(session) = state.sessions.remove(&id) {
            state.leave(&session.cwd, &session.client, session.previews);
            lanes.extend(session.lanes.into_values().map(|l| l.target));
        }
        state.ended.insert(id, why);
        state.approvals.retain(|_, asked| asked.session != id);
    }
    lanes
}

/// Whether the user ended the session `entry` records into (End session), which a restart of
/// Hangar must not undo: its last start, return or end of work is an Ended event.
fn ended_by_user(entry: &Agent) -> bool {
    let last = entry.events.iter().rev().find_map(|e| match e.kind {
        EventKind::Ended => Some(true),
        EventKind::Started | EventKind::Reconnected => Some(false),
        _ => None,
    });
    last == Some(true)
}

/// The current entries of the sessions working in a lane.
fn lane_agents(state: &State, target: &TargetId) -> Vec<(WorkspaceId, AgentId)> {
    let sessions = state.sessions.values().filter(|s| s.works_in(target));
    sessions.filter_map(|s| s.game().zip(s.agent())).collect()
}

fn summary(skill: &hangar_core::Skill) -> SkillSummary {
    SkillSummary { name: skill.name.clone(), summary: skill.summary.clone() }
}

/// "Codex 0.40", as the agent page names the client.
fn client_label(client: &ClientInfo) -> String {
    match client.version.trim() {
        "" => client_name(client).into(),
        version => format!("{} {version}", client_name(client)),
    }
}

/// The client as people call it: MCP clients send "claude-code" or "codex-mcp-client".
fn client_name(client: &ClientInfo) -> &str {
    let name = client.name.trim();
    let lower = name.to_lowercase();
    match () {
        _ if lower.contains("claude") => "Claude Code",
        _ if lower.contains("codex") => "Codex",
        _ if lower.contains("cursor") => "Cursor",
        _ if name.is_empty() => "Agent",
        _ => name,
    }
}

/// A session's entry before it names a task: "Claude Code in MyGame", after its client and the
/// folder it works in.
fn untitled(client: &ClientInfo, cwd: &Path) -> String {
    match cwd.file_name() {
        Some(folder) => format!("{} in {}", client_name(client), folder.to_string_lossy()),
        None => client_name(client).into(),
    }
}

/// The Studio MCP server the settings give agents in place of Hangar's own Studio tools, if any
/// (see `StudioTools::server`).
fn studio_server(settings: &Settings) -> Option<hangar_control::StudioServer> {
    let tools = settings.studio_tools;
    let argv = tools.server(hangar_places::studio_mcp_exe().as_deref())?;
    Some(hangar_control::StudioServer { name: hangar_core::Choice::label(tools).into(), argv })
}

/// How an agent's Studio looks when it asked for `hidden`: the user's setting decides for a new one.
/// One already open goes by what the agent asks, such as to show the user a sign-in, but never hides
/// where new ones always show.
fn look(setting: NewStudios, hidden: Option<bool>) -> Look {
    let asked = hidden.filter(|hidden| !(*hidden && setting == NewStudios::Shown));
    Look::Agent { hidden: setting.hidden(hidden), asked }
}

fn idle_minutes(idle: IdleClose) -> Option<u32> {
    match idle {
        IdleClose::Minutes10 => Some(10),
        IdleClose::Minutes30 => Some(30),
        IdleClose::Hour => Some(60),
        IdleClose::Never => None,
    }
}

fn studio(state: StudioState) -> Studio {
    match state {
        StudioState::Closed => Studio::Closed,
        StudioState::Shown => Studio::Shown,
        StudioState::Starting | StudioState::Hidden => Studio::Hidden,
    }
}

/// What a place's engine target is made from: its folder, its project file, and the place its
/// Studio opens (`Workspace::published`). A change to any of them makes the target again.
type PlaceTarget = (PathBuf, Option<String>, Option<(u64, u64)>);

fn target_of(game: &Workspace, place: &hangar_core::Place) -> PlaceTarget {
    (place.folder.clone(), place.project.clone(), game.published(place))
}

/// Every place of `game` as `place_edited` takes it: (game, place name, what its target is made from).
fn place_targets(game: &Workspace) -> Vec<(WorkspaceId, String, PlaceTarget)> {
    game.places.iter().map(|p| (game.id, p.name.clone(), target_of(game, p))).collect()
}

/// The engine's name for a place: workspaces may share place names.
fn place_key(workspace: WorkspaceId, place: &str) -> String {
    format!("{}:{place}", workspace.0)
}

/// The Open Cloud scope a place download takes (asset-delivery-api); it reaches no experience.
const LANE_BASE_SCOPE: &[(&str, &str)] = &[("legacy-asset", "manage")];

/// A lane's name: the same for the same working copy every time.
fn lane_key(cwd: &Path) -> String {
    let text = normalize(cwd).to_string_lossy().to_lowercase();
    let hash = text.bytes().fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    format!("{hash:08x}")
}

/// `path` made absolute and resolved when it exists, without Windows' `\\?\` prefix.
fn normalize(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.into());
    match resolved.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => resolved,
    }
}

/// `path` relative to `base` when it is inside it, comparing names as Windows does (any case).
fn relative(base: &Path, path: &Path) -> Option<PathBuf> {
    let (base, path) = (normalize(base), normalize(path));
    let mut rest = path.components();
    for part in base.components() {
        let next = rest.next()?;
        let same = |a: Component, b: Component| {
            a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
        };
        if !same(part, next) {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

/// The workspace whose game folder holds `cwd`: the deepest one when folders nest, and the oldest
/// of games that share a folder.
pub fn workspace_for(account: &Account, cwd: &Path) -> Option<usize> {
    let matching = account.workspaces.iter().enumerate().filter_map(|(index, w)| {
        let folder = w.folder.as_deref()?;
        relative(folder, cwd).map(|_| (index, normalize(folder).components().count()))
    });
    matching.max_by_key(|(index, depth)| (*depth, Reverse(*index))).map(|(index, _)| index)
}

/// The game with a place whose folder holds `cwd`, for a game whose folder does not (it has none,
/// as after an import from Rojo Manager, or the place lies outside it): the deepest such place,
/// the oldest game on a tie. With the folder the session works from: the game folder, or that
/// place's folder when the game has none.
fn place_for(account: &Account, cwd: &Path) -> Option<(usize, PathBuf)> {
    let places = account.workspaces.iter().enumerate().flat_map(|(i, w)| w.places.iter().map(move |p| (i, p)));
    let matching = places.filter(|(_, p)| relative(&p.folder, cwd).is_some());
    let deepest = matching.max_by_key(|(index, p)| (normalize(&p.folder).components().count(), Reverse(*index)));
    let (index, place) = deepest?;
    Some((index, normalize(account.workspaces[index].folder.as_deref().unwrap_or(&place.folder))))
}

impl Hub {
    /// The places of `s`'s game, each with its folder in `s`'s working copy.
    fn place_infos(&self, state: &State, s: &Session) -> Vec<PlaceInfo> {
        let Some(w) = state.account.workspaces.iter().find(|w| Some(w.id) == s.workspace) else { return Vec::new() };
        w.places
            .iter()
            .map(|place| {
                let lanes = state.game_lanes(w.id).filter(|l| l.place == place.name && l.number > 0);
                let mut lanes: Vec<u8> = lanes.map(|l| l.number).collect();
                // Sessions sharing a working copy share its lane.
                lanes.sort_unstable();
                lanes.dedup();
                PlaceInfo {
                    name: place.name.clone(),
                    ids: place.ids,
                    folder: source(w, place, &s.copy),
                    mode: place.mode.clone(),
                    sync: sync_status(self.engine.status(&TargetId::place(&place_key(w.id, &place.name)))).state,
                    lanes: lanes.len() as u8,
                    published_lanes: place.published_lanes,
                }
            })
            .collect()
    }
}

/// The only game in Hangar, when it has a folder: a session outside every game folder gets it
/// without naming it (see `Hub::in_game`).
fn only_game(account: &Account) -> Option<&Workspace> {
    match &account.workspaces[..] {
        [only] if only.folder.is_some() => Some(only),
        _ => None,
    }
}

/// Game `game`, which a session outside every game folder named (see `Session::named`), and its
/// folder, which the session works in as if it ran there.
fn named_folder(account: &Account, game: WorkspaceId) -> Option<(usize, PathBuf)> {
    let index = account.workspaces.iter().position(|w| w.id == game)?;
    Some((index, normalize(account.workspaces[index].folder.as_deref()?)))
}

/// The game an agent working in `cwd` belongs to, and the game folder in its working copy: the game
/// folder itself; its copy in a linked git worktree (`git worktree add`, wherever that lies) of
/// the repo holding the game folder; or a game folder that itself lies in a linked worktree. Else
/// the game with a place whose folder holds `cwd` (see `place_for`).
pub fn game_for(account: &Account, cwd: &Path) -> Option<(usize, PathBuf)> {
    let direct = workspace_for(account, cwd);
    let folder = |index: usize| account.workspaces[index].folder.as_deref();
    if let Some((tree, main)) = worktree(cwd) {
        // A game folder inside this very worktree is the game folder itself.
        let inside = direct.filter(|index| folder(*index).is_some_and(|f| relative(&tree, f).is_some()));
        if let Some(index) = inside {
            return Some((index, normalize(folder(index)?)));
        }
        // The same spot in the main tree may not exist, so its root is resolved (8.3 names and all) first.
        let copy = (|| {
            let index = workspace_for(account, &normalize(&main).join(relative(&tree, cwd)?))?;
            Some((index, normalize(&tree).join(relative(&main, folder(index)?)?)))
        })();
        if copy.is_some() {
            return copy;
        }
    }
    match direct {
        Some(index) => Some((index, normalize(folder(index)?))),
        None => place_for(account, cwd),
    }
}

/// The linked git worktree holding `dir`, as (its root, the root of the repo's main working tree).
/// Its `.git` is a file naming `<main>/.git/worktrees/<name>`; a main working tree has a `.git`
/// folder, and a submodule's file names `.git/modules`, so both give None.
fn worktree(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let tree = dir.ancestors().find(|d| d.join(".git").exists())?;
    let text = std::fs::read_to_string(tree.join(".git")).ok()?;
    let gitdir = tree.join(text.trim().strip_prefix("gitdir:")?.trim());
    let worktrees = gitdir.parent()?;
    (worktrees.file_name()? == "worktrees").then_some(())?;
    Some((tree.to_path_buf(), worktrees.parent()?.parent()?.to_path_buf()))
}

/// How an agent outside every game folder gets a game: by naming one with a folder (see
/// `Session::named`), or, while none has one, how a game comes to be.
fn unlinked(account: &Account) -> String {
    let named = account.workspaces.iter().filter(|w| w.folder.is_some()).map(|w| w.name.as_str());
    let games: Vec<&str> = named.collect();
    const NO_GAMES: &str = "No game in Hangar has a folder yet. places add_game adds one, by the folder with its Rojo \
                            project file; or the user sets a game's folder on its Game page in Hangar.";
    match games.is_empty() {
        true => NO_GAMES.into(),
        false => format!(
            "Your folder is in no game: pass game on lane open, task or places open with one of {}. places lists \
             their places.",
            games.join(", ")
        ),
    }
}

/// What `places open` opens.
#[derive(Debug, PartialEq)]
enum ToOpen {
    /// One of the game's places, as the window's Open in Studio does.
    Own { name: String },
    /// A published place of a known experience, or a saved version of it.
    Published { place_id: u64, universe: u64, version: Option<u64> },
    /// A place of an experience the game does not have, so Roblox must name it.
    Elsewhere { place_id: u64, version: Option<u64> },
}

/// Resolves `places open` in `game`: a place by name, or any place by ID, with or without a version.
/// A game's own place by ID opens as by name, unless a version is asked for.
fn to_open(game: &Workspace, call: &OpenPlace) -> Result<ToOpen, String> {
    match (&call.place, call.place_id) {
        (Some(name), _) => {
            let place = game.places.iter().find(|p| &p.name == name);
            let place = place.ok_or_else(|| format!("No place named {name}. See places."))?;
            match (call.version, game.published(place)) {
                (None, _) => Ok(ToOpen::Own { name: name.clone() }),
                (Some(version), Some((place_id, universe))) => {
                    Ok(ToOpen::Published { place_id, universe, version: Some(version) })
                }
                (Some(_), None) => Err(format!("{name} has no published place, so it has no versions.")),
            }
        }
        (None, Some(place_id)) => {
            let own = game.places.iter().find(|p| game.published(p).is_some_and(|(id, _)| id == place_id));
            if let (Some(own), None) = (own, call.version) {
                return Ok(ToOpen::Own { name: own.name.clone() });
            }
            // The game's experiences know their places' universes.
            let universe = Env::ALL.into_iter().find_map(|env| {
                let holds = game.places.iter().any(|p| p.ids.get(env) == Some(place_id));
                holds.then(|| game.experience(env).map(|e| e.universe_id)).flatten()
            });
            Ok(match universe {
                Some(universe) => ToOpen::Published { place_id, universe, version: call.version },
                None => ToOpen::Elsewhere { place_id, version: call.version },
            })
        }
        (None, None) => Err("Pass place or place_id.".into()),
    }
}

/// The link that opens a published place, or a saved version of it, in Studio, as the Creator Hub's
/// Edit in Studio does.
fn studio_link(place_id: u64, universe: u64, version: Option<u64>) -> String {
    match version {
        None => format!("roblox-studio:1+launchmode:edit+task:EditPlace+placeId:{place_id}+universeId:{universe}"),
        Some(version) => format!(
            "roblox-studio:1+launchmode:edit+task:EditPlaceRevision+placeId:{place_id}+universeId:{universe}+placeVersion:{version}"
        ),
    }
}

/// A lane's project folder: the place's folder at the same spot in the session's working copy
/// `cwd` as it has in the game folder. None for a place outside the game folder.
pub fn lane_folder(game: &Path, place: &Path, cwd: &Path) -> Option<PathBuf> {
    relative(game, place).map(|inside| normalize(cwd).join(inside))
}

/// The folder a publish of `place` builds: the place's folder in the agent's working copy `cwd`,
/// as its lane and `sync build` use; the place's own folder when it lies outside the game folder.
fn source(game: &Workspace, place: &hangar_core::Place, cwd: &Path) -> PathBuf {
    let inside = game.folder.as_deref().and_then(|folder| lane_folder(folder, &place.folder, cwd));
    inside.unwrap_or_else(|| place.folder.clone())
}

/// The game's place a call names: the one it publishes, runs Luau in, or reads or changes the
/// settings of.
fn named_place(call: &CloudCall) -> Option<&str> {
    match call {
        CloudCall::Publish { place, .. } | CloudCall::ExecuteLuau { place, .. } => Some(place),
        CloudCall::ReadSettings { place }
        | CloudCall::EditSettings { place, .. }
        | CloudCall::RestartServers { place, .. }
        | CloudCall::PlaceVersions { place, .. } => place.as_deref(),
        _ => None,
    }
}

/// Why a call cannot work as it is, before anyone is asked about it.
fn unfit(call: &CloudCall) -> Option<String> {
    let empty = |fields: &ItemFields| *fields == ItemFields::default();
    match call {
        CloudCall::ReadDatastore { entry: None, revision, revisions, .. } if revision.is_some() || *revisions => {
            Some("revision and revisions need datastore and entry.".into())
        }
        CloudCall::ReadDatastore { datastore: None, entry: Some(_), .. } => Some("entry needs datastore.".into()),
        CloudCall::UploadAsset { file, asset_type, .. }
            if !asset_type.extensions().contains(&extension(file).as_str()) =>
        {
            let kind = format!("{asset_type:?}").to_lowercase();
            Some(format!("A {kind} upload takes a .{} file.", asset_type.extensions().join(", .")))
        }
        CloudCall::RestartServers { bleed_off_minutes: Some(minutes), .. } if !(1..=60).contains(minutes) => {
            Some("bleed_off_minutes takes 1 to 60.".into())
        }
        CloudCall::CreateProduct { fields } | CloudCall::CreatePass { fields } if fields.name.is_none() => {
            Some("Creating one needs name.".into())
        }
        CloudCall::EditProduct { fields, .. } | CloudCall::EditPass { fields, .. } if empty(fields) => {
            Some("Pass a field to change: name, description, price, for_sale, managed_pricing or icon.".into())
        }
        CloudCall::EditSettings { settings, .. } if *settings == SettingsChange::default() => {
            Some("Pass a setting to change.".into())
        }
        CloudCall::EditSettings { settings, .. }
            if settings.private_servers == Some(false) && settings.private_server_price.is_some() =>
        {
            Some("private_servers false turns them off; leave out private_server_price.".into())
        }
        CloudCall::EditSettings { settings, .. }
            if settings.private_servers == Some(true) && settings.private_server_price.is_none() =>
        {
            Some("private_servers true needs private_server_price.".into())
        }
        CloudCall::PublishMessage { topic, message } if topic.len() > 80 || message.len() > 1024 => {
            Some("A topic takes at most 80 characters and a message 1 kB.".into())
        }
        CloudCall::ReadDatastore { ordered: true, datastore: None, .. } => Some("ordered needs datastore.".into()),
        CloudCall::ReadDatastore { ordered: true, revision, revisions, prefix, .. }
            if revision.is_some() || *revisions || prefix.is_some() =>
        {
            Some("An ordered data store has no revisions or prefix: list it, or read one entry.".into())
        }
        CloudCall::WriteDatastore { ordered: true, value, users, attributes, etag, .. } => {
            if users.is_some() || attributes.is_some() || etag.is_some() {
                Some("An ordered data store's entries have no users, attributes or etag.".into())
            } else {
                (value.as_i64().is_none()).then(|| "An ordered data store's value is a whole number.".into())
            }
        }
        CloudCall::WriteMemory { ttl_secs, .. } | CloudCall::QueueAdd { ttl_secs: Some(ttl_secs), .. }
            if !(1..=hangar_cloud::MAX_TTL_SECS).contains(ttl_secs) =>
        {
            Some(format!("ttl_secs takes 1 to {} (45 days).", hangar_cloud::MAX_TTL_SECS))
        }
        CloudCall::WriteMemory { sort_key: Some(key), .. } if !(key.is_string() || key.is_number()) => {
            Some("sort_key is a string or a number.".into())
        }
        CloudCall::QueueRead { count: Some(count), .. } if !(1..=100).contains(count) => {
            Some("count takes 1 to 100.".into())
        }
        CloudCall::UpdateAsset { file: None, name: None, description: None, .. } => {
            Some("Pass what to change: file (a model's new version), name or description.".into())
        }
        CloudCall::UpdateAsset { file: Some(file), .. }
            if !AssetType::Model.extensions().contains(&extension(file).as_str()) =>
        {
            Some(format!(
                "Roblox takes new versions of models only, as a .{} file.",
                AssetType::Model.extensions().join(", .")
            ))
        }
        CloudCall::GrantAsset { assets } if assets.is_empty() => Some("Pass the assets to grant.".into()),
        CloudCall::EditBadge { name: None, description: None, enabled: None, .. } => {
            Some("Pass a field to change: name, description or enabled.".into())
        }
        CloudCall::BanUser { display_reason, private_reason, .. }
            if display_reason.trim().is_empty()
                || display_reason.chars().count() > 400
                || private_reason.as_ref().is_some_and(|reason| reason.chars().count() > 1000) =>
        {
            Some("A ban needs display_reason, at most 400 characters; private_reason takes at most 1000.".into())
        }
        CloudCall::BanUser { duration_secs: Some(0), .. } => {
            Some("duration_secs takes at least 1; leave it out for a ban until lifted.".into())
        }
        CloudCall::SetSecret { secret, .. } | CloudCall::DeleteSecret { secret } if !secret_id(secret) => {
            Some("A secret's ID is 1 to 64 letters, digits or underscores, not starting with a digit.".into())
        }
        _ => None,
    }
}

/// Whether `id` is one the secrets store takes.
fn secret_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !id.starts_with(|c: char| c.is_ascii_digit())
}

/// The settings `settings` changes, as Open Cloud names them: the experience's, then the place's.
/// A null clears a field (a private server price, a social link).
fn settings_patch(settings: &SettingsChange) -> (Map<String, Value>, Map<String, Value>) {
    let mut experience = Map::new();
    if let Some(on) = settings.voice_chat {
        experience.insert("voiceChatEnabled".into(), json!(on));
    }
    match (settings.private_servers, settings.private_server_price) {
        (Some(false), _) => _ = experience.insert("privateServerPriceRobux".into(), Value::Null),
        (_, Some(price)) => _ = experience.insert("privateServerPriceRobux".into(), json!(price)),
        _ => {}
    }
    for (device, on) in &settings.devices {
        experience.insert(device.field().into(), json!(on));
    }
    for (link, value) in &settings.social_links {
        experience.insert(link.field().into(), json!(value));
    }
    let mut place = Map::new();
    let fields = [
        ("displayName", settings.name.as_ref().map(|name| json!(name))),
        ("description", settings.description.as_ref().map(|text| json!(text))),
        ("serverSize", settings.server_size.map(|size| json!(size))),
    ];
    place.extend(fields.into_iter().filter_map(|(field, value)| Some((field.to_string(), value?))));
    (experience, place)
}

/// A product's or pass's changes, as an approval lists them.
fn item_changes(fields: &ItemFields) -> String {
    let mut changes = Vec::new();
    changes.extend(fields.name.as_ref().map(|name| format!("name {name}")));
    changes.extend(fields.description.as_ref().map(|_| "description".to_string()));
    changes.extend(fields.price.map(|price| format!("price {price}")));
    changes.extend(fields.for_sale.map(|on| if on { "for sale" } else { "off sale" }.to_string()));
    changes.extend(fields.managed_pricing.map(|on| format!("managed pricing {}", if on { "on" } else { "off" })));
    changes.extend(fields.icon.as_ref().map(|_| "icon".to_string()));
    changes.join(", ")
}

/// What an approval shows, from the call's own parameters.
/// The file `call` uploads, and as what: an asset, or a product's or pass's icon.
fn upload_of(call: &CloudCall) -> Option<(&Path, UploadKind)> {
    match call {
        CloudCall::UploadAsset { file, asset_type, .. } => Some((
            file,
            match asset_type {
                AssetType::Image | AssetType::Decal => UploadKind::Image,
                AssetType::Audio => UploadKind::Audio,
                AssetType::Video => UploadKind::Video,
                AssetType::Model => UploadKind::Model,
                AssetType::Animation => UploadKind::Animation,
            },
        )),
        CloudCall::UpdateAsset { file, .. } => Some((file.as_deref()?, UploadKind::Model)),
        CloudCall::CreateProduct { fields }
        | CloudCall::EditProduct { fields, .. }
        | CloudCall::CreatePass { fields }
        | CloudCall::EditPass { fields, .. } => Some((fields.icon.as_deref()?, UploadKind::Image)),
        _ => None,
    }
}

fn describe(call: &CloudCall) -> String {
    let path = |store: &str, scope: &Option<String>, entry: &str| match scope.as_deref() {
        Some(scope) if scope != "global" => format!("{store}/{scope}/{entry}"),
        _ => format!("{store}/{entry}"),
    };
    let entry = |store: &str, scope: &Option<String>, key: &str| format!("DataStore {}", path(store, scope, key));
    let ordered =
        |store: &str, scope: &Option<String>, key: &str| format!("OrderedDataStore {}", path(store, scope, key));
    let assets = |ids: &[u64]| ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
    let on = |on: bool| if on { "on" } else { "off" };
    match call {
        CloudCall::ReadDatastore { ordered: true, datastore: Some(store), entry: None, scope, .. } => {
            format!("OrderedDataStore {} (list entries)", path(store, scope, "").trim_end_matches('/'))
        }
        CloudCall::ReadDatastore { ordered: true, datastore: Some(store), entry: Some(key), scope, .. } => {
            ordered(store, scope, key)
        }
        CloudCall::WriteDatastore { ordered: true, datastore, entry: key, scope, .. } => ordered(datastore, scope, key),
        CloudCall::DeleteEntry { ordered: true, datastore, entry: key, scope } => {
            format!("{} (delete)", ordered(datastore, scope, key))
        }
        CloudCall::IncrementEntry { ordered: true, datastore, entry: key, scope, amount } => {
            format!("{} (add {amount})", ordered(datastore, scope, key))
        }
        CloudCall::IncrementEntry { datastore, entry: key, scope, amount, .. } => {
            format!("{} (add {amount})", entry(datastore, scope, key))
        }
        CloudCall::DeleteDatastore { datastore } => format!("DataStore {datastore}, the whole store (delete)"),
        CloudCall::UndeleteDatastore { datastore } => format!("DataStore {datastore} back (undelete)"),
        CloudCall::SnapshotDatastores {} => "a snapshot of every DataStore".into(),
        CloudCall::ReadMemory { map, entry: None, .. } => format!("MemoryStore map {map} (list items)"),
        CloudCall::ReadMemory { map, entry: Some(key), .. } | CloudCall::WriteMemory { map, entry: key, .. } => {
            format!("MemoryStore map {map}/{key}")
        }
        CloudCall::DeleteMemory { map, entry: key } => format!("MemoryStore map {map}/{key} (delete)"),
        CloudCall::QueueAdd { queue, .. } => format!("MemoryStore queue {queue} (add an item)"),
        CloudCall::QueueRead { queue, count, .. } => {
            format!("MemoryStore queue {queue} (take {} from the front)", count.unwrap_or(1))
        }
        CloudCall::QueueDiscard { queue, .. } => format!("MemoryStore queue {queue} (remove read items)"),
        CloudCall::FlushMemory {} => "every MemoryStore map and queue (flush, deleting them all)".into(),
        CloudCall::UpdateAsset { asset, file: Some(file), .. } => {
            let name = file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            format!("asset {asset}: a new version from {name}")
        }
        CloudCall::UpdateAsset { asset, .. } => format!("asset {asset}: its name or description"),
        CloudCall::GrantAsset { assets: ids } if ids.len() == 1 => {
            format!("asset {}: let this experience use it, for good", ids[0])
        }
        CloudCall::GrantAsset { assets: ids } => {
            format!("assets {}: let this experience use them, for good", assets(ids))
        }
        CloudCall::GetAsset { asset } => format!("read asset {asset}"),
        CloudCall::AssetVersions { asset, .. } => format!("read asset {asset}'s versions"),
        CloudCall::RollbackAsset { asset, version } => format!("asset {asset}: back to version {version}"),
        CloudCall::ArchiveAsset { asset } => format!("asset {asset}: archive it, so it stops loading"),
        CloudCall::RestoreAsset { asset } => format!("asset {asset}: restore it from the archive"),
        CloudCall::ListBadges { .. } => "the list of badges".into(),
        CloudCall::EditBadge { badge, name, description, enabled } => {
            let mut changes = Vec::new();
            changes.extend(name.as_ref().map(|name| format!("name {name}")));
            changes.extend(description.as_ref().map(|_| "description".to_string()));
            changes.extend(enabled.map(|on| if on { "enabled" } else { "disabled" }.to_string()));
            format!("badge {badge}: {}", changes.join(", "))
        }
        CloudCall::PlaceVersions { place: Some(place), .. } => format!("the version history of {place}"),
        CloudCall::PlaceVersions { place: None, .. } => "the root place's version history".into(),
        CloudCall::ReadBans { user: None, logs: false, .. } => "the list of bans".into(),
        CloudCall::ReadBans { user: None, logs: true, .. } => "the ban log".into(),
        CloudCall::ReadBans { user: Some(user), logs: true, .. } => format!("the ban log of user {user}"),
        CloudCall::ReadBans { user: Some(user), .. } => format!("the ban of user {user}"),
        CloudCall::BanUser { user, duration_secs: None, .. } => format!("user {user}: ban until lifted"),
        CloudCall::BanUser { user, duration_secs: Some(secs), .. } => format!("user {user}: ban for {}", span(*secs)),
        CloudCall::UnbanUser { user } => format!("user {user}: lift the ban"),
        CloudCall::ListSecrets { .. } => "the list of secrets".into(),
        CloudCall::SetSecret { secret, .. } => format!("secret {secret}"),
        CloudCall::DeleteSecret { secret } => format!("secret {secret} (delete, for good)"),
        CloudCall::ReadDatastore { datastore: None, .. } => "the list of data stores".into(),
        CloudCall::ReadDatastore { datastore: Some(store), entry: None, .. } => {
            format!("DataStore {store} (list entries)")
        }
        CloudCall::ReadDatastore { datastore: Some(store), entry: Some(key), scope, revisions: true, .. } => {
            format!("{} (revisions)", entry(store, scope, key))
        }
        CloudCall::ReadDatastore {
            datastore: Some(store), entry: Some(key), scope, revision: Some(revision), ..
        } => {
            format!("{} at revision {revision}", entry(store, scope, key))
        }
        CloudCall::ReadDatastore { datastore: Some(store), entry: Some(key), scope, .. } => entry(store, scope, key),
        CloudCall::WriteDatastore { datastore, entry: key, scope, .. } => entry(datastore, scope, key),
        CloudCall::DeleteEntry { datastore, entry: key, scope, .. } => {
            format!("{} (delete)", entry(datastore, scope, key))
        }
        CloudCall::Publish { place, version_type: VersionType::Saved, .. } => {
            format!("{place} from its files alone (saved, not published)")
        }
        CloudCall::Publish { place, .. } => format!("{place} from its files alone, replacing the whole place"),
        CloudCall::RestartServers { place: Some(place), .. } => format!("a restart of {place}'s older servers"),
        CloudCall::RestartServers { place: None, .. } => "a restart of every place's older servers".into(),
        CloudCall::ExecuteLuau { place, code, .. } => {
            let first = code.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim();
            let short: String = first.chars().take(60).collect();
            let more = if short.len() < first.len() || code.trim().lines().count() > 1 { "..." } else { "" };
            format!("{place}: {short}{more}")
        }
        // The approval shows the file beside it (`Approval::upload`).
        CloudCall::UploadAsset { name, asset_type, .. } => {
            format!("upload {name} ({})", format!("{asset_type:?}").to_lowercase())
        }
        CloudCall::ListProducts { .. } => "the list of products".into(),
        CloudCall::GetProduct { product } => format!("product {product}"),
        CloudCall::CreateProduct { fields } => format!("new product: {}", item_changes(fields)),
        CloudCall::EditProduct { product, fields } => format!("product {product}: {}", item_changes(fields)),
        CloudCall::ListPasses { .. } => "the list of passes".into(),
        CloudCall::GetPass { pass } => format!("pass {pass}"),
        CloudCall::CreatePass { fields } => format!("new pass: {}", item_changes(fields)),
        CloudCall::EditPass { pass, fields } => format!("pass {pass}: {}", item_changes(fields)),
        CloudCall::ReadSettings { place: None } => "the experience's settings".into(),
        CloudCall::ReadSettings { place: Some(place) } => format!("the settings of {place}"),
        CloudCall::EditSettings { place, settings } => {
            let mut changes = Vec::new();
            changes.extend(settings.name.as_ref().map(|name| format!("name {name}")));
            changes.extend(settings.description.as_ref().map(|_| "description".to_string()));
            changes.extend(settings.server_size.map(|size| format!("server size {size}")));
            changes.extend(settings.voice_chat.map(|voice| format!("voice chat {}", on(voice))));
            match (settings.private_servers, settings.private_server_price) {
                (Some(false), _) => changes.push("private servers off (shuts down every active one)".into()),
                (_, Some(price)) => {
                    changes.push(format!("private servers at {price} Robux (changing it cancels every subscription)"))
                }
                _ => {}
            }
            changes.extend(
                settings
                    .devices
                    .iter()
                    .map(|(device, enabled)| format!("{} {}", format!("{device:?}").to_lowercase(), on(*enabled))),
            );
            changes.extend(settings.social_links.iter().map(|(link, value)| {
                let link = format!("{link:?}").to_lowercase();
                if value.is_some() { format!("{link} link") } else { format!("{link} link removed") }
            }));
            let whose = place.as_ref().map(|place| format!(" of {place}")).unwrap_or_default();
            format!("settings{whose}: {}", changes.join(", "))
        }
        CloudCall::PublishMessage { topic, .. } => format!("topic {topic}"),
    }
}

/// A ban's length in its largest whole unit: "3 days", "2 hours", "45 seconds".
fn span(secs: u64) -> String {
    let units = [(86_400, "day"), (3_600, "hour"), (60, "minute"), (1, "second")];
    let (size, unit) =
        units.into_iter().find(|(size, _)| secs >= *size && secs.is_multiple_of(*size)).unwrap_or((1, "second"));
    let n = secs / size;
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// A DataStore entry as it was when a write or delete of it was asked for, which its approval
/// shows beside the new value (see `Hub::show_current`).
enum Current {
    /// Not read: the call ran without asking, or the read is on its way.
    NotRead,
    Value(Value),
    /// There is no such entry yet.
    Missing,
    /// The key the call uses cannot read entries, or the read failed.
    Unavailable,
}

/// The whole call an approval can unfold, when `describe` leaves part of it out; a DataStore
/// write or delete with the entry's `current` value.
fn detail(call: &CloudCall, current: &Current) -> Option<String> {
    let pretty = |value: &Value| serde_json::to_string_pretty(value).unwrap_or_default();
    let current = match current {
        Current::NotRead => String::new(),
        Current::Value(value) => format!("\n\nCurrent value:\n{}", pretty(value)),
        Current::Missing => "\n\nCurrent value: none, no such entry yet".into(),
        Current::Unavailable => "\n\nCurrent value unavailable".into(),
    };
    match call {
        CloudCall::WriteDatastore { ordered: true, value, .. } => Some(format!("New value: {value}")),
        CloudCall::WriteDatastore { value, users, attributes, etag, .. } => {
            let mut text = format!("New value:\n{}{current}", pretty(value));
            match users {
                Some(users) => {
                    let users: Vec<String> = users.iter().map(u64::to_string).collect();
                    text.push_str(&format!("\n\nUsers: {}", users.join(", ")));
                }
                None => text.push_str("\n\nUsers: kept as they are"),
            }
            match attributes {
                Some(attributes) => text.push_str(&format!("\n\nAttributes: {}", pretty(attributes))),
                None => text.push_str("\n\nAttributes: kept as they are"),
            }
            match etag {
                Some(_) => text.push_str("\n\nOnly if the entry has not changed since the agent read it"),
                None => text.push_str("\n\nReplaces the entry even if it changed since the agent read it"),
            }
            Some(text)
        }
        CloudCall::ExecuteLuau { code, version, .. } => Some(match version {
            Some(version) => format!("-- On place version {version}\n{code}"),
            None => code.clone(),
        }),
        CloudCall::UploadAsset { file, description, group, .. } => {
            let mut text = file.display().to_string();
            if !description.is_empty() {
                text.push_str(&format!("\n\n{description}"));
            }
            if let Some(group) = group {
                text.push_str(&format!("\n\nOwned by group {group}"));
            }
            Some(text)
        }
        CloudCall::CreateProduct { fields }
        | CloudCall::EditProduct { fields, .. }
        | CloudCall::CreatePass { fields }
        | CloudCall::EditPass { fields, .. } => {
            let parts =
                [fields.description.clone(), fields.icon.as_ref().map(|icon| format!("Icon: {}", icon.display()))];
            let text: Vec<String> = parts.into_iter().flatten().collect();
            (!text.is_empty()).then(|| text.join("\n\n"))
        }
        CloudCall::EditSettings { settings, .. } => {
            let links = settings.social_links.iter().filter_map(|(link, value)| {
                Some(format!(
                    "{}: {} {}",
                    format!("{link:?}").to_lowercase(),
                    value.as_ref()?.title,
                    value.as_ref()?.uri
                ))
            });
            let text: Vec<String> = settings.description.clone().into_iter().chain(links).collect();
            (!text.is_empty()).then(|| text.join("\n\n"))
        }
        CloudCall::PublishMessage { message, .. } => Some(message.clone()),
        CloudCall::RestartServers { bleed_off_minutes: Some(minutes), .. } => {
            Some(format!("Matchmaking stops at once; servers on older versions stay up {minutes} minutes."))
        }
        CloudCall::DeleteEntry { ordered: true, .. } => None,
        // Roblox's delete endpoint takes no etag, so nothing can make it fail on a newer value.
        CloudCall::DeleteEntry { .. } => {
            Some(format!("Deletes the entry even if it changed since the agent read it.{current}"))
        }
        CloudCall::DeleteDatastore { .. } => Some(
            "Deletes every entry in the store. Roblox keeps it 30 days, so undelete_datastore can bring it back \
             until then."
                .into(),
        ),
        CloudCall::FlushMemory {} => {
            Some("Deletes every sorted map and queue the experience's live servers use, at once.".into())
        }
        CloudCall::WriteMemory { value, ttl_secs, sort_key, .. } => {
            let mut text = format!("New value:\n{}\n\nExpires in {}", pretty(value), span(*ttl_secs));
            if let Some(key) = sort_key {
                text.push_str(&format!("\n\nSort key: {key}"));
            }
            Some(text)
        }
        CloudCall::QueueAdd { value, priority, .. } => {
            let mut text = format!("Item:\n{}", pretty(value));
            if let Some(priority) = priority {
                text.push_str(&format!("\n\nPriority: {priority}"));
            }
            Some(text)
        }
        CloudCall::QueueRead { .. } => Some(
            "Takes items from the front of the queue: other readers don't see them until they come back, unless \
             the agent removes them with queue_discard."
                .into(),
        ),
        CloudCall::UpdateAsset { file, name, description, .. } => {
            let parts = [
                file.as_ref().map(|file| file.display().to_string()),
                name.as_ref().map(|name| format!("Name: {name}")),
                description.as_ref().map(|text| format!("Description: {text}")),
            ];
            Some(parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n"))
        }
        CloudCall::GrantAsset { .. } => {
            Some("Lets this experience load the assets. Roblox never takes a grant to an experience back.".into())
        }
        CloudCall::ArchiveAsset { .. } => Some(
            "Archived assets stop loading in every experience that uses them and leave the Creator Store, until \
             restored."
                .into(),
        ),
        CloudCall::EditBadge { description: Some(description), .. } => Some(description.clone()),
        CloudCall::BanUser { display_reason, private_reason, exclude_alts, .. } => {
            let mut text = format!("Player sees: {display_reason}");
            if let Some(reason) = private_reason {
                text.push_str(&format!("\n\nModerators see: {reason}"));
            }
            text.push_str(if *exclude_alts {
                "\n\nThe player's other accounts stay unbanned"
            } else {
                "\n\nAlso bans the player's other accounts Roblox finds"
            });
            Some(text)
        }
        CloudCall::SetSecret { domain, .. } => Some(match domain.as_deref() {
            Some("*") => "The servers may send it to any domain.".into(),
            Some(domain) => format!("The servers may send it only to {domain}."),
            None => "A new secret stays private: the servers may read it but not send it in a request.".into(),
        }),
        CloudCall::RestartServers { bleed_off_minutes: None, .. }
        | CloudCall::ReadDatastore { .. }
        | CloudCall::IncrementEntry { .. }
        | CloudCall::UndeleteDatastore { .. }
        | CloudCall::SnapshotDatastores {}
        | CloudCall::ReadMemory { .. }
        | CloudCall::DeleteMemory { .. }
        | CloudCall::QueueDiscard { .. }
        | CloudCall::Publish { .. }
        | CloudCall::GetAsset { .. }
        | CloudCall::AssetVersions { .. }
        | CloudCall::RollbackAsset { .. }
        | CloudCall::RestoreAsset { .. }
        | CloudCall::ListProducts { .. }
        | CloudCall::GetProduct { .. }
        | CloudCall::ListPasses { .. }
        | CloudCall::GetPass { .. }
        | CloudCall::ListBadges { .. }
        | CloudCall::EditBadge { .. }
        | CloudCall::ReadSettings { .. }
        | CloudCall::PlaceVersions { .. }
        | CloudCall::ReadBans { .. }
        | CloudCall::UnbanUser { .. }
        | CloudCall::ListSecrets { .. }
        | CloudCall::DeleteSecret { .. } => None,
    }
}

/// What an action does, in a sentence: "publish Lobby".
pub fn verb(action: hangar_core::Action) -> &'static str {
    match action {
        hangar_core::Action::ReadData => "read",
        hangar_core::Action::WriteData => "write",
        hangar_core::Action::Publish => "publish",
        hangar_core::Action::ExecuteLuau => "run Luau in",
        hangar_core::Action::Assets => "manage assets:",
        hangar_core::Action::ReadConfig => "read",
        hangar_core::Action::Products => "edit",
        hangar_core::Action::Settings => "change",
        hangar_core::Action::Message => "send a message on",
        hangar_core::Action::Bans => "moderate",
        hangar_core::Action::Places => "edit places:",
        hangar_core::Action::App => "change Hangar:",
    }
}

/// Why `execute` failed: Roblox's own error, kept so a refused key is checked again, or anything else.
enum Fail {
    Cloud(hangar_cloud::Error),
    Other(String),
}

impl From<String> for Fail {
    fn from(message: String) -> Fail {
        Fail::Other(message)
    }
}

impl From<hangar_cloud::Error> for Fail {
    fn from(error: hangar_cloud::Error) -> Fail {
        Fail::Cloud(error)
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Cloud(error) => std::fmt::Display::fmt(error, f),
            Fail::Other(message) => f.write_str(message),
        }
    }
}

/// Makes the Open Cloud call with the key stored under `key`, whose Roblox user is `user` and,
/// for a group's key, whose group is `group`. `place` is the place the call names, as (place id,
/// project folder, sync mode). Blocks.
fn execute(
    cloud: &hangar_cloud::Client,
    key: &str,
    user: Option<u64>,
    group: Option<u64>,
    universe: u64,
    place: Option<(u64, PathBuf, SyncMode)>,
    call: &CloudCall,
) -> Result<Value, Fail> {
    let secret =
        secrets::load(key).map_err(|error| format!("Could not read the key from {}: {error}", secrets::STORE))?;
    let missing = || format!("No key: its secret is missing from {}. Paste it again under Keys.", secrets::STORE);
    let secret = secret.ok_or_else(missing)?;
    let fail = Fail::Cloud;
    let store = |name, scope| data_store(universe, name, scope);
    let entry = |entry: hangar_cloud::Entry| {
        json!({"id": entry.id, "value": entry.value, "users": entry.users, "attributes": entry.attributes,
            "revision": entry.revision_id, "etag": entry.etag})
    };
    let place_named = |name: &str| place.clone().ok_or_else(|| format!("No place named {name}. See places."));
    let ordered = |entry: hangar_cloud::Ordered| json!({"id": entry.id, "value": entry.value});
    let page = |name: &str, page: hangar_cloud::Page<Value>| json!({name: page.items, "next_page_token": page.next_page_token});
    match call {
        CloudCall::ReadDatastore {
            ordered: true,
            datastore: Some(name),
            entry: None,
            scope,
            descending,
            page_token,
            ..
        } => {
            let list =
                cloud.list_ordered(&secret, &store(name, scope), *descending, page_token.as_deref()).map_err(fail)?;
            let entries: Vec<Value> = list.items.into_iter().map(ordered).collect();
            Ok(json!({"entries": entries, "next_page_token": list.next_page_token}))
        }
        CloudCall::ReadDatastore { ordered: true, datastore: Some(name), entry: Some(id), scope, .. } => {
            cloud.get_ordered(&secret, &store(name, scope), id).map(ordered).map_err(fail)
        }
        CloudCall::WriteDatastore { ordered: true, datastore, entry: id, value, scope, .. } => {
            let value = value.as_i64().ok_or("An ordered data store's value is a whole number.".to_string())?;
            cloud.set_ordered(&secret, &store(datastore, scope), id, value).map(ordered).map_err(fail)
        }
        CloudCall::DeleteEntry { ordered: true, datastore, entry: id, scope } => {
            cloud.delete_ordered(&secret, &store(datastore, scope), id).map_err(fail)?;
            Ok(json!({"deleted": id}))
        }
        CloudCall::IncrementEntry { ordered: true, datastore, entry: id, amount, scope } => {
            cloud.increment_ordered(&secret, &store(datastore, scope), id, *amount).map(ordered).map_err(fail)
        }
        CloudCall::IncrementEntry { datastore, entry: id, amount, scope, .. } => {
            cloud.increment_entry(&secret, &store(datastore, scope), id, *amount).map(entry).map_err(fail)
        }
        CloudCall::DeleteDatastore { datastore } => cloud.delete_data_store(&secret, universe, datastore).map_err(fail),
        CloudCall::UndeleteDatastore { datastore } => {
            cloud.undelete_data_store(&secret, universe, datastore).map_err(fail)
        }
        CloudCall::SnapshotDatastores {} => cloud.snapshot_data_stores(&secret, universe).map_err(fail),
        CloudCall::ReadMemory { map, entry: None, descending, page_token } => {
            let items =
                cloud.list_sorted_map(&secret, universe, map, *descending, page_token.as_deref()).map_err(fail)?;
            Ok(page("items", items))
        }
        CloudCall::ReadMemory { map, entry: Some(id), .. } => {
            cloud.get_sorted_map_item(&secret, universe, map, id).map_err(fail)
        }
        CloudCall::WriteMemory { map, entry: id, value, ttl_secs, sort_key } => {
            let sort_key = match sort_key {
                Some(Value::String(text)) => Some(hangar_cloud::SortKey::Text(text.clone())),
                Some(key) => key.as_f64().map(hangar_cloud::SortKey::Number),
                None => None,
            };
            cloud.set_sorted_map_item(&secret, universe, map, id, value, *ttl_secs, sort_key.as_ref()).map_err(fail)
        }
        CloudCall::DeleteMemory { map, entry: id } => {
            cloud.delete_sorted_map_item(&secret, universe, map, id).map_err(fail)?;
            Ok(json!({"deleted": id}))
        }
        CloudCall::QueueAdd { queue, value, ttl_secs, priority } => {
            cloud.add_queue_item(&secret, universe, queue, value, *ttl_secs, *priority).map_err(fail)
        }
        CloudCall::QueueRead { queue, count, invisible_secs } => {
            cloud.read_queue(&secret, universe, queue, count.unwrap_or(1), *invisible_secs).map_err(fail)
        }
        CloudCall::QueueDiscard { queue, read_id } => {
            cloud.discard_queue_items(&secret, universe, queue, read_id).map_err(fail)?;
            Ok(json!({"discarded": read_id}))
        }
        CloudCall::FlushMemory {} => cloud.flush_memory_store(&secret, universe).map_err(fail),
        CloudCall::UpdateAsset { asset, file, name, description } => {
            let data = file.as_deref().map(payload).transpose()?;
            let change = hangar_cloud::AssetChange {
                display_name: name.as_deref(),
                description: description.as_deref(),
                file: data.as_ref().map(|(name, content_type, bytes)| (name.as_str(), *content_type, bytes.as_slice())),
            };
            cloud.update_asset(&secret, *asset, &change).map_err(fail)
        }
        CloudCall::GrantAsset { assets } => {
            let granted = cloud.grant_asset_use(&secret, universe, assets).map_err(fail)?;
            let refused: Vec<Value> =
                granted.errors.iter().map(|e| json!({"asset_id": e.asset_id, "code": e.code})).collect();
            Ok(json!({"granted": granted.success_asset_ids, "refused": refused}))
        }
        CloudCall::GetAsset { asset } => cloud.get_asset(&secret, *asset).map_err(fail),
        CloudCall::AssetVersions { asset, page_token } => {
            Ok(page("versions", cloud.list_asset_versions(&secret, *asset, page_token.as_deref()).map_err(fail)?))
        }
        CloudCall::RollbackAsset { asset, version } => cloud.rollback_asset(&secret, *asset, *version).map_err(fail),
        CloudCall::ArchiveAsset { asset } => cloud.archive_asset(&secret, *asset, false).map_err(fail),
        CloudCall::RestoreAsset { asset } => cloud.archive_asset(&secret, *asset, true).map_err(fail),
        CloudCall::ListBadges { page_token } => {
            Ok(page("badges", cloud.list_badges(universe, page_token.as_deref()).map_err(fail)?))
        }
        CloudCall::EditBadge { badge, name, description, enabled } => {
            cloud.update_badge(&secret, *badge, name.as_deref(), description.as_deref(), *enabled).map_err(fail)?;
            Ok(json!({"updated": badge}))
        }
        CloudCall::PlaceVersions { page_token, .. } => {
            let place_id = match &place {
                Some((id, ..)) => *id,
                None => root_place(&cloud.get_universe(&secret, universe).map_err(fail)?)?,
            };
            cloud.place_versions(&secret, place_id, page_token.as_deref()).map_err(fail)
        }
        CloudCall::ReadBans { user: Some(user), logs: false, .. } => {
            cloud.get_ban(&secret, universe, *user).map_err(fail)
        }
        CloudCall::ReadBans { user, logs: true, page_token } => {
            Ok(page("logs", cloud.list_ban_logs(&secret, universe, *user, page_token.as_deref()).map_err(fail)?))
        }
        CloudCall::ReadBans { page_token, .. } => {
            Ok(page("bans", cloud.list_bans(&secret, universe, page_token.as_deref()).map_err(fail)?))
        }
        CloudCall::BanUser { user, display_reason, private_reason, duration_secs, exclude_alts } => {
            let ban = hangar_cloud::Ban {
                duration_secs: *duration_secs,
                display_reason,
                private_reason: private_reason.as_deref().unwrap_or(display_reason),
                exclude_alt_accounts: *exclude_alts,
            };
            cloud.set_ban(&secret, universe, *user, Some(&ban)).map_err(fail)
        }
        CloudCall::UnbanUser { user } => cloud.set_ban(&secret, universe, *user, None).map_err(fail),
        CloudCall::ListSecrets { page_token } => {
            Ok(page("secrets", cloud.list_secrets(&secret, universe, page_token.as_deref()).map_err(fail)?))
        }
        // The value never goes back to the agent, nor into the approval or activity.
        CloudCall::SetSecret { secret: id, value, domain } => {
            cloud.set_secret(&secret, universe, id, value, domain.as_deref()).map_err(fail)?;
            Ok(json!({"set": id}))
        }
        CloudCall::DeleteSecret { secret: id } => {
            cloud.delete_secret(&secret, universe, id).map_err(fail)?;
            Ok(json!({"deleted": id}))
        }
        CloudCall::ReadDatastore { datastore: None, prefix, page_token, .. } => {
            let page =
                cloud.list_data_stores(&secret, universe, prefix.as_deref(), page_token.as_deref()).map_err(fail)?;
            Ok(json!({"data_stores": page.items, "next_page_token": page.next_page_token}))
        }
        CloudCall::ReadDatastore { datastore: Some(name), entry: None, scope, prefix, page_token, .. } => {
            let page = cloud
                .list_entries(&secret, &store(name, scope), prefix.as_deref(), page_token.as_deref())
                .map_err(fail)?;
            Ok(json!({"entries": page.items, "next_page_token": page.next_page_token}))
        }
        CloudCall::ReadDatastore {
            datastore: Some(name), entry: Some(id), scope, revisions: true, page_token, ..
        } => {
            let page = cloud.list_revisions(&secret, &store(name, scope), id, page_token.as_deref()).map_err(fail)?;
            let revisions: Vec<Value> = page
                .items
                .into_iter()
                .map(|r| json!({"revision": r.revision_id, "created": r.revision_create_time, "state": r.state}))
                .collect();
            Ok(json!({"revisions": revisions, "next_page_token": page.next_page_token}))
        }
        CloudCall::ReadDatastore {
            datastore: Some(name), entry: Some(id), scope, revision: Some(revision), ..
        } => cloud.get_revision(&secret, &store(name, scope), id, revision).map(entry).map_err(fail),
        CloudCall::ReadDatastore { datastore: Some(name), entry: Some(id), scope, .. } => {
            cloud.get_entry(&secret, &store(name, scope), id).map(entry).map_err(fail)
        }
        CloudCall::DeleteEntry { datastore, entry: id, scope, .. } => {
            cloud.delete_entry(&secret, &store(datastore, scope), id).map_err(fail)?;
            Ok(json!({"deleted": id}))
        }
        CloudCall::WriteDatastore { datastore, entry: id, value, scope, users, attributes, etag, .. } => {
            let store = store(datastore, scope);
            // Roblox replaces users and attributes on every write; the ones left out keep their values.
            let kept = match (users, attributes) {
                (Some(_), Some(_)) => None,
                _ => match cloud.get_entry(&secret, &store, id) {
                    Ok(current) => Some(current),
                    Err(hangar_cloud::Error::NotFound(_)) => None,
                    Err(error) => {
                        let why = format!("Could not read {id} to keep its users and attributes: {error}");
                        return Err(Fail::Other(format!("{why}. Pass both to write it anyway.")));
                    }
                },
            };
            // The agent's etag, else the one just read: a change made in between fails the write
            // instead of being lost.
            let etag = etag.clone().or_else(|| kept.as_ref().and_then(|entry| entry.etag.clone()));
            let kept_users = |entry: &hangar_cloud::Entry| -> Vec<u64> {
                entry.users.iter().filter_map(|user| user.strip_prefix("users/")?.parse().ok()).collect()
            };
            let users = users.clone().unwrap_or_else(|| kept.as_ref().map(kept_users).unwrap_or_default());
            let attributes = attributes.clone().or_else(|| kept.and_then(|entry| entry.attributes));
            let written = cloud.set_entry(&secret, &store, id, value, &users, attributes.as_ref(), etag.as_deref())?;
            Ok(entry(written))
        }
        CloudCall::RestartServers { bleed_off_minutes, .. } => {
            let places: Vec<u64> = place.iter().map(|(id, ..)| *id).collect();
            cloud.restart_servers(&secret, universe, &places, *bleed_off_minutes)?;
            Ok(json!({"restarted": "servers running an older version", "places": places}))
        }
        CloudCall::Publish { place: name, version_type, .. } => {
            let (place_id, folder, mode) = place_named(name)?;
            let file = hangar_places::place_file(&folder, &mode)?;
            let version = match version_type {
                VersionType::Saved => hangar_cloud::VersionType::Saved,
                VersionType::Published => hangar_cloud::VersionType::Published,
            };
            let number = cloud
                .publish_place(&secret, universe, place_id, hangar_cloud::PlaceFormat::Binary, &file, version)
                .map_err(fail)?;
            Ok(json!({"version": number}))
        }
        CloudCall::ExecuteLuau { place: name, code, version, timeout_secs } => {
            let (place_id, ..) = place_named(name)?;
            let timeout = timeout_secs.map(Duration::from_secs);
            let run = match cloud.run_luau(&secret, universe, place_id, *version, code, timeout) {
                Err(hangar_cloud::Error::RateLimited) => return Err(Fail::Other(LUAU_LIMIT.into())),
                run => run?,
            };
            let logs = run.logs.map_or_else(|| json!("Roblox's logs could not be read"), |logs| json!(logs));
            Ok(match run.result {
                Ok(results) => json!({"ok": true, "results": results, "logs": logs}),
                Err(failure) => json!({"ok": false, "error": failure.code, "message": failure.message, "logs": logs}),
            })
        }
        CloudCall::UploadAsset { file, name, description, asset_type, group: group_asked } => {
            let (file_name, content_type, data) = payload(file)?;
            let creator = asset_creator(*group_asked, group, user)?;
            let asset_type = match asset_type {
                AssetType::Animation => hangar_cloud::AssetType::Animation,
                AssetType::Audio => hangar_cloud::AssetType::Audio,
                AssetType::Decal => hangar_cloud::AssetType::Decal,
                AssetType::Image => hangar_cloud::AssetType::Image,
                AssetType::Model => hangar_cloud::AssetType::Model,
                AssetType::Video => hangar_cloud::AssetType::Video,
            };
            let asset = hangar_cloud::NewAsset { asset_type, display_name: name, description, creator };
            let uploaded = cloud.upload_asset(&secret, &asset, &file_name, content_type, &data)?;
            let owner = match creator {
                hangar_cloud::Creator::User(id) => format!("user {id}"),
                hangar_cloud::Creator::Group(id) => format!("group {id}"),
            };
            // An asset Roblox still reviews shows blank in game until it passes.
            Ok(json!({"asset_id": uploaded.id, "owner": owner, "moderation": uploaded.moderation}))
        }
        CloudCall::ListProducts { page_token } | CloudCall::ListPasses { page_token } => {
            let (kind, name) = match call {
                CloudCall::ListProducts { .. } => (ItemKind::Product, "products"),
                _ => (ItemKind::Pass, "passes"),
            };
            let page = cloud.list_items(&secret, universe, kind, page_token.as_deref()).map_err(fail)?;
            let items: Vec<Value> = page.items.iter().map(item_json).collect();
            Ok(json!({name: items, "next_page_token": page.next_page_token}))
        }
        CloudCall::GetProduct { product: id } => {
            cloud.get_item(&secret, universe, ItemKind::Product, *id).map(|item| item_json(&item)).map_err(fail)
        }
        CloudCall::GetPass { pass: id } => {
            cloud.get_item(&secret, universe, ItemKind::Pass, *id).map(|item| item_json(&item)).map_err(fail)
        }
        CloudCall::CreateProduct { fields } | CloudCall::CreatePass { fields } => {
            let kind = if matches!(call, CloudCall::CreateProduct { .. }) { ItemKind::Product } else { ItemKind::Pass };
            // Roblox deletes neither, so a second of the same name would stay for good. A key that may
            // create but not list skips the check.
            if let Some(name) = &fields.name
                && let Ok(Some(same)) = cloud.item_named(&secret, universe, kind, name)
            {
                let what = if kind == ItemKind::Product { "developer product" } else { "game pass" };
                return Err(format!(
                    "This experience already has a {what} named {} (ID {}). Roblox can't delete one, so give this \
                     one another name, or edit that one.",
                    same.name, same.id
                )
                .into());
            }
            let icon = icon(fields)?;
            let created = cloud.create_item(&secret, universe, kind, &item_update(fields, &icon)).map_err(fail)?;
            Ok(item_json(&created))
        }
        CloudCall::EditProduct { product: id, fields } | CloudCall::EditPass { pass: id, fields } => {
            let kind = if matches!(call, CloudCall::EditProduct { .. }) { ItemKind::Product } else { ItemKind::Pass };
            let icon = icon(fields)?;
            cloud.update_item(&secret, universe, kind, *id, &item_update(fields, &icon)).map_err(fail)?;
            Ok(json!({"updated": id}))
        }
        CloudCall::ReadSettings { .. } => {
            let experience = cloud.get_universe(&secret, universe).map_err(fail)?;
            let place_id = match &place {
                Some((id, ..)) => *id,
                None => root_place(&experience)?,
            };
            let place = cloud.get_place(&secret, universe, place_id).map_err(fail)?;
            Ok(json!({"experience": experience, "place": place}))
        }
        CloudCall::EditSettings { settings, .. } => {
            let (experience, place_changes) = settings_patch(settings);
            let mut result = Map::new();
            if !experience.is_empty() {
                let updated = cloud.update_universe(&secret, universe, &experience).map_err(fail)?;
                result.insert("experience".into(), updated);
            }
            if !place_changes.is_empty() {
                let place_id = match &place {
                    Some((id, ..)) => *id,
                    None => root_place(&cloud.get_universe(&secret, universe).map_err(fail)?)?,
                };
                let updated = match cloud.update_place(&secret, universe, place_id, &place_changes) {
                    Err(hangar_cloud::Error::Http { status: 409, message }) => {
                        return Err(Fail::Other(format!(
                            "Roblox refused while the place is open in Team Create ({message}). Ask the user to close \
                             it there, then try again."
                        )));
                    }
                    updated => updated?,
                };
                result.insert("place".into(), updated);
            }
            Ok(Value::Object(result))
        }
        CloudCall::PublishMessage { topic, message } => {
            cloud.publish_message(&secret, universe, topic, message).map_err(fail)?;
            Ok(json!({"published": topic}))
        }
    }
}

/// Data store `name` of experience `universe`, in `scope` when one is named.
fn data_store<'a>(universe: u64, name: &'a str, scope: &'a Option<String>) -> hangar_cloud::Store<'a> {
    let store = hangar_cloud::Store::new(universe, name);
    match scope {
        Some(scope) => store.scope(scope),
        None => store,
    }
}

/// A product or pass as agents read it.
fn item_json(item: &hangar_cloud::Item) -> Value {
    json!({"id": item.id, "name": item.name, "description": item.description, "price": item.price_in_robux,
        "for_sale": item.is_for_sale, "managed_pricing": item.managed_pricing, "icon": item.icon_asset_id})
}

/// A file to send to Roblox, read: (file name, content type, bytes).
type Payload = (String, &'static str, Vec<u8>);

/// `file`, read to send to Roblox, which takes the types `content_type` knows.
fn payload(file: &Path) -> Result<Payload, String> {
    let data = std::fs::read(file).map_err(|error| format!("Could not read {}: {error}", file.display()))?;
    let extension = extension(file);
    let content_type = content_type(&extension).ok_or_else(|| format!("Roblox takes no .{extension} files"))?;
    let name = file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    Ok((name, content_type, data))
}

/// The icon file a product or pass call names, read.
fn icon(fields: &ItemFields) -> Result<Option<Payload>, String> {
    let Some(file) = &fields.icon else { return Ok(None) };
    if !matches!(extension(file).as_str(), "png" | "jpg" | "jpeg" | "bmp") {
        return Err("An icon is a .png, .jpg or .bmp file.".into());
    }
    payload(file).map(Some)
}

/// The cloud crate's form of a product's or pass's fields, with its icon read by `icon`.
fn item_update<'a>(fields: &ItemFields, icon: &'a Option<Payload>) -> hangar_cloud::ItemUpdate<'a> {
    hangar_cloud::ItemUpdate {
        name: fields.name.clone(),
        description: fields.description.clone(),
        price_in_robux: fields.price,
        is_for_sale: fields.for_sale,
        managed_pricing: fields.managed_pricing,
        icon: icon.as_ref().map(|(name, content_type, data)| (name.as_str(), *content_type, data.as_slice())),
    }
}

/// The root place's ID from an experience's settings (`rootPlace`, `universes/1/places/2`).
fn root_place(experience: &Value) -> Result<u64, String> {
    let path = experience["rootPlace"].as_str().unwrap_or_default();
    path.rsplit('/').next().and_then(|id| id.parse().ok()).ok_or_else(|| "Roblox named no root place".into())
}

/// Who owns an uploaded asset: the group asked for, else the key's owner (`key_group` for a
/// group's key, else its user).
fn asset_creator(
    group: Option<u64>,
    key_group: Option<u64>,
    user: Option<u64>,
) -> Result<hangar_cloud::Creator, String> {
    match (group.or(key_group), user) {
        (Some(group), _) => Ok(hangar_cloud::Creator::Group(group)),
        (None, Some(user)) => Ok(hangar_cloud::Creator::User(user)),
        (None, None) => Err("Pass group, or ask the user to check this key again under Keys.".into()),
    }
}

/// A file's extension, lowercase; empty when it has none.
fn extension(file: &Path) -> String {
    file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The content type Open Cloud wants for a file extension.
fn content_type(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "tga" => "image/tga",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "fbx" => "model/fbx",
        "gltf" => "model/gltf+json",
        "glb" => "model/gltf-binary",
        "rbxm" | "rbxmx" => "model/x-rbxm",
        "mp4" => "video/mp4",
        "mov" => "video/mov",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::AtomicIsize;

    use hangar_core::{Action, Rule};

    use super::*;

    #[test]
    fn an_open_studio_changes_only_as_an_agent_asks() {
        let asked = |setting, hidden| match look(setting, hidden) {
            Look::Agent { asked, .. } => asked,
            Look::User { .. } => unreachable!("an agent asked"),
        };
        assert_eq!(asked(NewStudios::Hidden, None), None, "opening a lane again leaves its window alone");
        assert_eq!(asked(NewStudios::Hidden, Some(false)), Some(false), "the user must see something there");
        assert_eq!(asked(NewStudios::Shown, Some(true)), None, "the user wants them shown");
        assert_eq!(look(NewStudios::Hidden, Some(false)), Look::Agent { hidden: true, asked: Some(false) });
    }

    /// A hub over the demo account, its games' folders in a temp folder; the engine runs nothing.
    fn hub() -> (tempfile::TempDir, Arc<Hub>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("data"));
        let account = store.seed(SystemTime::now()).unwrap();
        for workspace in &account.workspaces {
            std::fs::create_dir_all(workspace.folder.as_ref().unwrap()).unwrap();
        }
        let hub = Hub::new(store, account, Settings::default(), dir.path().join("engine"), |_| {});
        (dir, hub)
    }

    fn register(hub: &Hub, cwd: &Path) -> Result<Registered, ControlError> {
        hub.register(Register {
            client: ClientInfo { name: "codex".into(), version: "1.0".into() },
            cwd: cwd.into(),
            pid: 0,
            resume: None,
            game: None,
        })
    }

    fn folder(hub: &Hub, workspace: usize) -> PathBuf {
        hub.lock().account.workspaces[workspace].folder.clone().unwrap()
    }

    /// Registers again as live session `resume`, as HangarMCP does, naming `game`.
    fn register_as(hub: &Hub, cwd: &Path, resume: SessionId, game: Option<&str>) -> Result<Registered, ControlError> {
        hub.register(Register {
            client: ClientInfo { name: "codex".into(), version: "1.0".into() },
            cwd: cwd.into(),
            pid: 0,
            resume: Some(resume),
            game: game.map(Into::into),
        })
    }

    #[test]
    fn sessions_belong_to_the_game_whose_folder_holds_them() {
        let (dir, hub) = hub();
        let game = folder(&hub, 0);
        std::fs::create_dir_all(game.join("Lobby").join("src")).unwrap();
        let inside = register(&hub, &game.join("lobby").join("SRC")).unwrap();
        assert_eq!(inside.workspace, "MyGame", "any case, any depth");
        let copy = |registered: &Registered| hub.lock().sessions[&registered.session].copy.clone();
        assert_eq!(copy(&inside), normalize(&game), "a subfolder works on the game folder itself");
        assert_eq!(register(&hub, &folder(&hub, 1)).unwrap().workspace, "Obby Rush");

        // Outside every game a session gets only the Studio tools, on the Studios connected to Hangar,
        // until it names a game; a call that needs one says which it can name.
        let outside = register(&hub, dir.path()).unwrap();
        assert!(outside.no_game && outside.workspace.is_empty() && outside.places.is_empty());
        let error = hub.task(outside.session, task(Some("Fix the door"), None)).unwrap_err();
        assert!(error.message.starts_with("This needs a game. Your folder is in no game"), "{}", error.message);
        assert!(error.message.contains("MyGame, Obby Rush"), "{}", error.message);
        let tree: StudioCall = serde_json::from_value(json!({"tool": "tree"})).unwrap();
        let error = hub.studio(outside.session, tree).unwrap_err();
        assert!(error.message.starts_with("No Studio is connected to Hangar"), "{}", error.message);

        // A linked git worktree of the game's repo is the game wherever it lies, and works on its copy.
        let gitdir = game.join(".git").join("worktrees").join("fix");
        std::fs::create_dir_all(&gitdir).unwrap();
        let tree = dir.path().join("MyGame-fix");
        std::fs::create_dir_all(tree.join("src")).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}", gitdir.display())).unwrap();
        let worktree = register(&hub, &tree.join("src")).unwrap();
        assert_eq!((worktree.workspace.as_str(), copy(&worktree)), ("MyGame", normalize(&tree)));
        let lobby = worktree.places.iter().find(|p| p.name == "Lobby").unwrap();
        assert!(lobby.folder.starts_with(normalize(&tree)), "{}", lobby.folder.display());
        // A game whose own folder lies inside the worktree is that game, not the main tree's.
        let side = tree.join("Side");
        std::fs::create_dir_all(&side).unwrap();
        hub.lock().account.workspaces[1].folder = Some(side.clone());
        assert_eq!(register(&hub, &side).unwrap().workspace, "Obby Rush");

        // A game with no folder is found by its place's folder, which the session works from.
        let main = {
            let mut state = hub.lock();
            state.account.workspaces[1].folder = None;
            state.account.workspaces[1].places[0].folder.clone()
        };
        std::fs::create_dir_all(main.join("src")).unwrap();
        let by_place = register(&hub, &main.join("src")).unwrap();
        assert_eq!((by_place.workspace.as_str(), copy(&by_place)), ("Obby Rush", normalize(&main)));

        // Once a game holds its folder, a call that needs one sends the session to register again.
        hub.lock().account.workspaces[0].folder = Some(dir.path().into());
        let moved = hub.task(outside.session, task(Some("Fix the door"), None)).unwrap_err();
        assert_eq!(moved.status, ControlError::UNKNOWN_SESSION);
    }

    #[test]
    fn an_agent_in_a_roblox_project_hangar_lacks_adds_it_as_a_game() {
        let (dir, hub) = hub();
        let repo = dir.path().join("NewGame");
        for place in ["Lobby", "Arena"] {
            let folder = repo.join("places").join(place);
            std::fs::create_dir_all(&folder).unwrap();
            let project = format!(r#"{{"name":"{place}","tree":{{"$className":"DataModel"}}}}"#);
            std::fs::write(folder.join("default.project.json"), project).unwrap();
        }
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let games = hub.lock().account.workspaces.len();
        let first = register(&hub, &repo.join("places").join("Lobby")).unwrap();
        assert_eq!(first.workspace, "NewGame", "the whole repo, named by its folder");
        let mut names: Vec<&str> = first.places.iter().map(|p| p.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["Arena", "Lobby"]);
        // Another agent there joins the same game.
        assert_eq!(register(&hub, &repo).unwrap().workspace, "NewGame");
        assert_eq!(hub.lock().account.workspaces.len(), games + 1);
        // A folder without a project file is no game.
        std::fs::create_dir_all(dir.path().join("Notes")).unwrap();
        assert!(register(&hub, &dir.path().join("Notes")).unwrap().no_game);
        // Nor is a folder that only holds projects outside any repo, such as Downloads.
        let loose = dir.path().join("Downloads").join("Loose");
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::write(loose.join("default.project.json"), r#"{"name":"Loose","tree":{"$className":"DataModel"}}"#)
            .unwrap();
        let outside = register(&hub, &dir.path().join("Downloads")).unwrap();
        assert!(outside.no_game);
        assert_eq!(hub.lock().account.workspaces.len(), games + 1);

        // An agent that started elsewhere adds the project by its folder, once.
        let add = |folder: &str| hub.add_game(outside.session, hangar_control::AddGame { folder: folder.into() });
        assert!(add(".").unwrap_err().message.starts_with("Found no Roblox project"));
        let added = "Places: Loose. To work on it, pass game Loose to lane open or task.";
        assert_eq!(add("Loose").unwrap(), format!("Added the game Loose to Hangar. {added}"));
        assert_eq!(add("Loose").unwrap(), format!("The game Loose is in Hangar already. {added}"));
        assert_eq!(hub.lock().account.workspaces.len(), games + 2);

        // Another project of that name gets its own, as agents pick a game by name.
        let twin = dir.path().join("Copies").join("Loose");
        std::fs::create_dir_all(&twin).unwrap();
        std::fs::copy(loose.join("default.project.json"), twin.join("default.project.json")).unwrap();
        let added = add(&twin.to_string_lossy()).unwrap();
        assert!(added.contains("the game Loose 2 to Hangar") && added.contains("pass game Loose 2 to"), "{added}");
        hub.lock().account.workspaces.last_mut().unwrap().name = "loose".into();
        let error = register_as(&hub, &dir.path().join("Downloads"), outside.session, Some("Loose")).unwrap_err();
        assert!(error.message.starts_with("Several games in Hangar are named Loose."), "{}", error.message);
    }

    /// The entry the session records into now, as (id, title, phase).
    fn current(hub: &Hub, session: SessionId) -> (AgentId, String, Phase) {
        let state = hub.lock();
        let agent = state.sessions[&session].agent().unwrap();
        let (w, a) = find(&state.account, state.sessions[&session].workspace.unwrap(), agent).unwrap();
        let entry = &state.account.workspaces[w].agents[a];
        (entry.id, entry.title.clone(), entry.phase)
    }

    fn task(title: Option<&str>, outcome: Option<TaskOutcome>) -> SetTask {
        SetTask { title: title.map(Into::into), goal: None, outcome, summary: outcome.map(|_| "Fixed it".into()) }
    }

    #[test]
    fn a_session_works_while_a_call_runs_and_for_30_seconds_after() {
        let (_dir, hub) = hub();
        let game = folder(&hub, 0);
        let (one, two) = (register(&hub, &game).unwrap().session, register(&hub, &game).unwrap().session);
        hub.task(two, task(Some("Fix the doors"), None)).unwrap();
        let now = Instant::now();
        assert!(hub.agents_using(now).is_empty(), "registering is no call");

        hub.calling(one, true);
        hub.calling(two, true);
        hub.calling(two, false);
        let mut working = hub.agents_using(Instant::now());
        working.sort();
        let untitled = format!("Codex in {}", game.file_name().unwrap().to_string_lossy());
        assert_eq!(working, [untitled.clone(), "Fix the doors".into()], "by their entry's title");
        let later = Instant::now() + RECENT + Duration::from_secs(1);
        assert_eq!(hub.agents_using(later), [untitled], "a call still running counts however long it takes");
        hub.calling(one, false);
        assert!(hub.agents_using(Instant::now() + RECENT + Duration::from_secs(1)).is_empty());
    }

    #[test]
    fn a_session_lists_once_it_starts_a_task_and_settles_when_it_moves_on_or_leaves() {
        let (dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let game = folder(&hub, 0);
        let session = register(&hub, &game).unwrap().session;
        let untitled = format!("Codex in {}", game.file_name().unwrap().to_string_lossy());
        let first = AgentId(session.0);
        assert_eq!(current(&hub, session), (first, untitled, Phase::Running), "recorded at once, by client and folder");
        // Whether it lists, and whether it is at work there or settled.
        let entry = |id: AgentId| {
            hub.snapshot(&mut hangar_core::Sent::default()); // sets which agents are connected
            let state = hub.lock();
            let game = &state.account.workspaces[0];
            let index = game.agents.iter().position(|a| a.id == id).unwrap();
            (game.agents[index].started, game.at_work(SystemTime::now())[index])
        };
        assert!(!entry(first).0, "not listed until it starts a task");
        let listed = hub.task(session, task(None, None)).unwrap();
        assert!(listed.starts_with("You have no task yet"), "{listed}");
        assert!(!entry(first).0, "asking lists nothing");

        // Work is recorded without a task: a cloud call the game's rule denies.
        hub.command(Command::SetRule {
            workspace: Some(workspace),
            env: Env::Live,
            action: Action::ReadData,
            rule: Some(Rule::Deny),
        });
        let read = request("read_datastore", "live", json!({"datastore": "PlayerData", "entry": "1"}));
        assert!(matches!(hub.request(session, read).unwrap(), ActionReply::Denied { .. }));
        // That was long ago: naming the task now still puts it at work.
        {
            let mut state = hub.lock();
            let events = &mut state.account.workspaces[0].agents.iter_mut().find(|a| a.id == first).unwrap().events;
            for index in 0..events.len() {
                events.get_mut(index).unwrap().at -= hangar_core::QUIET * 2;
            }
        }

        // Naming renames the same entry, its work so far with it; renaming again just renames.
        assert_eq!(hub.task(session, task(Some("Fix the door"), None)).unwrap(), "Your task is now Fix the door.");
        hub.task(session, task(Some("Fix the shop door"), None)).unwrap();
        let long = "a".repeat(MAX_TITLE + 1);
        assert_eq!(hub.task(session, task(Some(&long), None)).unwrap_err().status, 400, "titles have a length cap");
        assert_eq!(current(&hub, session), (first, "Fix the shop door".into(), Phase::Running));
        assert_eq!(entry(first), (true, true));
        let listed = hub.task(session, task(None, None)).unwrap();
        assert!(listed.starts_with("Your task: Fix the shop door.\nOther tasks running in this game:"), "{listed}");
        assert!(listed.contains("\n- Shop purchase fix (Codex)"), "{listed}");
        let reply = hub.task(session, task(None, Some(TaskOutcome::Done))).unwrap();
        assert_eq!(reply, "Marked Fix the shop door done.");
        assert!(
            hub.alerts(SystemTime::now())
                .finished
                .iter()
                .any(|(id, _, text)| *id == first && text.ends_with(": Fixed it"))
        );
        let again = hub.task(session, task(None, Some(TaskOutcome::Failed))).unwrap_err();
        assert!(again.message.contains("No task is running"), "{}", again.message);
        assert_eq!(entry(first), (true, true), "done, it lists until the session moves on");

        // The next title starts a new entry; the session keeps its tools.
        assert_eq!(hub.task(session, task(Some("Add a shop"), None)).unwrap(), "Started Add a shop.");
        let (second, _, phase) = current(&hub, session);
        assert!(second != first && phase == Phase::Running);
        assert_eq!((entry(first), entry(second)), ((true, false), (true, true)), "the finished one settles");
        let tree: StudioCall = serde_json::from_value(json!({"tool": "tree"})).unwrap();
        assert_eq!(hub.studio(session, tree).unwrap_err().status, 400, "no lane yet, but not refused");

        // The process exits: the unfinished task ends, the finished one stays done, both settle.
        hub.end(session, EndSession).unwrap();
        assert_eq!((entry(first), entry(second)), ((true, false), (true, false)));
        let on_disk = || {
            hub.store.flush();
            Store::new(dir.path().join("data")).load().unwrap().unwrap()
        };
        let saved = on_disk();
        let phase = |id: AgentId| saved.workspaces[0].agents.iter().find(|a| a.id == id).map(|a| a.phase);
        assert_eq!((phase(first), phase(second)), (Some(Phase::Done), Some(Phase::Ended)));
        let EventKind::Approval(approval) =
            &saved.workspaces[0].agents.iter().find(|a| a.id == first).unwrap().events[1].kind
        else {
            panic!()
        };
        assert_eq!(approval.state, ApprovalState::ByRule(Rule::Deny));

        // A client that connects and leaves without doing anything leaves no entry.
        let idle = register(&hub, &game).unwrap().session;
        hub.end(idle, EndSession).unwrap();
        assert!(hub.lock().account.workspaces[0].agents.iter().all(|a| a.id.0 != idle.0));
        assert!(phase(AgentId(idle.0)).is_none() && on_disk().workspaces[0].agents.iter().all(|a| a.id.0 != idle.0));
    }

    #[test]
    fn an_entry_the_user_removes_is_replaced_while_its_session_goes_on() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        hub.task(session, task(Some("Ship"), Some(TaskOutcome::Done))).unwrap();
        hub.command(Command::RemoveAgent { workspace, agent: AgentId(session.0) });
        hub.command(Command::SetRule {
            workspace: Some(workspace),
            env: Env::Live,
            action: Action::ReadData,
            rule: Some(Rule::Deny),
        });
        let read = request("read_datastore", "live", json!({"datastore": "PlayerData", "entry": "1"}));
        assert!(matches!(hub.request(session, read).unwrap(), ActionReply::Denied { .. }), "cloud still works");
        let (agent, title, phase) = current(&hub, session);
        assert!(agent.0 != session.0 && title.starts_with("Codex in ") && phase == Phase::Running);
        assert_eq!(hub.task(session, task(Some("Ship again"), None)).unwrap(), "Your task is now Ship again.");
    }

    #[test]
    fn ending_a_finished_entry_ends_its_session_and_the_task_it_went_on_to() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let first = AgentId(session.0);
        hub.task(session, task(Some("Ship"), Some(TaskOutcome::Done))).unwrap();
        hub.task(session, task(Some("Ship more"), None)).unwrap();
        let (second, ..) = current(&hub, session);
        hub.command(Command::EndSession { workspace, agent: first });
        assert_eq!(hub.task(session, task(None, Some(TaskOutcome::Done))).unwrap_err().status, 410);
        {
            let state = hub.lock();
            let phase = |id: AgentId| state.account.workspaces[0].agents.iter().find(|a| a.id == id).map(|a| a.phase);
            assert_eq!((phase(first), phase(second)), (Some(Phase::Done), Some(Phase::Ended)));
        }

        // A finished task asks, and its session goes on to the next while that waits: ending the
        // session denies the approval, and the finished task stays done.
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        hub.task(session, task(Some("Read the data"), Some(TaskOutcome::Done))).unwrap();
        hub.command(Command::SetRule {
            workspace: Some(workspace),
            env: Env::Live,
            action: Action::ReadData,
            rule: Some(Rule::Ask),
        });
        let read = request("read_datastore", "live", json!({"datastore": "PlayerData", "entry": "1"}));
        assert!(matches!(hub.request(session, read).unwrap(), ActionReply::Pending { .. }));
        let (done, ..) = current(&hub, session);
        hub.task(session, task(Some("Write it back"), None)).unwrap();
        hub.command(Command::EndSession { workspace, agent: done });
        let state = hub.lock();
        let entry = state.account.workspaces[0].agents.iter().find(|a| a.id == done).unwrap();
        assert!(entry.phase == Phase::Done && entry.pending().next().is_none());
    }

    #[test]
    fn requests_follow_the_rules_and_ended_sessions_are_refused() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let read = |env: &str| -> ActionRequest {
            serde_json::from_value(json!({"action": "read_datastore", "env": env, "target": "anything",
                "params": {"datastore": "PlayerData", "entry": "1"}}))
            .unwrap()
        };
        let set = |action, rule| {
            hub.command(Command::SetRule { workspace: Some(workspace), env: Env::Live, action, rule: Some(rule) })
        };

        set(Action::ReadData, Rule::Deny);
        assert!(matches!(hub.request(session, read("live")).unwrap(), ActionReply::Denied { .. }));
        set(Action::ReadData, Rule::Ask);
        let ActionReply::Pending { approval } = hub.request(session, read("live")).unwrap() else { panic!() };
        assert_eq!(hub.approval(session, approval).unwrap(), ActionReply::Pending { approval });
        let waiting = hub.alerts(SystemTime::now()).waiting;
        let asked = waiting.iter().find(|w| w.agent.0 == session.0).unwrap();
        assert!(asked.text.contains("PlayerData/1"), "the approval shows the call, not the agent's target");

        // Allowed, it runs in the background at once; the demo key has no secret, so it fails, and
        // that is recorded.
        let decide = Command::Decide { workspace, agent: asked.agent, event: asked.event, decision: Decision::Allow };
        hub.command(decide);
        let error = finished(&hub, session, approval).unwrap_err();
        assert!(error.message.starts_with("No key"), "{}", error.message);
        {
            let state = hub.lock();
            let (w, a) = find(&state.account, workspace, asked.agent).unwrap();
            let last = &state.account.workspaces[w].agents[a].events.last().unwrap().kind;
            assert!(matches!(last, EventKind::Cloud { error: Some(_), .. }), "{last:?}");
        }

        hub.command(Command::EndSession { workspace, agent: asked.agent });
        let refused = hub.request(session, read("live")).unwrap_err();
        assert_eq!(refused.status, 410);
        assert_eq!(refused.message, "The user ended this session in Hangar.");
        let tree: StudioCall = serde_json::from_value(json!({"tool": "tree"})).unwrap();
        assert_eq!(hub.studio(session, tree).unwrap_err().status, 410);
    }

    fn request(action: &str, env: &str, params: Value) -> ActionRequest {
        serde_json::from_value(json!({"action": action, "env": env, "params": params})).unwrap()
    }

    /// The approval's reply once its call stopped running.
    fn finished(hub: &Hub, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError> {
        loop {
            match hub.approval(session, approval) {
                Ok(ActionReply::Running { .. }) => std::thread::sleep(Duration::from_millis(10)),
                reply => return reply,
            }
        }
    }

    #[test]
    fn agents_add_and_link_places_once_approved_or_at_once() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let game = folder(&hub, 0);
        let session = register(&hub, &game).unwrap().session;
        let change = |value: Value| -> PlaceChange { serde_json::from_value(value).unwrap() };
        let events = || {
            let state = hub.lock();
            state.account.workspaces[0].agents.iter().find(|a| a.id.0 == session.0).unwrap().events.len()
        };
        let before = events();
        // Every input is checked before the user is asked.
        let refused = [
            (json!({"action": "add", "name": " lobby "}), "already has a place named lobby"),
            (json!({"action": "add", "name": "Shop", "place_id": 0, "env": "test"}), "positive integers"),
            (json!({"action": "add", "name": "Shop", "place_id": 5}), "Pass env"),
            (json!({"action": "add", "name": "Shop/Main"}), "without /"),
            (json!({"action": "add", "name": "Shop", "folder": "../Elsewhere"}), "inside your working directory"),
            (json!({"action": "add", "name": "Shop", "place_id": 234567, "env": "live"}), "Arena already has"),
            (json!({"action": "add", "name": "Shop", "live_universe": 9}), "already has the live experience"),
            (json!({"action": "link", "place": "Lobby"}), "link needs"),
            (json!({"action": "link", "place": "Lobby", "place_id": 7, "env": "live"}), "already has live place"),
            (json!({"action": "link", "place": "Shop", "place_id": 7, "env": "test"}), "No place named Shop"),
        ];
        for (call, error) in refused {
            let message = hub.place_change(session, change(call)).unwrap_err().message;
            assert!(message.contains(error), "{message}");
        }
        assert_eq!(events(), before);

        // Allowed in Settings it applies at once, and Activity shows it. (Linking the test
        // experience first keeps Hangar from asking Roblox for the place's.)
        {
            let mut state = hub.lock();
            state.settings.agent_changes.places = Rule::Allow;
            state.settings.agent_changes.safeguards = Rule::Allow;
            state.account.workspaces[0].set_experience(Env::Test, None);
        }
        let link = json!({"action": "link", "place": "Arena", "place_id": 999, "env": "test", "test_universe": 77});
        let ActionReply::Running { approval } = hub.place_change(session, change(link)).unwrap() else { panic!() };
        let done = json!("Linked test place 999, test experience 77 to Arena in MyGame.");
        assert_eq!(finished(&hub, session, approval).unwrap(), ActionReply::Done { env: Env::Test, result: done });
        {
            let mut state = hub.lock();
            let w = &state.account.workspaces[0];
            assert_eq!(w.places.iter().find(|p| p.name == "Arena").unwrap().ids.test, Some(999));
            assert_eq!(w.experience(Env::Test).map(|e| e.universe_id), Some(77));
            let entry = w.agents.iter().find(|a| a.id.0 == session.0).unwrap();
            let EventKind::Approval(approval) = &entry.events.last().unwrap().kind else { panic!() };
            assert_eq!((approval.action, approval.state), (Action::Places, ApprovalState::ByRule(Rule::Allow)));
            state.settings.agent_changes = Default::default();
        }

        // Asked, as by default: nothing changes until the user allows it.
        let add = json!({"action": "add", "name": "Shop", "place_id": 456, "env": "test"});
        let ActionReply::Pending { approval } = hub.place_change(session, change(add)).unwrap() else { panic!() };
        let asked = hub.alerts(SystemTime::now()).waiting.into_iter().find(|w| w.agent.0 == session.0).unwrap();
        assert_eq!(asked.text, "Codex in MyGame wants to edit places: add Shop to MyGame with test place 456 on test");
        assert!(!hub.lock().account.workspaces[0].places.iter().any(|p| p.name == "Shop"));
        hub.command(Command::Decide { workspace, agent: asked.agent, event: asked.event, decision: Decision::Allow });
        let done = ActionReply::Done { env: Env::Test, result: json!("Added Shop to MyGame with test place 456.") };
        assert_eq!(finished(&hub, session, approval).unwrap(), done);
        {
            let state = hub.lock();
            let shop = state.account.workspaces[0].places.iter().find(|p| p.name == "Shop").unwrap();
            assert_eq!((shop.ids, &shop.folder), (PlaceIds { live: None, test: Some(456) }, &game));
        }
    }

    #[test]
    fn agents_change_hangar_at_once_or_once_approved() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let change = |value: Value| hub.app(session, serde_json::from_value(value).unwrap());
        let last = || {
            let state = hub.lock();
            let entry = state.account.workspaces[0].agents.iter().find(|a| a.id.0 == session.0).unwrap();
            let EventKind::Approval(approval) = &entry.events.last().unwrap().kind else { panic!() };
            (approval.action, approval.state)
        };
        let publish = || {
            let state = hub.lock();
            state.account.workspaces[0].rule(&state.account.rules, Env::Live, Action::Publish)
        };

        // A stricter rule applies at once, and Activity shows it.
        let rule = |rule| json!({"action": "rules", "env": "live", "rules": {"publish": rule}});
        let ActionReply::Running { approval } = change(rule("deny")).unwrap() else { panic!() };
        let done = json!("Changed Hangar: set MyGame's rules on live: publish to Deny.");
        assert_eq!(finished(&hub, session, approval).unwrap(), ActionReply::Done { env: Env::Live, result: done });
        assert_eq!((publish(), last()), (Rule::Deny, (Action::App, ApprovalState::ByRule(Rule::Allow))));

        // A looser one waits, and allowing it for the session allows only this one.
        let ActionReply::Pending { approval } = change(rule("allow")).unwrap() else { panic!() };
        assert_eq!(publish(), Rule::Deny);
        let asked = hub.alerts(SystemTime::now()).waiting.into_iter().find(|w| w.agent.0 == session.0).unwrap();
        let says = "wants to change Hangar: set MyGame's rules on live: publish to Allow";
        assert!(asked.text.ends_with(says), "{}", asked.text);
        let decision = Decision::AllowForSession;
        hub.command(Command::Decide { workspace, agent: asked.agent, event: asked.event, decision });
        finished(&hub, session, approval).unwrap();
        assert_eq!((publish(), last()), (Rule::Allow, (Action::App, ApprovalState::Allowed)));
        let again = json!({"action": "rules", "env": "live", "rules": {"ban_user": "allow"}});
        assert!(matches!(change(again).unwrap(), ActionReply::Pending { .. }));

        // Nothing to change records nothing, and a wrong name is refused before the user is asked.
        let same = change(rule("allow")).unwrap();
        let ActionReply::Done { result, .. } = same else { panic!("{same:?}") };
        assert!(result.as_str().unwrap().starts_with("Nothing to change"));

        // What the user denies agents is refused without asking them, and Activity shows it.
        hub.lock().settings.agent_changes.removing = Rule::Deny;
        let remove = json!({"action": "remove_place", "place": "Lobby"});
        assert!(matches!(change(remove).unwrap(), ActionReply::Denied { .. }));
        assert_eq!(last(), (Action::App, ApprovalState::ByRule(Rule::Deny)));
        assert!(change(json!({"action": "place", "place": "Nowhere"})).unwrap_err().message.contains("No place named"));
    }

    #[test]
    fn an_ended_session_never_runs_what_the_user_allowed() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let publish = request("publish", "live", json!({"place": "Lobby", "replace": true}));
        let ActionReply::Pending { approval } = hub.request(session, publish).unwrap() else { panic!() };
        let asked = hub.alerts(SystemTime::now()).waiting.into_iter().find(|w| w.agent.0 == session.0).unwrap();
        hub.command(Command::EndSession { workspace, agent: asked.agent });
        hub.command(Command::Decide { workspace, agent: asked.agent, event: asked.event, decision: Decision::Allow });
        assert_eq!(hub.approval(session, approval).unwrap_err().status, 410);
        let state = hub.lock();
        let (w, a) = find(&state.account, workspace, asked.agent).unwrap();
        let events = &state.account.workspaces[w].agents[a].events;
        assert!(!events.iter().any(|e| matches!(e.kind, EventKind::Cloud { .. })), "nothing ran");
    }

    #[test]
    fn requests_check_the_place_and_show_the_whole_call() {
        let (_dir, hub) = hub();
        let game = folder(&hub, 0);
        let session = register(&hub, &game).unwrap().session;
        let events = |hub: &Hub| {
            let state = hub.lock();
            state.account.workspaces[0].agents.iter().find(|a| a.id.0 == session.0).unwrap().events.len()
        };
        let before = events(&hub);
        // The demo's Lobby has only a live place ID: publishing to test is refused before asking.
        let error = hub.request(session, request("publish", "test", json!({"place": "Lobby"}))).unwrap_err();
        assert!(error.message.contains("no test place ID"), "{}", error.message);
        // A publish replaces the whole place, so it needs replace, and never reaches a protected live place.
        let error = hub.request(session, request("publish", "live", json!({"place": "Lobby"}))).unwrap_err();
        assert!(error.message.contains("pass replace true"), "{}", error.message);
        hub.lock().account.workspaces[0].places[0].protected = true;
        let replace = json!({"place": "Lobby", "replace": true});
        let error = hub.request(session, request("publish", "live", replace)).unwrap_err();
        assert!(error.message.contains("protected"), "{}", error.message);
        hub.lock().account.workspaces[0].places[0].protected = false;
        // A file of the wrong kind for the asset type is refused before the user is asked.
        let upload = json!({"file": "art/song.mp3", "name": "Icon", "type": "image"});
        let error = hub.request(session, request("upload_asset", "live", upload)).unwrap_err();
        assert!(error.message.contains("takes a .png"), "{}", error.message);
        assert_eq!(events(&hub), before);

        // A file outside the working directory is refused, absolute or climbing out of it.
        let elsewhere = game.parent().unwrap().join("secret.png");
        for file in [Path::new("../secret.png"), elsewhere.as_path()] {
            let upload = json!({"file": file, "name": "Icon", "type": "image"});
            let error = hub.request(session, request("upload_asset", "live", upload)).unwrap_err();
            assert!(error.message.contains("inside your working directory"), "{}", error.message);
        }

        // A relative file is the agent's, and the approval shows its full path and previews it.
        std::fs::create_dir_all(game.join("art")).unwrap();
        std::fs::write(game.join("art").join("icon.png"), b"icon").unwrap();
        let upload = json!({"file": "art/icon.png", "name": "Icon", "type": "image"});
        let ActionReply::Pending { .. } = hub.request(session, request("upload_asset", "live", upload)).unwrap() else {
            panic!()
        };
        let state = hub.lock();
        let agent = state.account.workspaces[0].agents.iter().find(|a| a.id.0 == session.0).unwrap();
        let EventKind::Approval(approval) = &agent.events.last().unwrap().kind else { panic!() };
        assert_eq!(approval.detail.as_deref(), Some(normalize(&game).join("art").join("icon.png").to_str().unwrap()));
        let upload = approval.upload.clone().expect("read for its preview");
        assert_eq!((upload.kind, upload.size, upload.changed()), (UploadKind::Image, 4, false));
        drop(state);
        std::fs::write(&upload.path, b"other").unwrap();
        assert!(upload.changed(), "written since the user was asked");
    }

    #[test]
    fn sync_log_reads_a_place_that_synced_or_the_lane_newest_last() {
        let (_dir, hub) = hub();
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let (workspace, place) = {
            let state = hub.lock();
            let game = &state.account.workspaces[0];
            let place = game.places.iter().find(|p| p.mode == SyncMode::Hangar).unwrap();
            (game.id, place.name.clone())
        };
        let log = |limit| hub.log(session, SyncLog { place: Some(place.clone()), limit });
        assert!(log(None).unwrap_err().message.contains("has not synced since Hangar started"));
        let lane = hub.log(session, SyncLog::default()).unwrap_err();
        assert!(lane.message.starts_with("Open a lane first"), "{}", lane.message);

        let id = hub.place_target(workspace, &place).unwrap();
        hub.engine.serve(&id).unwrap();
        hub.engine.stop(&id);
        let all = log(None).unwrap();
        assert!(all.len() >= 2, "{all:?}");
        assert_eq!(log(Some(1)).unwrap(), all[all.len() - 1..], "the newest lines");
    }

    #[test]
    fn removing_a_game_removes_its_places_from_the_engine() {
        let (_dir, hub) = hub();
        let (workspace, place) = {
            let state = hub.lock();
            (state.account.workspaces[0].id, state.account.workspaces[0].places[0].name.clone())
        };
        let id = hub.place_target(workspace, &place).unwrap();
        hub.command(Command::RemoveWorkspace { workspace });
        // Removing runs off the window's thread, after the place's earlier commands.
        let gone = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            hub.engine.status(&id).is_none()
        });
        assert!(gone, "the game's place left the engine, its sync and ports with it");
    }

    #[test]
    fn places_open_takes_names_any_place_id_and_versions() {
        let (_dir, hub) = hub();
        let state = hub.lock();
        let game = &state.account.workspaces[0];
        let lobby = game.places[0].name.clone();
        let (id, universe) = game.published(&game.places[0]).unwrap();
        let open = |place: Option<&str>, place_id: Option<u64>, version: Option<u64>| {
            to_open(game, &OpenPlace { place: place.map(Into::into), place_id, version, ..OpenPlace::default() })
        };
        let own = Ok(ToOpen::Own { name: lobby.clone() });
        assert_eq!(open(Some(&lobby), None, None), own);
        assert_eq!(open(None, Some(id), None), own, "the game's own place by ID opens as by name");
        let version = Ok(ToOpen::Published { place_id: id, universe, version: Some(3) });
        assert_eq!(open(Some(&lobby), None, Some(3)), version);
        assert_eq!(open(None, Some(id), Some(3)), version);
        assert_eq!(open(None, Some(999), None), Ok(ToOpen::Elsewhere { place_id: 999, version: None }));
        assert!(open(Some("Nope"), None, None).unwrap_err().contains("No place named Nope"));
        assert_eq!(
            studio_link(id, universe, Some(3)),
            format!(
                "roblox-studio:1+launchmode:edit+task:EditPlaceRevision+placeId:{id}+universeId:{universe}+placeVersion:3"
            )
        );
    }

    #[test]
    fn settings_become_open_cloud_fields_and_unfit_calls_are_refused() {
        let call = |params: Value| {
            serde_json::from_value::<ActionRequest>(json!({"action": "edit_settings", "params": params})).unwrap().call
        };
        let CloudCall::EditSettings { settings, .. } = call(json!({"name": "MyGame", "server_size": 20,
            "private_servers": false, "devices": {"vr": false}, "social_links": {"discord": null}}))
        else {
            panic!()
        };
        let (experience, place) = settings_patch(&settings);
        assert_eq!(
            Value::Object(experience),
            json!({"privateServerPriceRobux": null, "vrEnabled": false, "discordSocialLink": null}),
            "null clears a field"
        );
        assert_eq!(Value::Object(place), json!({"displayName": "MyGame", "serverSize": 20}));
        assert!(unfit(&call(json!({}))).is_some(), "nothing to change");
        assert!(unfit(&call(json!({"private_servers": true}))).is_some(), "on needs a price");
        let create = serde_json::from_value::<ActionRequest>(json!({"action": "create_pass", "params": {"price": 5}}));
        assert_eq!(unfit(&create.unwrap().call).as_deref(), Some("Creating one needs name."));
    }

    #[test]
    fn a_call_without_env_reaches_the_side_its_session_started_on() {
        let (_dir, hub) = hub();
        let game = folder(&hub, 0);
        let session = register(&hub, &game).unwrap().session;
        let publish = |env: Option<&str>| -> ActionRequest {
            let params = json!({"place": "Lobby", "replace": true});
            serde_json::from_value(json!({"action": "publish", "env": env, "params": params})).unwrap()
        };
        // MyGame has both experiences, so no env means test, where the demo's Lobby has no place ID.
        let error = hub.request(session, publish(None)).unwrap_err();
        assert!(error.message.contains("no test place ID"), "{}", error.message);

        // The user removes the test experience: the session never drifts to live on its own.
        hub.lock().account.workspaces[0].set_experience(Env::Test, None);
        let error = hub.request(session, publish(None)).unwrap_err();
        assert!(error.message.contains("removed in Hangar after you connected"), "{}", error.message);
        let error = hub.request(session, publish(Some("test"))).unwrap_err();
        assert_eq!(error.message, "This game has no test experience in Hangar. Pass env live, its only one.");

        // A session that starts now must name live, the only one, to change it; the approval names
        // what it builds.
        let session = register(&hub, &game).unwrap().session;
        let error = hub.request(session, publish(None)).unwrap_err();
        assert!(error.message.contains("pass env live"), "{}", error.message);
        let ActionReply::Pending { .. } = hub.request(session, publish(Some("live"))).unwrap() else { panic!() };
        let state = hub.lock();
        let agent = state.account.workspaces[0].agents.iter().find(|a| a.id.0 == session.0).unwrap();
        let EventKind::Approval(approval) = &agent.events.last().unwrap().kind else { panic!() };
        assert_eq!(approval.env, Env::Live);
        assert!(approval.detail.as_deref().unwrap().contains("built only from the files in"), "{:?}", approval.detail);
    }

    #[test]
    fn a_session_carries_on_after_a_restart_and_idle_ones_go() {
        let (dir, hub) = hub();
        let game = folder(&hub, 0);
        let old = register(&hub, &game).unwrap().session;
        hub.task(old, task(Some("Fix the door"), None)).unwrap();
        // It worked in a place's own Studio (lane 0).
        let (workspace, place) = {
            let mut state = hub.lock();
            let w = &mut state.account.workspaces[0];
            let place = w.places.iter().find(|p| p.mode == SyncMode::Hangar).unwrap().name.clone();
            let entry = w.agents.iter_mut().find(|a| a.id.0 == old.0).unwrap();
            entry.place = place.clone();
            let (workspace, agent) = (w.id, entry.id);
            hub.save_agent(&state, workspace, agent);
            (workspace, place)
        };
        let idle = register(&hub, &game).unwrap().session;
        // As quitting does: a diff refresh of its own thread may keep the hub past the drop.
        hub.store.flush();
        drop(hub);
        let store = Store::new(dir.path().join("data"));
        let (account, _) = Hub::load(&store).unwrap();
        let agents = &account.workspaces[0].agents;
        assert!(agents.iter().all(|a| a.id.0 != idle.0), "an entry that never started goes");
        let left = agents.iter().find(|a| a.id.0 == old.0).unwrap();
        assert_eq!(left.phase, Phase::Ended, "the one left working ends");
        let restarted = Hub::new(store, account, Settings::default(), dir.path().join("engine"), |_| {});
        assert_eq!(restarted.places(old, ListPlaces).unwrap_err().status, ControlError::UNKNOWN_SESSION);

        // HangarMCP registers again with the session it had: the same entry runs again.
        let resume = Register {
            client: ClientInfo { name: "codex".into(), version: "1.0".into() },
            cwd: game.clone(),
            pid: 0,
            resume: Some(old),
            game: None,
        };
        let own = restarted.place_target(workspace, &place).unwrap();
        restarted.engine.serve(&own).unwrap();
        assert_eq!(restarted.register(resume).unwrap().session, old);
        let lane = restarted.lock().sessions[&old].lane(&None).map(|l| (l.number, l.target.clone()));
        assert_eq!(lane, Some((0, own.clone())), "back in the place's own Studio");
        let SyncReply::Status { targets, .. } = Handler::sync(restarted.as_ref(), old, SyncCall::Status).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(targets.iter().filter(|t| t.target == place).count(), 1, "lane zero is also the synced place");
        restarted.engine.stop(&own);
        let state = restarted.lock();
        let back = state.account.workspaces[0].agents.iter().find(|a| a.id.0 == old.0).unwrap();
        assert!(back.phase == Phase::Running && back.title == "Fix the door");
        assert!(matches!(back.events.last().unwrap().kind, EventKind::Reconnected));
        drop(state);

        let new = register(&restarted, &game).unwrap().session;
        assert_ne!(new, old, "the old id is never handed out again");
        restarted.end(new, EndSession).unwrap();
        assert_eq!(restarted.places(new, ListPlaces).unwrap_err().status, 410, "an ended session stays ended");

        // One the user ended never comes back, though HangarMCP asks to resume it.
        restarted.command(Command::EndSession { workspace, agent: AgentId(old.0) });
        let resume = Register {
            client: ClientInfo { name: "codex".into(), version: "1.0".into() },
            cwd: game.clone(),
            pid: 0,
            resume: Some(old),
            game: None,
        };
        assert_eq!(restarted.register(resume).unwrap_err().status, 410);
    }

    #[test]
    fn uploads_go_to_the_group_asked_for_else_the_keys_owner() {
        use hangar_cloud::Creator;
        assert_eq!(asset_creator(Some(7), Some(8), Some(123456)), Ok(Creator::Group(7)));
        assert_eq!(asset_creator(None, Some(8), Some(123456)), Ok(Creator::Group(8)), "a group's key uploads for it");
        assert_eq!(asset_creator(None, None, Some(123456)), Ok(Creator::User(123456)));
        assert!(asset_creator(None, None, None).is_err());
        // Keys saved before the user was kept load without one.
        let old = json!({"id": "a", "name": "Main", "owner": "User 123456", "universes": [1], "expires": null,
            "last_used": null});
        assert_eq!(serde_json::from_value::<hangar_core::Key>(old).unwrap().user, None);
    }

    /// Live heap bytes, for the benchmarks' memory figures.
    static LIVE: AtomicIsize = AtomicIsize::new(0);

    struct Counting;

    // SAFETY: forwards every call to the system allocator unchanged, only counting sizes.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: as the caller promised for `layout`.
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                LIVE.fetch_add(layout.size() as isize, std::sync::atomic::Ordering::Relaxed);
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` came from `alloc` or `realloc` with `layout`.
            unsafe { System.dealloc(ptr, layout) };
            LIVE.fetch_sub(layout.size() as isize, std::sync::atomic::Ordering::Relaxed);
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: as the caller promised for `ptr`, `layout` and `new_size`.
            let moved = unsafe { System.realloc(ptr, layout, new_size) };
            if !moved.is_null() {
                let grew = new_size as isize - layout.size() as isize;
                LIVE.fetch_add(grew, std::sync::atomic::Ordering::Relaxed);
            }
            moved
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// The line a snapshot crosses the pipe as.
    fn state_line(hub: &Hub, sent: &mut hangar_core::Sent) -> String {
        crate::ipc::state_line(&hub.snapshot(sent))
    }

    /// What snapshots cost the host with a long history (200 finished agents of 150 events) while 6
    /// agents run with full Output: the first a window gets, one when nothing changed, and one per
    /// Output line Studio prints. Run with
    /// `cargo test -p hangar --release -- --ignored snapshot_cost --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn snapshot_cost() {
        let (_dir, hub) = hub();
        {
            let mut state = hub.lock();
            let w = &mut state.account.workspaces[0];
            for n in 0..206 {
                let mut agent = Agent::start(
                    AgentId(10_000 + n),
                    "Codex".into(),
                    "Fix the shop".into(),
                    "C:/MyGame".into(),
                    Vec::new(),
                    SystemTime::now(),
                );
                agent.started = true;
                for _ in 0..75 {
                    agent.events.push(Event {
                        at: SystemTime::now(),
                        kind: EventKind::StudioTool { tool: "inspect".into(), change: None },
                    });
                    let code =
                        "local part = workspace:FindFirstChild('Door')\nreturn part and part.Position\n".repeat(4);
                    agent.events.push(Event { at: SystemTime::now(), kind: EventKind::RanLuau { code, error: None } });
                }
                if n < 200 {
                    agent.finish(Finish::Done, Some("Fixed the shop".into()), SystemTime::now());
                } else {
                    agent.output = (0..OUTPUT_KEPT)
                        .map(|i| OutputLine {
                            at: SystemTime::now(),
                            level: Level::Output,
                            text: format!("[server] round {i}: Player1 dealt 12 damage to Dummy"),
                            refs: Vec::new(),
                        })
                        .collect();
                }
                w.agents.push(agent);
            }
            let running = w.agents.iter().filter(|a| a.live()).count();
            println!("{} agents, {running} running", w.agents.len());
        }
        let time = |what: &str, sent: &mut hangar_core::Sent, change: &dyn Fn()| {
            let mut samples: Vec<(Duration, usize)> = (0..20)
                .map(|_| {
                    change();
                    let started = Instant::now();
                    let line = state_line(&hub, sent);
                    (started.elapsed(), line.len())
                })
                .collect();
            samples.sort();
            let (p50, max, bytes) = (samples[10].0, samples[19].0, samples[10].1);
            println!("{what:<36} p50 {p50:>10.3?}, max {max:>10.3?}, {bytes:>9} bytes");
        };
        time("snapshot for a new window", &mut hangar_core::Sent::default(), &|| ());
        let before = LIVE.load(std::sync::atomic::Ordering::Relaxed);
        let mut sent = hangar_core::Sent::default();
        drop(state_line(&hub, &mut sent));
        let kept = LIVE.load(std::sync::atomic::Ordering::Relaxed) - before;
        println!("{:<36} {:>9.2} MB", "kept for the open window", kept as f64 / (1024.0 * 1024.0));
        time("snapshot, nothing changed", &mut sent, &|| ());
        let print = || {
            let mut state = hub.lock();
            let agent = state.account.workspaces[0].agents.last_mut().unwrap();
            let text = "[server] Player1 dealt 12 damage to Dummy".into();
            let line = OutputLine { at: SystemTime::now(), level: Level::Output, text, refs: Vec::new() };
            agent.print(line, OUTPUT_KEPT);
        };
        time("snapshot after one Output line", &mut sent, &print);
        let started = Instant::now();
        std::hint::black_box(hub.alerts(SystemTime::now()));
        println!("{:<36} {:>10.3?}", "alerts", started.elapsed());
    }

    /// What the hub adds to each Studio call before and after the engine's: run with
    /// `cargo test -p hangar --release -- --ignored studio_call_overhead --nocapture`.
    #[test]
    #[ignore = "benchmark; needs git"]
    fn studio_call_overhead() {
        use hangar_control::StudioTool;
        let (_dir, hub) = hub();
        let game = folder(&hub, 0);
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&game).args(args).output().unwrap();
        git(&["init", "-q"]);
        for n in 0..300 {
            std::fs::write(game.join(format!("Module{n}.luau")), "return {}\n".repeat(50)).unwrap();
        }
        git(&["add", "."]);
        git(&["-c", "user.name=bench", "-c", "user.email=bench@example.com", "commit", "-qm", "files"]);
        std::fs::write(game.join("Module1.luau"), "return 1\n").unwrap();
        let session = register(&hub, &game).unwrap().session;
        let target = TargetId::lane("MyGame-Lobby", "bench");
        let lane = SessionLane { place: "Lobby".into(), number: 1, folder: game.clone(), target, bridge: None };
        hub.lock().sessions.get_mut(&session).unwrap().lanes.insert(None, lane);
        let call =
            || StudioCall { tool: StudioTool::Inspect, args: json!({"path": "Workspace"}), context: LuauContext::Edit };
        let mut samples: Vec<Duration> = (0..50)
            .map(|_| {
                let started = Instant::now();
                let _ = hub.studio(session, call());
                started.elapsed()
            })
            .collect();
        samples.sort();
        println!("hub per Studio call: p50 {:?}, p90 {:?}, max {:?}", samples[25], samples[45], samples[49]);
    }

    #[test]
    fn a_lane_is_the_place_folder_in_the_working_copy() {
        let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let (game, copy) = (root.join("Games").join("MyGame"), root.join("Work").join("MyGame-fix"));
        assert_eq!(
            lane_folder(&game, &game.join("places").join("Lobby"), &copy),
            Some(copy.join("places").join("Lobby"))
        );
        assert_eq!(lane_folder(&game, &game, &copy), Some(copy.clone()));
        assert_eq!(lane_folder(&game, &root.join("Elsewhere").join("Lobby"), &copy), None);
        let shouted = root.join("work").join("mygame-fix");
        assert_eq!(lane_key(&copy), lane_key(&shouted), "one lane per working copy");
    }

    #[test]
    fn a_session_outside_every_game_records_under_the_game_of_the_lane_used() {
        let (dir, hub) = hub();
        let outside = register(&hub, dir.path()).unwrap().session;
        let (game, lobby) = {
            let state = hub.lock();
            let w = &state.account.workspaces[0];
            (w.id, TargetId::place(&place_key(w.id, &w.places[0].name)))
        };
        let lane = |place: &str, target: TargetId| SessionLane {
            place: place.into(),
            number: 0,
            folder: dir.path().into(),
            target,
            bridge: Some(1),
        };
        // Its own lane is a baseplate's, of no game; an owner's is in the game, which it joins.
        if let Some(s) = hub.lock().sessions.get_mut(&outside) {
            s.lanes.insert(None, lane("Baseplate", TargetId::place(&format!("{STUDIO_KEY}Baseplate.rbxlx"))));
            s.lanes.insert(Some("scout".into()), lane("Lobby", lobby));
        }
        hub.settle_game(outside);
        assert_eq!(hub.lock().sessions[&outside].joined, Some(game));
        let recorded = || {
            let state = hub.lock();
            let agent = state.sessions[&outside].agent().unwrap();
            let (w, a) = find(&state.account, game, agent).unwrap();
            state.account.workspaces[w].agents[a].events.len()
        };
        let ran = |code: &str| EventKind::RanLuau { code: code.into(), error: None };
        let before = recorded();
        hub.record(outside, ran("print(1)"));
        assert_eq!(recorded(), before, "the baseplate is in no game");
        hangar_control::with_owner(Some("Scout".into()), || hub.record(outside, ran("print(2)")));
        assert_eq!(recorded(), before + 1, "the owner's Studio is the game's");
    }

    #[test]
    fn naming_a_game_keeps_each_callers_preview_with_its_lane() {
        let (dir, hub) = hub();
        let session = register(&hub, dir.path()).unwrap().session;
        let owner = Some("scout".to_string());
        let lane = SessionLane {
            place: "Lobby.rbxl".into(),
            number: 0,
            folder: dir.path().into(),
            target: TargetId::place("studio:Lobby.rbxl"),
            bridge: Some(7),
        };
        {
            let mut state = hub.lock();
            let s = state.sessions.get_mut(&session).unwrap();
            s.lanes.insert(owner.clone(), lane.clone());
            // Exercise the same per-owner map without opening or claiming a real Studio.
            s.previews.insert(owner.clone(), Preview::Opening("Lobby.rbxl".into()));
        }
        let named = register_as(&hub, dir.path(), session, Some("MyGame")).unwrap();
        let state = hub.lock();
        let s = &state.sessions[&named.session];
        assert!(s.has_lane(&owner, &lane));
        assert!(matches!(s.previews.get(&owner), Some(Preview::Opening(file)) if file == "Lobby.rbxl"));
        assert!(!s.previews.contains_key(&None));
    }

    #[test]
    fn closing_a_shared_or_manually_picked_studio_reports_that_it_stays_open() {
        let (dir, hub) = hub();
        let session = register(&hub, dir.path()).unwrap().session;
        let lane = SessionLane {
            place: "Lobby.rbxl".into(),
            number: 0,
            folder: dir.path().into(),
            target: TargetId::place("studio:Lobby.rbxl"),
            bridge: Some(7),
        };
        let other = Some("scout".into());
        {
            let mut state = hub.lock();
            let s = state.sessions.get_mut(&session).unwrap();
            s.lanes.insert(None, lane.clone());
            s.lanes.insert(other.clone(), lane);
        }
        let close = |owner| hub.close_lane(session, owner, true).unwrap().unwrap().saved.unwrap();
        assert!(close(&None).contains("Another agent"));
        assert!(close(&other).contains("stays open"));
        assert!(hub.close_lane(session, &other, false).unwrap().is_none());
    }

    #[test]
    fn a_picked_studio_that_went_away_is_an_error_not_another_studio() {
        let (_dir, hub) = hub();
        let game = folder(&hub, 0);
        let session = register(&hub, &game).unwrap().session;
        let lane = SessionLane {
            place: "Lobby".into(),
            number: 0,
            folder: game,
            target: TargetId::place(&format!("{STUDIO_KEY}123456")),
            bridge: Some(7),
        };
        hub.lock().sessions.get_mut(&session).unwrap().lanes.insert(None, lane);
        let Err(error) = hub.lane_of(session) else { panic!("worked in another Studio") };
        assert!(error.message.starts_with("Studio 7, which you picked"), "{}", error.message);
        assert!(hub.lock().sessions[&session].lanes.is_empty());
    }

    #[test]
    fn a_place_built_from_its_files_names_the_open_studios_of_no_game() {
        let (_dir, hub) = hub();
        let mut state = hub.lock();
        let place = &mut state.account.workspaces[0].places[0];
        place.ids = PlaceIds::default();
        let studio = |bridge, place_id, name: &str, syncs: Option<&str>| OpenStudio {
            bridge,
            place_id,
            universe_id: if place_id == 0 { 0 } else { 654321 },
            name: name.into(),
            syncs: syncs.map(Into::into),
        };
        let studios = [
            studio(1, 123456, "Arena", None),
            studio(2, 234567, "", Some("studio:234567")),
            studio(3, 345678, "Shop", Some("1_Shop")),
            studio(4, 0, "Draft.rbxl", None),
        ];
        let note = built_note(place, &studios);
        let open = "Arena, place 123456 in experience 654321 (Studio 1); place 234567 in experience 654321 (Studio 2).";
        assert!(note.contains(open), "{note}");
        assert!(!note.contains("Shop") && !note.contains("Draft"), "a game's place and a place file: {note}");
        place.ids.live = Some(123456);
        assert!(built_note(place, &studios).contains("no universe for its place ID"));
    }

    #[test]
    fn a_lane_that_fails_to_open_leaves_nothing_behind() {
        let (_dir, hub) = hub();
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let (name, project) = {
            let place = &hub.lock().account.workspaces[0].places[0];
            (place.name.clone(), place.folder.join("default.project.json"))
        };
        // Without its project the lane is never added, before any Studio could open.
        std::fs::remove_file(project).unwrap();
        let open =
            LaneCall::Open { place: Some(name), hidden: Some(true), keep_cursor: None, separate: true, studio: None };
        assert!(hub.lane(session, open).is_err());
        let state = hub.lock();
        let s = &state.sessions[&session];
        assert!(s.lanes.is_empty());
        let (w, a) = find(&state.account, s.workspace.unwrap(), s.agent().unwrap()).unwrap();
        assert_eq!(state.account.workspaces[w].agents[a].lane, 0);
        assert!(hub.engine.targets().iter().all(|t| t.lane.is_none()), "no lane sync is left");
    }

    #[test]
    fn a_places_window_commands_run_in_the_order_given() {
        let (_dir, hub) = hub();
        let (ran, done) = (Arc::new(Mutex::new(Vec::new())), std::sync::mpsc::channel());
        for n in 0..20u64 {
            let (ran, done) = (Arc::clone(&ran), done.0.clone());
            hub.in_order("1:Lobby".into(), move |_| {
                std::thread::sleep(Duration::from_millis(n % 3));
                ran.lock().unwrap().push(n);
                let _ = done.send(());
            });
        }
        for _ in 0..20 {
            done.1.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert_eq!(*ran.lock().unwrap(), (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn a_session_outside_every_game_names_one_and_works_from_its_folder() {
        let (dir, hub) = hub();
        let (game, my_game) = (folder(&hub, 0), hub.lock().account.workspaces[0].id);
        let (place, project) = {
            let place = &hub.lock().account.workspaces[0].places[0];
            (place.name.clone(), place.folder.join("default.project.json"))
        };
        let outside = register(&hub, dir.path()).unwrap().session;
        assert!(register_as(&hub, dir.path(), outside, Some("Nope")).unwrap_err().message.starts_with("No game named"));

        // Named in any case, it works in MyGame as if from its folder.
        let named = register_as(&hub, dir.path(), outside, Some("mygame")).unwrap();
        assert!(!named.no_game && named.workspace == "MyGame");
        assert_eq!(named.folder, Some(normalize(&game)));
        assert!(named.places.iter().all(|p| p.folder.starts_with(normalize(&game))));
        let copy = hub.lock().sessions[&named.session].copy.clone();
        assert_eq!(copy, normalize(&game));
        // The files it names are in the game folder, relative ones too, and its entry's diff sheet
        // reads its changes there.
        {
            let state = hub.lock();
            let s = &state.sessions[&named.session];
            assert_eq!(s.folder(), normalize(&game));
            let (w, a) = find(&state.account, my_game, s.agent().unwrap()).unwrap();
            assert_eq!(state.account.workspaces[w].agents[a].cwd, Some(normalize(&game)));
        }
        std::fs::create_dir_all(game.join("Shop")).unwrap();
        let add = |folder: &str| -> PlaceChange {
            serde_json::from_value(json!({"action": "add", "name": "Shop", "folder": folder})).unwrap()
        };
        assert!(matches!(hub.place_change(named.session, add("Shop")), Ok(ActionReply::Pending { .. })));
        let error = hub.place_change(named.session, add("../Elsewhere")).unwrap_err();
        assert!(error.message.contains("inside your working directory"), "{}", error.message);
        hub.task(named.session, task(Some("Fix the door"), None)).unwrap();
        // Its lane is the game's, as for an agent in the game folder; without the place's project
        // it fails the same way, before any Studio could open.
        std::fs::remove_file(project).unwrap();
        let open = || LaneCall::Open {
            place: Some(place.clone()),
            hidden: Some(true),
            keep_cursor: None,
            separate: true,
            studio: None,
        };
        let inside = register(&hub, &game).unwrap().session;
        let expected = hub.lane(inside, open()).unwrap_err().message;
        assert_eq!(hub.lane(named.session, open()).unwrap_err().message, expected);
        // Without place, a game of several places names them; a game of one opens it.
        let unnamed =
            || LaneCall::Open { place: None, hidden: Some(true), keep_cursor: None, separate: true, studio: None };
        let error = hub.lane(named.session, unnamed()).unwrap_err().message;
        assert!(error.starts_with("Pass place, one of ") && error.contains(&place), "{error}");
        let others = hub.lock().account.workspaces[0].places.split_off(1);
        assert_eq!(hub.lane(named.session, unnamed()).unwrap_err().message, expected);
        hub.lock().account.workspaces[0].places.extend(others);

        // An agent in a game folder that names another game stays where its files are.
        let error = register_as(&hub, &game, inside, Some("Obby Rush")).unwrap_err();
        assert!(error.message.starts_with("You work in MyGame's folder"), "{}", error.message);
        assert_eq!(hub.lock().sessions[&inside].workspace, Some(my_game));

        // Naming another game switches, once no lane of this one is open.
        let lane = SessionLane {
            place: place.clone(),
            number: 0,
            folder: game.clone(),
            target: TargetId::place(&place_key(my_game, &place)),
            bridge: None,
        };
        hub.lock().sessions.get_mut(&named.session).unwrap().lanes.insert(None, lane);
        let error = register_as(&hub, dir.path(), named.session, Some("Obby Rush")).unwrap_err();
        assert!(error.message.contains("lane 0 open in MyGame"), "{}", error.message);
        hub.lock().sessions.get_mut(&named.session).unwrap().lanes.clear();
        let obby = register_as(&hub, dir.path(), named.session, Some("Obby Rush")).unwrap();
        assert_eq!((obby.workspace.as_str(), obby.folder), ("Obby Rush", Some(normalize(&folder(&hub, 1)))));
    }

    #[test]
    fn a_session_outside_every_game_that_names_a_game_as_its_place_is_told_to_name_the_game() {
        let (dir, hub) = hub();
        let outside = register(&hub, dir.path()).unwrap().session;
        let open = |place: &str| LaneCall::Open {
            place: Some(place.into()),
            hidden: None,
            keep_cursor: None,
            separate: false,
            studio: None,
        };
        let error = hub.lane(outside, open("mygame")).unwrap_err().message;
        assert!(error.ends_with("MyGame is a game in Hangar: pass game MyGame to work in it."), "{error}");
        let error = hub.lane(outside, open("Arena")).unwrap_err().message;
        assert!(error.ends_with("Arena is a place of MyGame in Hangar: pass game MyGame to work in it."), "{error}");
        let error = hub.lane(outside, open("Nowhere")).unwrap_err().message;
        assert!(!error.contains("is a game in Hangar") && !error.contains("pass game"), "{error}");
    }

    #[test]
    fn with_one_game_a_session_outside_every_game_gets_it_when_a_call_needs_one() {
        let (dir, hub) = hub();
        hub.lock().account.workspaces.truncate(1);
        let outside = register(&hub, dir.path()).unwrap();
        assert!(outside.no_game, "Studio tools need no game");
        // A call that needs one sends HangarMCP to register again, which lands in the only game.
        let error = hub.task(outside.session, task(Some("Fix the door"), None)).unwrap_err();
        assert_eq!(error.status, ControlError::UNKNOWN_SESSION, "{}", error.message);
        let again = register_as(&hub, dir.path(), outside.session, None).unwrap();
        assert_eq!((again.workspace.as_str(), again.folder), ("MyGame", Some(normalize(&folder(&hub, 0)))));
        hub.task(again.session, task(Some("Fix the door"), None)).unwrap();
    }
}

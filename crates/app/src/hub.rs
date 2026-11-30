//! The host's state and everything that changes it: the account and its store, the settings the
//! host acts on, agent sessions over MCP, approvals agents wait on, and the places engine. The
//! window changes it with one `Command` each (`Hub::command`), HangarMCP through the
//! `control::Handler` methods, and the engine through its events. Every change saves through
//! `Store` and calls `changed`, after which the host sends the window a fresh `snapshot`.
//!
//! Locking: the engine never calls back while it holds its own lock, so the hub may call its
//! non-blocking reads (`status`, `output`) under the hub lock. Anything that can emit an event or
//! block (adding targets, serving, Studio) runs with the hub lock released.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use hangar_cloud::{ApiKey, Reach, secrets};
use hangar_control::{
    ActionReply, ActionRequest, ApprovalId, AssetType, ClaimTask, ClientInfo, CloudCall, ControlError, EndReason,
    EndSession, GetSkill, Handler, Lane, LaneCall, ListPlaces, ListSkills, ListTasks, LuauContext, LuauResult,
    Notifier, Output, PlaceInfo, Playtest, PlaytestStatus, ProxyCall, QueuedTask, ReadOutput, Register, Registered,
    RunLuau, SessionId, Skill as SkillReply, SkillSummary, StartTask, StudioMcp, SyncCall, SyncReply, TargetSync, Task,
    TaskId, VersionType,
};
use hangar_core::{
    Account, Agent, AgentId, Applied, ApprovalState, BridgeStatus, Command, Decision, Env, Event, EventKind, Finish,
    IdleClose, LaneStudio, Level, OutputLine, Phase, Settings, Snapshot, Store, Studio, StudioTools, SyncStatus,
    Unanswered, WorkspaceId, pick_key, skills,
};
use hangar_places::{Engine, Event as EngineEvent, StudioState, TargetId, install, lanes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Output lines kept per agent for the window's Output panel.
const OUTPUT_KEPT: usize = 500;
/// The first bridge version that runs multiplayer playtests.
const MULTIPLAYER_BRIDGE: u32 = 3;
/// What an agent or the window hears when a Studio cannot reach Hangar for want of the bridge.
const NO_BRIDGE: &str =
    "Hangar's Studio bridge is not installed, so Studio cannot reach Hangar. Install it in Settings > Agents.";

pub struct Hub {
    state: Mutex<State>,
    store: Store,
    engine: Arc<Engine>,
    /// The data folder the engine and the bridge install keep their files in.
    data: PathBuf,
    notifier: Notifier,
    cloud: hangar_cloud::Client,
    /// Tells the host the state changed; it sends the window a snapshot.
    changed: Box<dyn Fn() + Send + Sync>,
    me: Weak<Hub>,
}

struct State {
    account: Account,
    settings: Settings,
    sessions: HashMap<SessionId, Session>,
    /// Approvals agents wait on, by the id the agent was given.
    approvals: HashMap<ApprovalId, Asked>,
    next_approval: u64,
    /// The last thing that went wrong, shown on the Places and Studio pages.
    notice: Option<String>,
    bridge: BridgeStatus,
}

/// One HangarMCP process: an agent's MCP client working in `cwd`.
struct Session {
    workspace: WorkspaceId,
    cwd: PathBuf,
    client: ClientInfo,
    /// The agent the session works as, once it claimed or started a task.
    agent: Option<AgentId>,
    lane: Option<SessionLane>,
    /// Ended by the agent, the user, or its process going away: every further call is refused.
    ended: bool,
}

/// The lane a session opened: the place's folder inside its working copy, as an engine target.
/// Sessions with the same working copy share it.
#[derive(Clone, PartialEq)]
struct SessionLane {
    place: String,
    number: u8,
    folder: PathBuf,
    target: TargetId,
}

/// A cloud call waiting on the user.
struct Asked {
    session: SessionId,
    workspace: WorkspaceId,
    agent: AgentId,
    event: usize,
    env: Env,
    call: CloudCall,
    at: Instant,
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
    pub expired: bool,
}

/// An approval waiting on the user, for the tray and notifications.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Waiting {
    pub workspace: WorkspaceId,
    pub agent: AgentId,
    pub event: usize,
    pub text: String,
}

fn refused(message: impl Into<String>) -> ControlError {
    ControlError::bad(message)
}

impl Hub {
    /// The hub over `account`, saved in `store`, with its engine keeping files in `engine_dir`.
    pub fn new(
        store: Store,
        account: Account,
        settings: Settings,
        engine_dir: PathBuf,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Hub> {
        Arc::new_cyclic(|me: &Weak<Hub>| {
            let events = me.clone();
            let bridge = bridge_status(&engine_dir);
            let engine = Engine::new(engine_dir.clone(), move |event| {
                if let Some(hub) = events.upgrade() {
                    hub.on_engine(event);
                }
            });
            let state = State {
                account,
                settings,
                sessions: HashMap::new(),
                approvals: HashMap::new(),
                next_approval: 0,
                notice: None,
                bridge,
            };
            Hub {
                state: Mutex::new(state),
                store,
                engine,
                data: engine_dir,
                notifier: Notifier::default(),
                cloud: hangar_cloud::Client::new(),
                changed: Box::new(changed),
                me: me.clone(),
            }
        })
    }

    /// The saved account, or the demo on the first launch. Agents left working by a host that
    /// stopped have no session any more, so they end as disconnected.
    pub fn load(store: &Store) -> std::io::Result<Account> {
        let now = SystemTime::now();
        let Some(mut account) = store.load().unwrap_or(None) else { return store.load_or_seed(now) };
        for workspace in &mut account.workspaces {
            for agent in workspace.agents.iter_mut().filter(|a| a.live()) {
                agent.finish(Finish::Disconnected, None, now);
                store.save_agent(workspace.id, agent)?;
            }
        }
        Ok(account)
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
            eprintln!("Could not save the account: {error}");
        }
    }

    fn save_agent(&self, state: &State, workspace: WorkspaceId, agent: AgentId) {
        if let Some((w, a)) = find(&state.account, workspace, agent) {
            let workspace = &state.account.workspaces[w];
            if let Err(error) = self.store.save_agent(workspace.id, &workspace.agents[a]) {
                eprintln!("Could not save agent {}: {error}", agent.0);
            }
        }
    }

    /// Appends the agent's last event to its file.
    fn append_last(&self, state: &State, workspace: WorkspaceId, agent: AgentId) {
        if let Some((w, a)) = find(&state.account, workspace, agent)
            && let Some(event) = state.account.workspaces[w].agents[a].events.last()
            && let Err(error) = self.store.append_event(agent, event)
        {
            eprintln!("Could not save agent {}: {error}", agent.0);
        }
    }

    fn push_event(&self, state: &mut State, workspace: WorkspaceId, agent: AgentId, kind: EventKind) {
        if let Some((w, a)) = find(&state.account, workspace, agent) {
            state.account.workspaces[w].agents[a].events.push(Event { at: SystemTime::now(), kind });
            self.append_last(state, workspace, agent);
        }
    }

    // ------------------------------------------------------------- the window

    /// The window's state: the account with runtime state, lane Studios, and the last notice.
    pub fn snapshot(&self) -> Value {
        let mut state = self.lock();
        let state = &mut *state;
        for workspace in &mut state.account.workspaces {
            let id = workspace.id;
            for place in &mut workspace.places {
                place.sync = sync_status(self.engine.status(&TargetId::place(&place_key(id, &place.name))));
            }
        }
        let mut studios: Vec<LaneStudio> = Vec::new();
        for session in state.sessions.values().filter(|s| !s.ended) {
            let Some(lane) = &session.lane else { continue };
            let status = self.engine.status(&lane.target);
            let open = status.as_ref().map(|s| studio(s.studio)).filter(|s| *s != Studio::Closed);
            let known = studios
                .iter()
                .any(|s| s.workspace == session.workspace && s.place == lane.place && s.lane == lane.number);
            if let Some(studio) = open.filter(|_| !known) {
                studios.push(LaneStudio {
                    workspace: session.workspace,
                    place: lane.place.clone(),
                    lane: lane.number,
                    folder: lane.folder.clone(),
                    studio,
                    sync: sync_status(status),
                });
            }
        }
        Snapshot::encode(&state.account, &studios, state.notice.as_deref(), &state.bridge)
    }

    /// Reads the bridge plugin and the tools its install needs again, such as when a window opens.
    pub fn refresh_bridge(&self) {
        let fresh = bridge_status(&self.data);
        let mut state = self.lock();
        state.bridge = BridgeStatus { installing: state.bridge.installing, last: state.bridge.last.take(), ..fresh };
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
            let Some(hub) = hub else { return };
            let result = install::install_bridge(&install::plugins_dir(), &hub.data);
            let fresh = bridge_status(&hub.data);
            hub.lock().bridge = BridgeStatus { last: Some(result), ..fresh };
            (hub.changed)();
        });
    }

    /// Why a Studio Hangar opens could not reach it, when the bridge plugin is missing.
    fn bridge_missing() -> Option<&'static str> {
        let installed = install::plugins_dir().join(install::BRIDGE_PLUGIN).is_file();
        (!installed).then_some(NO_BRIDGE)
    }

    /// Approvals waiting on the user, across workspaces.
    pub fn waiting(&self) -> Vec<Waiting> {
        let state = self.lock();
        let mut waiting = Vec::new();
        for workspace in &state.account.workspaces {
            for (a, event) in workspace.pending() {
                let agent = &workspace.agents[a];
                let EventKind::Approval(approval) = &agent.events[event].kind else { continue };
                let env = approval.env.label().to_lowercase();
                let text = format!("{} wants to {} {} on {env}", agent.title, verb(approval.action), approval.target);
                waiting.push(Waiting { workspace: workspace.id, agent: agent.id, event, text });
            }
        }
        waiting
    }

    /// Whether Windows notifications for approvals are on.
    pub fn notify_approvals(&self) -> bool {
        self.lock().settings.notify.approvals
    }

    /// What Roblox says about a pasted secret. Blocks.
    pub fn check_key(&self, secret: String) -> Result<KeyCheck, String> {
        let info = self.cloud.introspect(&ApiKey::new(secret)).map_err(|error| error.to_string())?;
        Ok(KeyCheck {
            name: info.name.clone(),
            user: info.authorized_user_id,
            expires: info.expires_at(),
            reach: match info.reach() {
                Reach::All => None,
                Reach::Universes(universes) => Some(universes.into_iter().collect()),
            },
            scopes: info
                .scopes
                .iter()
                .map(|s| hangar_core::Scope { name: s.name.clone(), operations: s.operations.clone() })
                .collect(),
            expired: info.expired,
        })
    }

    /// Applies a command from the window, saves what it changed, and makes its side effects.
    pub fn command(&self, command: Command) {
        let now = SystemTime::now();
        match &command {
            // The secret goes to Credential Manager first, so a key is never listed without one.
            Command::SaveKey { key, secret: Some(secret) } => {
                if let Err(error) = secrets::store(&key.id, &ApiKey::new(secret.clone())) {
                    self.notice(format!("Could not save the key in Credential Manager: {error}"));
                    return;
                }
            }
            Command::RemoveKey { key } => {
                if let Err(error) = secrets::delete(key) {
                    eprintln!("Could not remove the key from Credential Manager: {error}");
                }
            }
            Command::ResetDemo => return self.reset(now),
            Command::InstallBridge => return self.install_bridge(),
            Command::Settings(settings) => return self.set_settings(settings.clone()),
            Command::Sync { workspace, place, on } => {
                let (hub, workspace, place, on) = (self.me.upgrade(), *workspace, *place, *on);
                std::thread::spawn(move || hub.map(|hub| hub.sync(workspace, place, on)));
                return;
            }
            Command::Studio { workspace, place, lane, studio } => {
                let (hub, workspace, place, lane, studio) =
                    (self.me.upgrade(), *workspace, place.clone(), *lane, *studio);
                std::thread::spawn(move || hub.map(|hub| hub.lane_studio(workspace, &place, lane, studio)));
                return;
            }
            _ => {}
        }
        let mut close: Vec<TargetId> = Vec::new();
        let mut forget: Option<String> = None;
        let mut edited: Option<(WorkspaceId, String, (u64, PathBuf))> = None;
        {
            let mut state = self.lock();
            if let Command::RemovePlace { workspace, place } = &command {
                let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                forget = w.and_then(|w| w.places.get(*place)).map(|p| place_key(*workspace, &p.name));
            }
            if let Command::EditPlace { workspace, place, .. } = &command {
                let w = state.account.workspaces.iter().find(|w| w.id == *workspace);
                let p = w.and_then(|w| w.places.get(*place));
                edited = p.map(|p| (*workspace, p.name.clone(), (p.place_id, p.folder.clone())));
            }
            let applied = command.apply(&mut state.account, now);
            match &applied {
                Applied::Nothing => {}
                Applied::Account => self.save(&state),
                Applied::Agent(workspace, agent) => {
                    self.save(&state);
                    self.save_agent(&state, *workspace, *agent);
                }
                Applied::Removed(agents) => {
                    for agent in agents {
                        if let Err(error) = self.store.remove_agent(*agent) {
                            eprintln!("Could not remove agent {}: {error}", agent.0);
                        }
                    }
                    self.save(&state);
                }
            }
            match (&command, &applied) {
                (_, Applied::Nothing) => {}
                (Command::EndSession { agent, .. }, _) => {
                    close = end_sessions(&mut state, |s| s.agent == Some(*agent));
                    self.notifier.notify();
                }
                (Command::Decide { .. }, _) => self.notifier.notify(),
                (Command::RemoveWorkspace { workspace }, _) => {
                    close = end_sessions(&mut state, |s| s.workspace == *workspace);
                    self.notifier.notify();
                }
                _ => {}
            }
        }
        self.close_lanes(close);
        if let Some(key) = forget {
            let hub = self.me.upgrade();
            std::thread::spawn(move || hub.map(|hub| hub.engine.remove_place(&key)));
        }
        if let Some((workspace, name, before)) = edited {
            let hub = self.me.upgrade();
            std::thread::spawn(move || hub.map(|hub| hub.place_edited(workspace, &name, before)));
        }
        (self.changed)();
    }

    fn notice(&self, message: String) {
        eprintln!("{message}");
        self.lock().notice = Some(message);
        (self.changed)();
    }

    fn set_settings(&self, settings: Settings) {
        let minutes = idle_minutes(settings.idle_close);
        let lanes: Vec<TargetId> = {
            let mut state = self.lock();
            state.settings = settings;
            state.sessions.values().filter_map(|s| Some(s.lane.as_ref()?.target.clone())).collect()
        };
        for lane in lanes {
            let _ = self.engine.set_idle_close(&lane, minutes);
        }
    }

    /// Starts or stops a place's sync from its own folder, in its mode.
    fn sync(&self, workspace: WorkspaceId, place: usize, on: bool) {
        let found = {
            let mut state = self.lock();
            state.notice = None;
            let w = state.account.workspaces.iter().find(|w| w.id == workspace);
            w.and_then(|w| {
                let place = w.places.get(place)?;
                let published = w.experience(Env::Live).map(|e| (place.place_id, e.universe_id));
                Some((place_key(workspace, &place.name), place.folder.clone(), published, place.mode.clone()))
            })
        };
        let Some((key, folder, published, mode)) = found else { return };
        let id = TargetId::place(&key);
        let result = match on {
            false => {
                self.engine.stop(&id);
                Ok(())
            }
            true if self.engine.status(&id).is_none() => {
                self.engine.add_place(&key, &folder, published, mode).and_then(|_| self.engine.serve(&id).map(|_| ()))
            }
            true => self.engine.serve(&id).map(|_| ()),
        };
        match result {
            Ok(()) => (self.changed)(),
            Err(error) => self.notice(error),
        }
    }

    /// Follows an edited place: a new folder or place ID re-adds its engine target (syncing again if
    /// it was), and a new mode switches it and its lanes.
    fn place_edited(&self, workspace: WorkspaceId, name: &str, (place_id, folder): (u64, PathBuf)) {
        let found = {
            let state = self.lock();
            let w = state.account.workspaces.iter().find(|w| w.id == workspace);
            w.and_then(|w| {
                let place = w.places.iter().find(|p| p.name == name)?;
                let published = w.experience(Env::Live).map(|e| (place.place_id, e.universe_id));
                let lanes: Vec<TargetId> = state
                    .sessions
                    .values()
                    .filter(|s| !s.ended && s.workspace == workspace)
                    .filter_map(|s| s.lane.as_ref().filter(|l| l.place == name).map(|l| l.target.clone()))
                    .collect();
                Some((place.place_id, place.folder.clone(), place.mode.clone(), published, lanes))
            })
        };
        let Some((new_id, new_folder, mode, published, lanes)) = found else { return };
        let (key, mut errors) = (place_key(workspace, name), Vec::new());
        let id = TargetId::place(&key);
        if let Some(status) = self.engine.status(&id) {
            let result = if new_id != place_id || new_folder != folder {
                let running = status.sync.state != hangar_core::SyncState::Off;
                self.engine.remove_place(&key).and_then(|()| match running {
                    true => self
                        .engine
                        .add_place(&key, &new_folder, published, mode.clone())
                        .and_then(|_| self.engine.serve(&id).map(drop)),
                    false => Ok(()),
                })
            } else {
                self.engine.set_mode(&id, mode.clone())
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

    /// Shows, hides or closes a lane's Studio from the window; showing a closed one opens it.
    fn lane_studio(&self, workspace: WorkspaceId, place: &str, lane: u8, studio: Studio) {
        let target = {
            let mut state = self.lock();
            state.notice = None;
            state.sessions.values().filter(|s| s.workspace == workspace).find_map(|s| {
                s.lane.as_ref().filter(|l| l.place == place && l.number == lane).map(|l| l.target.clone())
            })
        };
        let Some(target) = target else { return };
        let open = self.engine.status(&target).is_some_and(|s| s.studio != StudioState::Closed);
        let result = match studio {
            Studio::Closed => self.engine.close_studio(&target),
            Studio::Shown if !open => match Self::bridge_missing() {
                Some(missing) => Err(missing.to_string()),
                None => self.engine.open_studio(&target, false).map(|_| ()),
            },
            Studio::Shown => self.engine.set_hidden(&target, false),
            Studio::Hidden => self.engine.set_hidden(&target, true),
        };
        if let Err(error) = result {
            self.notice(error);
        }
    }

    /// About's Reset demo data: every key's secret goes, every session ends, and the demo returns.
    fn reset(&self, now: SystemTime) {
        let close = {
            let mut state = self.lock();
            for key in &state.account.keys {
                if let Err(error) = secrets::delete(&key.id) {
                    eprintln!("Could not remove a key from Credential Manager: {error}");
                }
            }
            match self.store.reset(now) {
                Ok(account) => state.account = account,
                Err(error) => eprintln!("Could not reset the demo data: {error}"),
            }
            state.approvals.clear();
            state.notice = None;
            end_sessions(&mut state, |_| true)
        };
        self.notifier.notify();
        self.close_lanes(close);
        (self.changed)();
    }

    /// Removes the lanes no live session uses any more, off this thread: closes their Studios and
    /// stops their servers. Their files stay.
    fn close_lanes(&self, lanes: Vec<TargetId>) {
        let unused: Vec<TargetId> = {
            let state = self.lock();
            let used = |lane: &TargetId| {
                state.sessions.values().any(|s| !s.ended && s.lane.as_ref().is_some_and(|l| &l.target == lane))
            };
            lanes.into_iter().filter(|lane| !used(lane)).collect()
        };
        if unused.is_empty() {
            return;
        }
        let hub = self.me.upgrade();
        std::thread::spawn(move || {
            let Some(hub) = hub else { return };
            for lane in unused {
                if let Some(name) = &lane.lane {
                    let _ = hub.engine.remove_lane(&lane.place, name);
                }
            }
        });
    }

    /// Stops every server. Studios stay open; the engine closes them on the next start.
    pub fn shutdown(&self) {
        self.engine.shutdown();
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
                let mut state = self.lock();
                for (workspace, agent) in lane_agents(&state, &target) {
                    let Some((w, a)) = find(&state.account, workspace, agent) else { continue };
                    let output = &mut state.account.workspaces[w].agents[a].output;
                    output.push(OutputLine { at: line.at, level: line.level, text: line.text.clone() });
                    if output.len() > OUTPUT_KEPT {
                        output.drain(..output.len() - OUTPUT_KEPT);
                    }
                }
                drop(state);
                (self.changed)();
            }
            EngineEvent::Notice(message) => self.notice(message),
            EngineEvent::Log { .. } => {}
        }
    }

    // ------------------------------------------------------------- sessions

    /// The live session, or why it cannot call.
    fn session(state: &State, session: SessionId) -> Result<&Session, ControlError> {
        match state.sessions.get(&session) {
            None => {
                Err(ControlError::new("Hangar restarted, so this session is gone. Restart the Hangar MCP server.", 404))
            }
            Some(s) if s.ended => Err(ControlError::new("This session has ended.", 410)),
            Some(s) => Ok(s),
        }
    }

    /// The session's workspace and agent, once it has a task.
    fn working(state: &State, session: SessionId) -> Result<(WorkspaceId, AgentId), ControlError> {
        let s = Self::session(state, session)?;
        let agent = s.agent.ok_or_else(|| refused("Take a task first: task action=claim or start."))?;
        Ok((s.workspace, agent))
    }

    /// The session's lane target, once it opened one.
    fn lane_target(&self, session: SessionId) -> Result<TargetId, ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        s.lane.as_ref().map(|l| l.target.clone()).ok_or_else(|| refused("Open a lane first: lane action=open."))
    }

    /// Records what the session changed in its working copy, as its agent's latest Changed event.
    /// A run of changes with nothing between updates one event instead of adding more.
    fn refresh_diff(&self, session: SessionId) {
        let found = {
            let state = self.lock();
            state.sessions.get(&session).filter(|s| !s.ended).and_then(|s| Some((s.cwd.clone(), s.workspace, s.agent?)))
        };
        let Some((cwd, workspace, agent)) = found else { return };
        let Ok(diff) = lanes::diff_stats(&cwd) else { return };
        let mut state = self.lock();
        let Some((w, a)) = find(&state.account, workspace, agent) else { return };
        let events = &mut state.account.workspaces[w].agents[a].events;
        let changed = EventKind::Changed { files: diff.files, added: diff.added, removed: diff.removed };
        let last = events.iter().rev().find(|e| matches!(e.kind, EventKind::Changed { .. }));
        let same = last.is_some_and(|e| same_change(&e.kind, &changed));
        let nothing = matches!(&changed, EventKind::Changed { files, .. } if files.is_empty());
        if same || (last.is_none() && nothing) {
            return;
        }
        let event = Event { at: SystemTime::now(), kind: changed };
        match events.last_mut() {
            Some(previous) if matches!(previous.kind, EventKind::Changed { .. }) => {
                *previous = event;
                self.save_agent(&state, workspace, agent);
            }
            _ => {
                events.push(event);
                self.append_last(&state, workspace, agent);
            }
        }
        drop(state);
        (self.changed)();
    }

    /// Ends a session once: its agent finishes, what it waited on is denied, and its lane's Studio
    /// closes unless another session shares the lane.
    fn end_session(&self, session: SessionId, finish: Finish, summary: Option<String>) {
        let close = {
            let mut state = self.lock();
            let Some(s) = state.sessions.get_mut(&session).filter(|s| !s.ended) else { return };
            s.ended = true;
            let (workspace, agent, lane) = (s.workspace, s.agent, s.lane.clone());
            if let Some(agent) = agent
                && let Some((w, a)) = find(&state.account, workspace, agent)
                && state.account.workspaces[w].agents[a].live()
            {
                state.account.workspaces[w].agents[a].finish(finish, summary, SystemTime::now());
                self.save_agent(&state, workspace, agent);
            }
            lane.map(|l| l.target).into_iter().collect()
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
                hub.end_session(session, Finish::Disconnected, None);
            }
        });
    }

    /// Runs an allowed cloud call with the key Hangar picks, and records how it went.
    fn run_call(
        &self,
        workspace: WorkspaceId,
        agent: AgentId,
        env: Env,
        call: &CloudCall,
    ) -> Result<Value, ControlError> {
        let target = describe(call);
        let found = {
            let state = self.lock();
            let w = state.account.workspaces.iter().find(|w| w.id == workspace);
            w.and_then(|w| {
                let universe = w.experience(env)?.universe_id;
                let key = pick_key(&state.account.keys, universe, SystemTime::now())?;
                let key = (key.id.clone(), key.user);
                let place =
                    |name: &str| w.places.iter().find(|p| p.name == name).map(|p| (p.place_id, p.folder.clone()));
                let place = match call {
                    CloudCall::Publish { place, .. } | CloudCall::ExecuteLuau { place, .. } => Some(place.as_str()),
                    _ => None,
                }
                .and_then(place);
                Some((key, universe, place))
            })
        };
        let result = match &found {
            Some(((key, user), universe, place)) => execute(&self.cloud, key, *user, *universe, place.clone(), call),
            None => Err("No key reaches the experience any more.".into()),
        };
        let mut state = self.lock();
        if result.is_ok()
            && let Some(((key, _), _, _)) = &found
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

    /// The skills the session's agent gets, read fresh from the game's repo: its task's, or the
    /// general ones before it has a task.
    fn session_skills(&self, session: SessionId) -> Result<Vec<hangar_core::Skill>, ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        let w =
            state.account.workspaces.iter().find(|w| w.id == s.workspace).ok_or_else(|| refused("The game is gone"))?;
        let all = w.folder.as_deref().map(skills::load).unwrap_or_default();
        let given = s
            .agent
            .and_then(|agent| find(&state.account, s.workspace, agent))
            .map(|(wi, a)| state.account.workspaces[wi].agents[a].skills.clone());
        Ok(all
            .into_iter()
            .filter(|skill| match &given {
                Some(names) => names.contains(&skill.name),
                None => skill.kind == hangar_core::SkillKind::General,
            })
            .collect())
    }
}

impl Handler for Hub {
    fn register(&self, call: Register) -> Result<Registered, ControlError> {
        let (session, registered) = {
            let mut state = self.lock();
            let Some(index) = workspace_for(&state.account, &call.cwd) else {
                return Err(ControlError::new(
                    format!(
                        "No game in Hangar has its folder at {}. Ask the user to set the game folder on the game's \
                         Game page in Hangar, then try again.",
                        call.cwd.display()
                    ),
                    404,
                ));
            };
            let session = SessionId(state.account.next_id());
            let w = &state.account.workspaces[index];
            let all = w.folder.as_deref().map(skills::load).unwrap_or_default();
            let registered = Registered {
                session,
                workspace: w.name.clone(),
                tasks: queued(&w.agents),
                skills: all.iter().filter(|s| s.kind == hangar_core::SkillKind::General).map(summary).collect(),
                studio_mcp: studio_mcp(w.studio_tools),
            };
            let workspace = w.id;
            state.sessions.insert(
                session,
                Session {
                    workspace,
                    cwd: call.cwd.clone(),
                    client: call.client,
                    agent: None,
                    lane: None,
                    ended: false,
                },
            );
            (session, registered)
        };
        if call.pid != 0 {
            self.watch(session, call.pid);
        }
        Ok(registered)
    }

    fn approval(&self, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError> {
        let mut state = self.lock();
        let asked = state.approvals.get(&approval).filter(|a| a.session == session);
        let asked = asked.ok_or_else(|| ControlError::new("No such approval", 404))?;
        let (workspace, agent, event, env) = (asked.workspace, asked.agent, asked.event, asked.env);
        let at = asked.at;
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| refused("The agent is gone"))?;
        let EventKind::Approval(found) = &state.account.workspaces[w].agents[a].events[event].kind else {
            return Err(refused("No such approval"));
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
            ApprovalState::Allowed | ApprovalState::AllowedForSession => {
                let asked = state.approvals.remove(&approval).expect("found above");
                drop(state);
                self.run_call(workspace, agent, env, &asked.call).map(|result| ActionReply::Done { result })
            }
            _ => {
                state.approvals.remove(&approval);
                Ok(ActionReply::Denied { reason: "The user denied it.".into() })
            }
        }
    }

    fn tasks(&self, session: SessionId, _: ListTasks) -> Result<Vec<QueuedTask>, ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        let w = state.account.workspaces.iter().find(|w| w.id == s.workspace);
        Ok(w.map(|w| queued(&w.agents)).unwrap_or_default())
    }

    fn claim_task(&self, session: SessionId, call: ClaimTask) -> Result<Task, ControlError> {
        let (workspace, agent) = {
            let mut state = self.lock();
            let s = Self::session(&state, session)?;
            if s.agent.is_some() {
                return Err(refused("This session already has a task. End it to take another."));
            }
            let (workspace, client) = (s.workspace, client_label(&s.client));
            let agent = AgentId(call.task.0);
            let Some((w, a)) = find(&state.account, workspace, agent)
                .filter(|(w, a)| state.account.workspaces[*w].agents[*a].phase == Phase::Queued)
            else {
                return Err(ControlError::new(format!("No queued task {}. See task action=list.", call.task.0), 404));
            };
            let task = &mut state.account.workspaces[w].agents[a];
            task.phase = Phase::Running;
            task.client = client;
            task.events.push(Event { at: SystemTime::now(), kind: EventKind::Started });
            state.sessions.get_mut(&session).expect("checked above").agent = Some(agent);
            self.save_agent(&state, workspace, agent);
            (workspace, agent)
        };
        (self.changed)();
        self.task(session, workspace, agent)
    }

    fn start_task(&self, session: SessionId, call: StartTask) -> Result<Task, ControlError> {
        let (workspace, agent) = {
            let mut state = self.lock();
            let s = Self::session(&state, session)?;
            if s.agent.is_some() {
                return Err(refused("This session already has a task. End it to take another."));
            }
            let (workspace, client) = (s.workspace, client_label(&s.client));
            let w = state
                .account
                .workspaces
                .iter_mut()
                .find(|w| w.id == workspace)
                .ok_or_else(|| refused("The game is gone"))?;
            let place = match call.place {
                Some(place) if w.places.iter().any(|p| p.name == place) => place,
                Some(place) => return Err(refused(format!("No place named {place}. See places."))),
                None => w.places.first().map(|p| p.name.clone()).unwrap_or_default(),
            };
            w.reload_skills();
            // The session's id is its agent's: they are one.
            let agent = AgentId(session.0);
            let now = SystemTime::now();
            let mut new = Agent::queued(agent, call.title, call.goal, place, client, w.skills_for(None), now);
            new.phase = Phase::Running;
            new.events = vec![Event { at: now, kind: EventKind::Started }];
            w.agents.push(new);
            state.sessions.get_mut(&session).expect("checked above").agent = Some(agent);
            self.save(&state);
            self.save_agent(&state, workspace, agent);
            (workspace, agent)
        };
        (self.changed)();
        self.task(session, workspace, agent)
    }

    fn request(&self, session: SessionId, call: ActionRequest) -> Result<ActionReply, ControlError> {
        self.refresh_diff(session);
        let mut state = self.lock();
        let (workspace, agent) = Self::working(&state, session)?;
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| refused("The agent is gone"))?;
        let (action, env) = (call.call.action(), call.env);
        let keys = state.account.keys.clone();
        // What the approval shows comes from the call itself, never from the agent's `target`.
        let target = describe(&call.call);
        let outcome = state.account.workspaces[w].request(a, &keys, action, env, &target, SystemTime::now());
        self.append_last(&state, workspace, agent);
        let env_name = env.label().to_lowercase();
        let reply = match outcome {
            hangar_core::Outcome::Allowed => {
                drop(state);
                (self.changed)();
                return self.run_call(workspace, agent, env, &call.call).map(|result| ActionReply::Done { result });
            }
            hangar_core::Outcome::Denied => {
                ActionReply::Denied { reason: format!("This game's rule denies {} on {env_name}.", action.label()) }
            }
            hangar_core::Outcome::NoKey => ActionReply::Denied {
                reason: format!("No key in Hangar reaches this game's {env_name} experience. Ask the user to add one."),
            },
            hangar_core::Outcome::Asked(event) => {
                state.next_approval += 1;
                let approval = ApprovalId(state.next_approval);
                let asked = Asked { session, workspace, agent, event, env, call: call.call, at: Instant::now() };
                state.approvals.insert(approval, asked);
                ActionReply::Pending { approval }
            }
        };
        drop(state);
        (self.changed)();
        Ok(reply)
    }

    fn run_luau(&self, session: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        self.refresh_diff(session);
        let target = self.lane_target(session)?;
        let context = match call.context {
            LuauContext::Edit => hangar_places::Context::Edit,
            LuauContext::Server => hangar_places::Context::Server,
        };
        let playing = self.engine.status(&target).is_some_and(|s| s.playtest.is_some());
        if context == hangar_places::Context::Server && !playing {
            return Err(refused("No playtest is running. Start one with playtest, then run Luau in its server."));
        }
        Ok(match self.engine.run_luau(&target, &call.code, context) {
            Ok(reply) => {
                let printed = reply.get("output").and_then(Value::as_array).cloned().unwrap_or_default();
                let output = printed
                    .iter()
                    .enumerate()
                    .map(|(seq, line)| hangar_control::OutputLine {
                        seq: seq as u64 + 1,
                        level: Level::Output,
                        text: line.as_str().map_or_else(|| line.to_string(), str::to_string),
                    })
                    .collect();
                let ok = reply.get("success").and_then(Value::as_bool).unwrap_or(true);
                LuauResult { ok, value: reply.get("returnValue").cloned().unwrap_or(Value::Null), output }
            }
            Err(error) => LuauResult { ok: false, value: Value::String(error), output: Vec::new() },
        })
    }

    fn playtest(&self, session: SessionId, call: Playtest) -> Result<PlaytestStatus, ControlError> {
        self.refresh_diff(session);
        let target = self.lane_target(session)?;
        let (running, players, result) = match call {
            // One player is a solo playtest in the lane's Studio; more start a local server and that
            // many clients, each a Studio of its own.
            Playtest::Start { players } => {
                let mode = match players {
                    1 => hangar_places::Playtest::Play,
                    2..=8 => hangar_places::Playtest::Multiplayer(players),
                    _ => return Err(refused("players takes 1 to 8.")),
                };
                let loaded = self.engine.status(&target).and_then(|s| s.bridge);
                if players > 1 && loaded.is_some_and(|version| version < MULTIPLAYER_BRIDGE) {
                    return Err(refused(
                        "This Studio runs an older Hangar bridge without multiplayer playtests. Update it in \
                         Settings > Agents, then close the lane and open it again.",
                    ));
                }
                (true, players, self.engine.start_playtest(&target, mode))
            }
            Playtest::Stop => {
                let players = match self.engine.status(&target).and_then(|s| s.playtest) {
                    Some(hangar_places::Playtest::Multiplayer(players)) => players,
                    Some(hangar_places::Playtest::Run) => 0,
                    _ => 1,
                };
                (false, players, self.engine.stop_playtest(&target))
            }
        };
        result.map_err(refused)?;
        let mut state = self.lock();
        if let Ok((workspace, agent)) = Self::working(&state, session) {
            let result = if running { "started" } else { "stopped" }.to_string();
            self.push_event(&mut state, workspace, agent, EventKind::Playtest { players, result });
        }
        drop(state);
        (self.changed)();
        Ok(PlaytestStatus { running, players })
    }

    fn output(&self, session: SessionId, call: ReadOutput) -> Result<Output, ControlError> {
        let target = self.lane_target(session)?;
        let limit = call.limit.unwrap_or(200).clamp(1, 500) as usize;
        let page = self.engine.output(&target, call.after.unwrap_or(0), Level::Output, limit).map_err(refused)?;
        let lines = page
            .lines
            .into_iter()
            .map(|line| hangar_control::OutputLine { seq: line.seq, level: line.level, text: line.text })
            .collect();
        Ok(Output { lines })
    }

    fn places(&self, session: SessionId, _: ListPlaces) -> Result<Vec<PlaceInfo>, ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        let w =
            state.account.workspaces.iter().find(|w| w.id == s.workspace).ok_or_else(|| refused("The game is gone"))?;
        Ok(w.places
            .iter()
            .map(|place| {
                let mut lanes: Vec<u8> = state
                    .sessions
                    .values()
                    .filter(|s| !s.ended && s.workspace == w.id)
                    .filter_map(|s| s.lane.as_ref().filter(|l| l.place == place.name).map(|l| l.number))
                    .collect();
                lanes.dedup();
                PlaceInfo {
                    name: place.name.clone(),
                    place_id: place.place_id,
                    folder: place.folder.clone(),
                    mode: place.mode.clone(),
                    sync: sync_status(self.engine.status(&TargetId::place(&place_key(w.id, &place.name)))).state,
                    lanes: lanes.len() as u8,
                }
            })
            .collect())
    }

    fn lane(&self, session: SessionId, call: LaneCall) -> Result<Option<Lane>, ControlError> {
        self.refresh_diff(session);
        let LaneCall::Open { place, hidden } = call else {
            let lane = {
                let state = self.lock();
                Self::session(&state, session)?.lane.clone()
            };
            if let Some(lane) = lane {
                self.lock().sessions.get_mut(&session).expect("checked above").lane = None;
                self.close_lanes(vec![lane.target]);
            }
            return Ok(None);
        };
        let (lane, hidden, minutes, agent, mode) = {
            let mut state = self.lock();
            let s = Self::session(&state, session)?;
            let (workspace, cwd, agent) = (s.workspace, s.cwd.clone(), s.agent);
            let w = state
                .account
                .workspaces
                .iter()
                .find(|w| w.id == workspace)
                .ok_or_else(|| refused("The game is gone"))?;
            let found = w.places.iter().find(|p| p.name == place);
            let found = found.ok_or_else(|| refused(format!("No place named {place}. See places.")))?;
            let game = w.folder.as_deref().ok_or_else(|| refused("The game has no folder set in Hangar."))?;
            let folder = lane_folder(game, &found.folder, &cwd).ok_or_else(|| {
                refused(format!("{place}'s project folder is outside the game folder, so it has no lane."))
            })?;
            let target = TargetId::lane(&place_key(workspace, &place), &lane_key(&cwd));
            // Sessions in the same working copy share a lane and its number.
            let others =
                state.sessions.iter().filter(|(id, s)| **id != session && !s.ended && s.workspace == workspace);
            let lanes: Vec<&SessionLane> =
                others.filter_map(|(_, s)| s.lane.as_ref()).filter(|l| l.place == place).collect();
            let number =
                lanes.iter().find(|l| l.target == target).map(|l| l.number).unwrap_or_else(|| {
                    (1..=u8::MAX).find(|n| !lanes.iter().any(|l| l.number == *n)).unwrap_or(u8::MAX)
                });
            let mode = found.mode.clone();
            let lane = SessionLane { place: place.clone(), number, folder, target };
            let hidden = hidden.unwrap_or(!state.settings.show_new_studios);
            let minutes = idle_minutes(state.settings.idle_close);
            state.sessions.get_mut(&session).expect("checked above").lane = Some(lane.clone());
            if let Some(agent) = agent
                && let Some((w, a)) = find(&state.account, workspace, agent)
            {
                let agent_state = &mut state.account.workspaces[w].agents[a];
                agent_state.place = place.clone();
                agent_state.lane = number;
                self.save_agent(&state, workspace, agent);
            }
            (lane, hidden, minutes, agent, mode)
        };
        let (place_name, lane_name) = (lane.target.place.clone(), lane.target.lane.clone().unwrap_or_default());
        self.engine.add_lane(&place_name, &lane_name, &lane.folder, mode).map_err(refused)?;
        if let Some(missing) = Self::bridge_missing() {
            self.notice(format!("{}: {missing}", lane.place));
            return Err(refused(missing));
        }
        let _ = self.engine.set_idle_close(&lane.target, minutes);
        (self.changed)();
        let status = self.engine.open_studio(&lane.target, hidden).map_err(refused)?;
        let _ = agent;
        Ok(Some(Lane { place: lane.place, lane: lane.number, folder: lane.folder, studio: studio(status.studio) }))
    }

    fn sync(&self, session: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
        match call {
            SyncCall::Status => {
                let (lane, places) = {
                    let state = self.lock();
                    let s = Self::session(&state, session)?;
                    let w = state.account.workspaces.iter().find(|w| w.id == s.workspace);
                    let places: Vec<(String, TargetId)> = w.map_or_else(Vec::new, |w| {
                        w.places.iter().map(|p| (p.name.clone(), TargetId::place(&place_key(w.id, &p.name)))).collect()
                    });
                    (s.lane.clone(), places)
                };
                // The session's lane, and the places that sync.
                let lane = lane.and_then(|l| {
                    self.engine.status(&l.target).map(|s| target_sync(format!("{} lane {}", l.place, l.number), s))
                });
                let places = places
                    .into_iter()
                    .filter_map(|(name, id)| self.engine.status(&id).map(|status| target_sync(name, status)))
                    .filter(|t| t.state != hangar_core::SyncState::Off);
                Ok(SyncReply::Status { targets: lane.into_iter().chain(places).collect() })
            }
            SyncCall::Build { path, place } => {
                let (folder, cwd) = {
                    let state = self.lock();
                    let s = Self::session(&state, session)?;
                    let w = state.account.workspaces.iter().find(|w| w.id == s.workspace);
                    let w = w.ok_or_else(|| refused("The game is gone"))?;
                    let name = place.or_else(|| s.lane.as_ref().map(|l| l.place.clone()));
                    let name = name.or_else(|| w.places.first().map(|p| p.name.clone()));
                    let name = name.ok_or_else(|| refused("The game has no places."))?;
                    let found = w.places.iter().find(|p| p.name == name);
                    let found = found.ok_or_else(|| refused(format!("No place named {name}. See places.")))?;
                    let game = w.folder.as_deref().ok_or_else(|| refused("The game has no folder set in Hangar."))?;
                    let folder = lane_folder(game, &found.folder, &s.cwd).ok_or_else(|| {
                        refused(format!("{name}'s project folder is outside the game folder, so it cannot be built."))
                    })?;
                    (folder, s.cwd.clone())
                };
                let out = inside(&cwd, &path)
                    .filter(|out| out.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rbxl")))
                    .ok_or_else(|| refused("path must be an .rbxl file inside your working directory."))?;
                let place = hangar_places::place_file(&folder).map_err(refused)?;
                let write = |out: &Path| {
                    std::fs::create_dir_all(out.parent().unwrap_or(out)).and_then(|()| std::fs::write(out, place))
                };
                write(&out).map_err(|e| refused(format!("Could not write {}: {e}", out.display())))?;
                Ok(SyncReply::Built { built: out })
            }
            SyncCall::Owner { id } => {
                let target = self.lane_target(session)?;
                Ok(SyncReply::Owner { file: self.engine.owner(&target, &id).map_err(refused)? })
            }
        }
    }

    fn skills(&self, session: SessionId, _: ListSkills) -> Result<Vec<SkillSummary>, ControlError> {
        Ok(self.session_skills(session)?.iter().map(summary).collect())
    }

    fn skill(&self, session: SessionId, call: GetSkill) -> Result<SkillReply, ControlError> {
        let state = self.lock();
        let s = Self::session(&state, session)?;
        let w =
            state.account.workspaces.iter().find(|w| w.id == s.workspace).ok_or_else(|| refused("The game is gone"))?;
        let all = w.folder.as_deref().map(skills::load).unwrap_or_default();
        let skill = all.into_iter().find(|skill| skill.name == call.name);
        let skill = skill.ok_or_else(|| ControlError::new(format!("No skill named {}", call.name), 404))?;
        Ok(SkillReply { name: skill.name, summary: skill.summary, body: skill.body })
    }

    fn proxy_call(&self, session: SessionId, call: ProxyCall) -> Result<(), ControlError> {
        self.refresh_diff(session);
        let mut state = self.lock();
        Self::session(&state, session)?;
        if let Ok((workspace, agent)) = Self::working(&state, session) {
            self.push_event(&mut state, workspace, agent, EventKind::StudioTool { tool: call.tool });
        }
        drop(state);
        (self.changed)();
        Ok(())
    }

    fn end(&self, session: SessionId, call: EndSession) -> Result<(), ControlError> {
        self.refresh_diff(session);
        let finish = match call.reason {
            EndReason::Done => Finish::Done,
            EndReason::Failed => Finish::Failed,
            EndReason::Disconnected => Finish::Disconnected,
        };
        self.end_session(session, finish, call.summary);
        Ok(())
    }
}

impl Hub {
    /// The session's task, with the skills index its agent gets.
    fn task(&self, session: SessionId, workspace: WorkspaceId, agent: AgentId) -> Result<Task, ControlError> {
        let skills = self.session_skills(session)?.iter().map(summary).collect();
        let state = self.lock();
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| refused("The agent is gone"))?;
        let agent = &state.account.workspaces[w].agents[a];
        Ok(Task {
            id: TaskId(agent.id.0),
            title: agent.title.clone(),
            goal: agent.goal.clone(),
            place: Some(agent.place.clone()).filter(|p| !p.is_empty()),
            role: None,
            skills,
        })
    }
}

/// Where an agent is in the account: (workspace index, agent index).
fn find(account: &Account, workspace: WorkspaceId, agent: AgentId) -> Option<(usize, usize)> {
    let w = account.workspaces.iter().position(|w| w.id == workspace)?;
    let a = account.workspaces[w].agents.iter().position(|a| a.id == agent)?;
    Some((w, a))
}

/// The bridge plugin in Studio's Plugins folder, as Settings shows it. A few file checks.
fn bridge_status(data: &Path) -> BridgeStatus {
    let plugins = install::plugins_dir();
    BridgeStatus {
        installed: plugins.join(install::BRIDGE_PLUGIN).is_file(),
        version: install::installed_bridge(&plugins, data).map(|b| b.bridge),
        bundled: install::BRIDGE_VERSION,
        installing: false,
        last: None,
    }
}

/// What the window shows of a target's sync; off for a target the engine does not have.
fn sync_status(status: Option<hangar_places::Status>) -> SyncStatus {
    status.map(|s| s.sync).unwrap_or_default()
}

/// A target's sync as an agent reads it.
fn target_sync(target: String, status: hangar_places::Status) -> TargetSync {
    let studios =
        status.studios.into_iter().map(|s| hangar_control::StudioSync { applied: s.applied, problem: s.problem });
    TargetSync {
        target,
        mode: status.mode,
        state: status.sync.state,
        port: status.sync.port,
        revision: status.sync.revision,
        studios: studios.collect(),
        errors: status.sync.errors,
        log: status.sync.log,
    }
}

/// `path`, relative to `cwd` or absolute, when it stays inside `cwd` (`..` resolved).
fn inside(cwd: &Path, path: &Path) -> Option<PathBuf> {
    let out = normalize(&normalize(cwd).join(path));
    let rest = relative(cwd, &out)?;
    let plain = rest.components().all(|c| matches!(c, Component::Normal(_)));
    (plain && !rest.as_os_str().is_empty()).then_some(out)
}

/// Ends the sessions `which` picks; answers their lanes, whose Studios may close.
fn end_sessions(state: &mut State, which: impl Fn(&Session) -> bool) -> Vec<TargetId> {
    let mut lanes = Vec::new();
    for session in state.sessions.values_mut().filter(|s| !s.ended && which(s)) {
        session.ended = true;
        lanes.extend(session.lane.as_ref().map(|l| l.target.clone()));
    }
    lanes
}

/// The live agents working in a lane.
fn lane_agents(state: &State, target: &TargetId) -> Vec<(WorkspaceId, AgentId)> {
    let sessions = state.sessions.values().filter(|s| !s.ended && s.lane.as_ref().is_some_and(|l| &l.target == target));
    sessions.filter_map(|s| Some((s.workspace, s.agent?))).collect()
}

fn queued(agents: &[Agent]) -> Vec<QueuedTask> {
    agents
        .iter()
        .filter(|a| a.phase == Phase::Queued)
        .map(|a| QueuedTask {
            id: TaskId(a.id.0),
            title: a.title.clone(),
            goal: a.goal.clone(),
            place: Some(a.place.clone()).filter(|p| !p.is_empty()),
            role: None,
        })
        .collect()
}

fn summary(skill: &hangar_core::Skill) -> SkillSummary {
    let role = match &skill.kind {
        hangar_core::SkillKind::General => None,
        hangar_core::SkillKind::Role(role) => Some(role.clone()),
    };
    SkillSummary { name: skill.name.clone(), summary: skill.summary.clone(), role }
}

/// "codex 0.40", as the agent page names the client.
fn client_label(client: &ClientInfo) -> String {
    match (client.name.trim(), client.version.trim()) {
        ("", _) => "Agent".into(),
        (name, "") => name.into(),
        (name, version) => format!("{name} {version}"),
    }
}

/// The outside Studio MCP HangarMCP runs for the game, if it uses one.
fn studio_mcp(tools: StudioTools) -> Option<StudioMcp> {
    match tools {
        StudioTools::Hangar => None,
        StudioTools::StudioMcp => {
            let roblox = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Roblox").join("mcp.bat");
            Some(StudioMcp { name: "studio".into(), program: roblox.display().to_string(), args: Vec::new() })
        }
        StudioTools::Community => Some(StudioMcp {
            name: "robloxstudio".into(),
            program: if cfg!(windows) { "npx.cmd" } else { "npx" }.into(),
            args: vec!["-y".into(), "robloxstudio-mcp@latest".into()],
        }),
    }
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

fn same_change(a: &EventKind, b: &EventKind) -> bool {
    match (a, b) {
        (
            EventKind::Changed { files: f1, added: a1, removed: r1 },
            EventKind::Changed { files: f2, added: a2, removed: r2 },
        ) => f1 == f2 && a1 == a2 && r1 == r2,
        _ => false,
    }
}

/// The engine's name for a place: workspaces may share place names.
fn place_key(workspace: WorkspaceId, place: &str) -> String {
    format!("{}:{place}", workspace.0)
}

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

/// The workspace whose game folder holds `cwd`; the deepest one when folders nest.
pub fn workspace_for(account: &Account, cwd: &Path) -> Option<usize> {
    let matching = account.workspaces.iter().enumerate().filter_map(|(index, w)| {
        let folder = w.folder.as_deref()?;
        relative(folder, cwd).map(|_| (index, normalize(folder).components().count()))
    });
    matching.max_by_key(|(_, depth)| *depth).map(|(index, _)| index)
}

/// A lane's project folder: the place's folder at the same spot in the session's working copy
/// `cwd` as it has in the game folder. None for a place outside the game folder.
pub fn lane_folder(game: &Path, place: &Path, cwd: &Path) -> Option<PathBuf> {
    relative(game, place).map(|inside| normalize(cwd).join(inside))
}

/// What an approval shows, from the call's own parameters.
fn describe(call: &CloudCall) -> String {
    let entry = |store: &str, scope: &Option<String>, entry: &str| match scope.as_deref() {
        Some(scope) if scope != "global" => format!("{store}/{scope}/{entry}"),
        _ => format!("{store}/{entry}"),
    };
    match call {
        CloudCall::ReadDatastore { datastore: None, .. } => "the list of data stores".into(),
        CloudCall::ReadDatastore { datastore: Some(store), entry: None, .. } => format!("{store} (list entries)"),
        CloudCall::ReadDatastore { datastore: Some(store), entry: Some(key), scope, .. } => entry(store, scope, key),
        CloudCall::WriteDatastore { datastore, entry: key, scope, .. } => entry(datastore, scope, key),
        CloudCall::Publish { place, version: VersionType::Saved } => format!("{place} (saved, not published)"),
        CloudCall::Publish { place, .. } => place.clone(),
        CloudCall::ExecuteLuau { place, code, .. } => {
            let first = code.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim();
            let short: String = first.chars().take(60).collect();
            let more = if short.len() < first.len() || code.trim().lines().count() > 1 { "..." } else { "" };
            format!("{place}: {short}{more}")
        }
        CloudCall::UploadAsset { file, name, asset_type, .. } => {
            let file = file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            format!("{name} ({}, {file})", format!("{asset_type:?}").to_lowercase())
        }
        CloudCall::EditProduct { product, name, description, price, for_sale } => {
            let mut changes = Vec::new();
            changes.extend(name.as_ref().map(|name| format!("name {name}")));
            changes.extend(description.as_ref().map(|_| "description".to_string()));
            changes.extend(price.map(|price| format!("price {price}")));
            changes.extend(for_sale.map(|on| if on { "for sale" } else { "off sale" }.to_string()));
            format!("product {product}: {}", changes.join(", "))
        }
    }
}

/// What an action does, in a sentence: "publish Lobby".
pub fn verb(action: hangar_core::Action) -> &'static str {
    match action {
        hangar_core::Action::ReadData => "read DataStore",
        hangar_core::Action::WriteData => "write DataStore",
        hangar_core::Action::Publish => "publish",
        hangar_core::Action::ExecuteLuau => "run Luau in",
        hangar_core::Action::Assets => "upload asset",
        hangar_core::Action::Products => "edit product",
    }
}

/// Makes the Open Cloud call with the key stored under `key`, whose Roblox user is `user`. `place`
/// is the place a publish or Luau call names, as (place id, project folder). Blocks.
fn execute(
    cloud: &hangar_cloud::Client,
    key: &str,
    user: Option<u64>,
    universe: u64,
    place: Option<(u64, PathBuf)>,
    call: &CloudCall,
) -> Result<Value, String> {
    let secret =
        secrets::load(key).map_err(|error| format!("Could not read the key from Credential Manager: {error}"))?;
    let secret = secret.ok_or("No key: its secret is missing from Credential Manager. Paste it again under Keys.")?;
    let fail = |error: hangar_cloud::Error| error.to_string();
    fn data_store<'a>(universe: u64, name: &'a str, scope: &'a Option<String>) -> hangar_cloud::Store<'a> {
        let store = hangar_cloud::Store::new(universe, name);
        match scope {
            Some(scope) => store.scope(scope),
            None => store,
        }
    }
    let store = |name, scope| data_store(universe, name, scope);
    let entry = |entry: hangar_cloud::Entry| {
        json!({"id": entry.id, "value": entry.value, "users": entry.users, "attributes": entry.attributes,
            "revision": entry.revision_id})
    };
    let place_named = |name: &str| place.clone().ok_or_else(|| format!("No place named {name}. See places."));
    match call {
        CloudCall::ReadDatastore { datastore: None, prefix, page_token, .. } => {
            let page =
                cloud.list_data_stores(&secret, universe, prefix.as_deref(), page_token.as_deref()).map_err(fail)?;
            Ok(json!({"data_stores": page.items, "next_page_token": page.next_page_token}))
        }
        CloudCall::ReadDatastore { datastore: Some(name), entry: None, scope, prefix, page_token } => {
            let page = cloud
                .list_entries(&secret, &store(name, scope), prefix.as_deref(), page_token.as_deref())
                .map_err(fail)?;
            Ok(json!({"entries": page.items, "next_page_token": page.next_page_token}))
        }
        CloudCall::ReadDatastore { datastore: Some(name), entry: Some(id), scope, .. } => {
            cloud.get_entry(&secret, &store(name, scope), id).map(entry).map_err(fail)
        }
        CloudCall::WriteDatastore { datastore, entry: id, value, scope, users, attributes } => cloud
            .set_entry(&secret, &store(datastore, scope), id, value, users, attributes.as_ref())
            .map(entry)
            .map_err(fail),
        CloudCall::Publish { place: name, version } => {
            let (place_id, folder) = place_named(name)?;
            let file = hangar_places::place_file(&folder)?;
            let version = match version {
                VersionType::Saved => hangar_cloud::VersionType::Saved,
                VersionType::Published => hangar_cloud::VersionType::Published,
            };
            let number = cloud
                .publish_place(&secret, universe, place_id, hangar_cloud::PlaceFormat::Binary, &file, version)
                .map_err(fail)?;
            Ok(json!({"version": number}))
        }
        CloudCall::ExecuteLuau { place: name, code, version, timeout_secs } => {
            let (place_id, _) = place_named(name)?;
            let timeout = timeout_secs.map(Duration::from_secs);
            let run = cloud.run_luau(&secret, universe, place_id, *version, code, timeout).map_err(fail)?;
            Ok(match run.result {
                Ok(results) => json!({"ok": true, "results": results, "logs": run.logs}),
                Err(failure) => {
                    json!({"ok": false, "error": failure.code, "message": failure.message, "logs": run.logs})
                }
            })
        }
        CloudCall::UploadAsset { file, name, description, asset_type, group } => {
            let data = std::fs::read(file).map_err(|error| format!("Could not read {}: {error}", file.display()))?;
            let extension = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let content_type = content_type(&extension).ok_or_else(|| format!("Roblox takes no .{extension} files"))?;
            let creator = asset_creator(*group, user)?;
            let asset_type = match asset_type {
                AssetType::Animation => hangar_cloud::AssetType::Animation,
                AssetType::Audio => hangar_cloud::AssetType::Audio,
                AssetType::Decal => hangar_cloud::AssetType::Decal,
                AssetType::Image => hangar_cloud::AssetType::Image,
                AssetType::Mesh => hangar_cloud::AssetType::Mesh,
                AssetType::Model => hangar_cloud::AssetType::Model,
                AssetType::Video => hangar_cloud::AssetType::Video,
            };
            let asset = hangar_cloud::NewAsset { asset_type, display_name: name, description, creator };
            let file_name = file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            let id = cloud.upload_asset(&secret, &asset, &file_name, content_type, &data).map_err(fail)?;
            Ok(json!({"asset_id": id}))
        }
        CloudCall::EditProduct { product, name, description, price, for_sale } => {
            let update = hangar_cloud::ProductUpdate {
                name: name.clone(),
                description: description.clone(),
                price_in_robux: *price,
                is_for_sale: *for_sale,
            };
            cloud.update_product(&secret, universe, *product, &update).map_err(fail)?;
            Ok(json!({"updated": product}))
        }
    }
}

/// Who owns an uploaded asset: the group asked for, else the key's own user.
fn asset_creator(group: Option<u64>, user: Option<u64>) -> Result<hangar_cloud::Creator, String> {
    match (group, user) {
        (Some(group), _) => Ok(hangar_cloud::Creator::Group(group)),
        (None, Some(user)) => Ok(hangar_cloud::Creator::User(user)),
        (None, None) => Err("Pass group, or paste this key again under Keys so Hangar learns its user.".into()),
    }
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
        "rbxm" => "model/x-rbxm",
        "mp4" => "video/mp4",
        "mov" => "video/mov",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use hangar_core::{Action, Rule};

    use super::*;

    /// A hub over the demo account, its games' folders in a temp folder; the engine runs nothing.
    fn hub() -> (tempfile::TempDir, Arc<Hub>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("data"));
        let account = store.load_or_seed(SystemTime::now()).unwrap();
        for workspace in &account.workspaces {
            std::fs::create_dir_all(workspace.folder.as_ref().unwrap()).unwrap();
        }
        let hub = Hub::new(store, account, Settings::default(), dir.path().join("engine"), || {});
        (dir, hub)
    }

    fn register(hub: &Hub, cwd: &Path) -> Result<Registered, ControlError> {
        hub.register(Register {
            client: ClientInfo { name: "codex".into(), version: "1.0".into() },
            cwd: cwd.into(),
            pid: 0,
        })
    }

    fn folder(hub: &Hub, workspace: usize) -> PathBuf {
        hub.lock().account.workspaces[workspace].folder.clone().unwrap()
    }

    #[test]
    fn sessions_belong_to_the_game_whose_folder_holds_them() {
        let (dir, hub) = hub();
        let game = folder(&hub, 0);
        std::fs::create_dir_all(game.join("Lobby").join("src")).unwrap();
        let inside = register(&hub, &game.join("lobby").join("SRC")).unwrap();
        assert_eq!(inside.workspace, "MyGame", "any case, any depth");
        assert_eq!(register(&hub, &folder(&hub, 1)).unwrap().workspace, "Obby Rush");
        let error = register(&hub, dir.path()).unwrap_err();
        assert!(error.message.contains("set the game folder"), "{}", error.message);
    }

    #[test]
    fn claiming_a_queued_task_makes_it_the_session() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        hub.command(Command::QueueTask {
            workspace,
            title: "Fix the door".into(),
            goal: "It opens".into(),
            place: "Lobby".into(),
            client: "Codex".into(),
            skills: vec![],
        });
        let registered = register(&hub, &folder(&hub, 0)).unwrap();
        let task = registered.tasks.iter().find(|t| t.title == "Fix the door").unwrap().id;
        let claimed = hub.claim_task(registered.session, ClaimTask { task }).unwrap();
        assert_eq!((claimed.id, claimed.goal.as_str()), (task, "It opens"));

        let state = hub.lock();
        let agent = state.account.workspaces[0].agents.iter().find(|a| a.id.0 == task.0).unwrap();
        assert_eq!((agent.phase, agent.client.as_str()), (Phase::Running, "codex 1.0"));
        assert!(queued(&state.account.workspaces[0].agents).iter().all(|t| t.id != task));
        drop(state);
        let again = hub.claim_task(registered.session, ClaimTask { task }).unwrap_err();
        assert!(again.message.contains("already has a task"));
        // The window and the store see the same agent.
        let saved = hub.store.load().unwrap().unwrap();
        assert!(saved.workspaces[0].agents.iter().any(|a| a.id.0 == task.0 && a.phase == Phase::Running));
    }

    #[test]
    fn requests_follow_the_rules_and_ended_sessions_are_refused() {
        let (_dir, hub) = hub();
        let workspace = hub.lock().account.workspaces[0].id;
        let session = register(&hub, &folder(&hub, 0)).unwrap().session;
        let start = StartTask { title: "Data check".into(), goal: String::new(), place: None };
        let task = hub.start_task(session, start).unwrap();
        assert_eq!(task.id.0, session.0, "the session's id is its agent's");
        let read = |env: &str| -> ActionRequest {
            serde_json::from_value(json!({"action": "read_datastore", "env": env, "target": "anything",
                "params": {"datastore": "PlayerData", "entry": "1"}}))
            .unwrap()
        };
        let set = |action, rule| hub.command(Command::SetRule { workspace, env: Env::Live, action, rule });

        set(Action::ReadData, Rule::Deny);
        assert!(matches!(hub.request(session, read("live")).unwrap(), ActionReply::Denied { .. }));
        set(Action::ReadData, Rule::Ask);
        let ActionReply::Pending { approval } = hub.request(session, read("live")).unwrap() else { panic!() };
        assert_eq!(hub.approval(session, approval).unwrap(), ActionReply::Pending { approval });
        let waiting = hub.waiting();
        let asked = waiting.iter().find(|w| w.agent.0 == session.0).unwrap();
        assert!(asked.text.contains("PlayerData/1"), "the approval shows the call, not the agent's target");

        // Allowed, it runs; the demo key has no secret, so it fails, and that is recorded.
        let decide = Command::Decide { workspace, agent: asked.agent, event: asked.event, decision: Decision::Allow };
        hub.command(decide);
        let error = hub.approval(session, approval).unwrap_err();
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
        assert!(hub.proxy_call(session, ProxyCall { tool: "run_code".into(), arguments: json!({}) }).is_err());
    }

    #[test]
    fn uploads_go_to_the_group_asked_for_else_the_keys_user() {
        use hangar_cloud::Creator;
        assert_eq!(asset_creator(Some(7), Some(123456)), Ok(Creator::Group(7)));
        assert_eq!(asset_creator(None, Some(123456)), Ok(Creator::User(123456)));
        assert!(asset_creator(None, None).is_err());
        // Keys saved before the user was kept load without one.
        let old = json!({"id": "a", "name": "Main", "owner": "User 123456", "universes": [1], "expires": null,
            "last_used": null});
        assert_eq!(serde_json::from_value::<hangar_core::Key>(old).unwrap().user, None);
    }

    #[test]
    fn a_lane_is_the_place_folder_in_the_working_copy() {
        let game = Path::new(r"C:\Games\MyGame");
        let copy = Path::new(r"C:\Work\MyGame-fix");
        assert_eq!(
            lane_folder(game, &game.join("places").join("Lobby"), copy),
            Some(copy.join("places").join("Lobby"))
        );
        assert_eq!(lane_folder(game, game, copy), Some(copy.to_path_buf()));
        assert_eq!(lane_folder(game, Path::new(r"D:\Elsewhere\Lobby"), copy), None);
        assert_eq!(lane_key(copy), lane_key(Path::new(r"c:\work\mygame-fix")), "one lane per working copy");
    }
}

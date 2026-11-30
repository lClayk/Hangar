//! Hangar's model. The account holds Open Cloud keys, which are only credentials: one key can
//! reach many experiences. Each workspace is one game and sets the rules for what agents may do
//! to it, separately for its live and test experience. Agents never see keys: every keyed action
//! goes through `Workspace::request`, which picks a key that reaches the experience and applies the
//! game's rule and the agent's session approvals.
//!
//! The model is saved by [`Store`] (`store.rs`): account.json for keys and workspaces, one jsonl
//! file per agent. Skills are markdown files in the game's repo (`skills.rs`). Key secrets are
//! never in the model; the host keeps them in Windows Credential Manager under each `Key::id`.

mod command;
pub mod demo;
mod settings;
pub mod skills;
mod snapshot;
mod store;

pub use command::{Applied, Command};
pub use settings::{Choice, ExpiryWarning, IdleClose, Notify, Settings, Theme, Unanswered, data_dir};
pub use snapshot::{BridgeStatus, LaneStudio, Snapshot};
pub use store::Store;

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// Everything the signed-in user has: keys shared across games, and a workspace per game.
#[derive(Serialize, Deserialize)]
pub struct Account {
    pub keys: Vec<Key>,
    pub workspaces: Vec<Workspace>,
    /// The next workspace or agent id to hand out (see `Account::next_id`).
    #[serde(default)]
    pub next_id: u64,
}

/// A workspace's stable id: its name can change, and agents' files name it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(pub u64);

/// An agent's stable id, across renames, removals and restarts. Its file is `sessions/<id>.jsonl`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(pub u64);

impl Account {
    /// A new workspace or agent id, never handed out before in this account. Ids grow, so agents
    /// sort by age.
    pub fn next_id(&mut self) -> u64 {
        let ids = self.workspaces.iter().flat_map(|w| std::iter::once(w.id.0).chain(w.agents.iter().map(|a| a.id.0)));
        self.next_id = self.next_id.max(ids.max().map_or(1, |id| id + 1));
        self.next_id += 1;
        self.next_id - 1
    }
    /// Removes workspace `index` and returns where `current` points now. The last workspace stays:
    /// returns None and changes nothing.
    pub fn remove_workspace(&mut self, index: usize, current: usize) -> Option<usize> {
        if self.workspaces.len() < 2 || index >= self.workspaces.len() {
            return None;
        }
        self.workspaces.remove(index);
        Some(after_removal(index, current).unwrap_or(index.min(self.workspaces.len() - 1)))
    }
}

/// Where an index into a list points after the item at `removed` is taken out: None for the
/// removed item itself, one less for items after it.
pub fn after_removal(removed: usize, index: usize) -> Option<usize> {
    match index.cmp(&removed) {
        std::cmp::Ordering::Less => Some(index),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(index - 1),
    }
}

/// One game: everything Hangar manages for it. account.json holds all but skills (files in the
/// game's repo) and agents (their own files).
#[derive(Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub experiences: Vec<Experience>,
    /// The game's repo root. Places' project folders are usually inside it, skills live in its
    /// `.hangar/skills`, and agent sessions working in it belong to this workspace.
    #[serde(default)]
    pub folder: Option<PathBuf>,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub places: Vec<Place>,
    #[serde(skip)]
    pub skills: Vec<Skill>,
    #[serde(skip)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub studio_tools: StudioTools,
}

/// A Roblox experience (universe) of the game, either the live one players use or a test copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Experience {
    pub universe_id: u64,
    pub env: Env,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Env {
    Live,
    Test,
}

impl Env {
    pub const ALL: [Env; 2] = [Env::Live, Env::Test];

    pub fn label(self) -> &'static str {
        match self {
            Env::Live => "Live",
            Env::Test => "Test",
        }
    }
}

impl Workspace {
    /// A new game with default rules and nothing in it yet.
    pub fn new(id: WorkspaceId, name: String, live: Option<u64>, test: Option<u64>) -> Workspace {
        let mut workspace = Workspace {
            id,
            name,
            experiences: Vec::new(),
            folder: None,
            rules: Rules::default(),
            places: Vec::new(),
            skills: Vec::new(),
            agents: Vec::new(),
            studio_tools: StudioTools::Hangar,
        };
        workspace.set_experience(Env::Live, live);
        workspace.set_experience(Env::Test, test);
        workspace
    }

    pub fn experience(&self, env: Env) -> Option<Experience> {
        self.experiences.iter().copied().find(|e| e.env == env)
    }

    /// Sets or clears the universe of the `env` experience.
    pub fn set_experience(&mut self, env: Env, universe_id: Option<u64>) {
        self.experiences.retain(|e| e.env != env);
        if let Some(universe_id) = universe_id {
            self.experiences.push(Experience { universe_id, env });
            self.experiences.sort_by_key(|e| e.env != Env::Live);
        }
    }

    /// Removes agent `index` if it is not working (see `Agent::removable`), and returns it.
    pub fn remove_agent(&mut self, index: usize) -> Option<Agent> {
        if !self.agents.get(index).is_some_and(Agent::removable) {
            return None;
        }
        Some(self.agents.remove(index))
    }

    /// Reads the skills from the game folder's `.hangar/skills`; none without a folder.
    pub fn reload_skills(&mut self) {
        self.skills = self.folder.as_deref().map(skills::load).unwrap_or_default();
    }

    /// The skills an agent in `role` gets: every general skill, and the role's own.
    pub fn skills_for(&self, role: Option<&str>) -> Vec<String> {
        self.skills
            .iter()
            .filter(|s| match &s.kind {
                SkillKind::General => true,
                SkillKind::Role(r) => Some(r.as_str()) == role,
            })
            .map(|s| s.name.clone())
            .collect()
    }

    /// The roles the game's role skills name, in order, each once.
    pub fn roles(&self) -> Vec<String> {
        let mut roles: Vec<String> = Vec::new();
        for skill in &self.skills {
            if let SkillKind::Role(role) = &skill.kind
                && !role.is_empty()
                && !roles.contains(role)
            {
                roles.push(role.clone());
            }
        }
        roles
    }

    /// Whether `key` reaches any of this game's experiences.
    pub fn uses(&self, key: &Key) -> bool {
        self.experiences.iter().any(|e| key.universes.contains(&e.universe_id))
    }

    /// Approvals waiting on the user, across agents, as (agent index, event index).
    pub fn pending(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.agents.iter().enumerate().flat_map(|(agent, a)| a.pending().map(move |event| (agent, event)))
    }

    /// Agent `agent` asks to do `action` to `target` in the `env` experience. Hangar picks a key
    /// that reaches it; then session approvals and Allow rules pass, Deny rules refuse, and Ask
    /// rules wait for `Agent::decide`.
    pub fn request(
        &mut self,
        agent: usize,
        keys: &[Key],
        action: Action,
        env: Env,
        target: &str,
        now: SystemTime,
    ) -> Outcome {
        let key = self.experience(env).and_then(|e| pick_key(keys, e.universe_id, now)).map(|k| k.name.clone());
        let rule = self.rules.get(env, action);
        let agent = &mut self.agents[agent];
        let (state, outcome) = match key {
            None => (ApprovalState::NoKey, Outcome::NoKey),
            Some(_) if agent.session_allows.contains(&(action, env)) => {
                (ApprovalState::ByRule(Rule::Allow), Outcome::Allowed)
            }
            Some(_) => match rule {
                Rule::Allow => (ApprovalState::ByRule(Rule::Allow), Outcome::Allowed),
                Rule::Deny => (ApprovalState::ByRule(Rule::Deny), Outcome::Denied),
                Rule::Ask => (ApprovalState::Pending, Outcome::Asked(agent.events.len())),
            },
        };
        let approval = Approval { action, env, target: target.into(), key: key.unwrap_or_default(), state };
        agent.events.push(Event { at: now, kind: EventKind::Approval(approval) });
        outcome
    }
}

/// The first key that reaches the universe and has not expired.
pub fn pick_key(keys: &[Key], universe_id: u64, now: SystemTime) -> Option<&Key> {
    keys.iter().find(|key| key.universes.contains(&universe_id) && key.days_left(now) != Some(0))
}

/// A game's rule for every action, in each environment. New games ask before touching live and
/// allow everything on test. Saved by action name, so reordering actions keeps the rules.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "SavedRules", into = "SavedRules")]
pub struct Rules {
    live: [Rule; Action::ALL.len()],
    test: [Rule; Action::ALL.len()],
}

impl Default for Rules {
    fn default() -> Self {
        Rules { live: [Rule::Ask; Action::ALL.len()], test: [Rule::Allow; Action::ALL.len()] }
    }
}

impl Rules {
    pub fn get(&self, env: Env, action: Action) -> Rule {
        match env {
            Env::Live => self.live[action as usize],
            Env::Test => self.test[action as usize],
        }
    }

    pub fn set(&mut self, env: Env, action: Action, rule: Rule) {
        match env {
            Env::Live => self.live[action as usize] = rule,
            Env::Test => self.test[action as usize] = rule,
        }
    }
}

/// Rules as saved: a rule per action name. Actions missing from the file keep their default.
#[derive(Serialize, Deserialize)]
struct SavedRules {
    #[serde(default)]
    live: BTreeMap<Action, Rule>,
    #[serde(default)]
    test: BTreeMap<Action, Rule>,
}

impl From<SavedRules> for Rules {
    fn from(saved: SavedRules) -> Rules {
        let mut rules = Rules::default();
        for (env, map) in [(Env::Live, saved.live), (Env::Test, saved.test)] {
            for (action, rule) in map {
                rules.set(env, action, rule);
            }
        }
        rules
    }
}

impl From<Rules> for SavedRules {
    fn from(rules: Rules) -> SavedRules {
        let map = |env| Action::ALL.into_iter().map(|action| (action, rules.get(env, action))).collect();
        SavedRules { live: map(Env::Live), test: map(Env::Test) }
    }
}

/// A Roblox place the workspace syncs from files.
#[derive(Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub place_id: u64,
    /// The project folder the place syncs from.
    pub folder: PathBuf,
    /// How its files reach Studio; its lanes sync the same way.
    #[serde(default)]
    pub mode: SyncMode,
    /// Runtime state from the places engine, never saved: every place starts off.
    #[serde(skip)]
    pub sync: SyncStatus,
}

/// How a place's files reach Studio. Hangar syncs them itself; the others run that tool's server,
/// whose own Studio plugin the user connects.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Hangar,
    /// `rojo serve`.
    Rojo,
    /// `argon serve`.
    Argon,
    /// Any command, with `{project}` (the project file) and `{port}` filled in.
    Custom { command: String },
    /// No sync: Studio opens the place as it is.
    None,
}

impl SyncMode {
    pub fn label(&self) -> &'static str {
        match self {
            SyncMode::Hangar => "Hangar",
            SyncMode::Rojo => "Rojo",
            SyncMode::Argon => "Argon",
            SyncMode::Custom { .. } => "Custom",
            SyncMode::None => "None",
        }
    }
}

/// Where a place's or lane's sync stands, as the window and agents see it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    #[default]
    Off,
    /// A tool's server runs but does not answer yet.
    Starting,
    /// Syncing or serving, with no Studio caught up: none is open, one is catching up, or (for a
    /// tool's server) Hangar cannot see its plugin.
    Serving,
    /// Every Studio of the target has applied the latest change.
    Connected,
    /// A Studio cannot sync: its bridge is too old, or it failed to apply a change.
    Error,
}

/// A place's or lane's sync, runtime only.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct SyncStatus {
    pub state: SyncState,
    /// The tool server's port.
    pub port: Option<u16>,
    /// Hangar sync: changes made since it started.
    pub revision: u64,
    /// Why `state` is Error.
    pub problem: Option<String>,
    /// Files Hangar sync could not load, as "path: message".
    pub errors: Vec<String>,
    /// The newest lines of its log: changes synced, or the tool server's output.
    pub log: Vec<String>,
}

/// Which MCP gives agents their Studio tools. Hangar's own replaces outside ones as it covers them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioTools {
    #[default]
    Hangar,
    /// The Studio MCP built into Roblox Studio.
    StudioMcp,
    /// The community robloxstudio-mcp.
    Community,
}

impl StudioTools {
    pub const ALL: [StudioTools; 3] = [StudioTools::Hangar, StudioTools::StudioMcp, StudioTools::Community];

    pub fn label(self) -> &'static str {
        match self {
            StudioTools::Hangar => "Hangar",
            StudioTools::StudioMcp => "Roblox Studio MCP",
            StudioTools::Community => "robloxstudio-mcp",
        }
    }
}

/// What agents do with Open Cloud. Each game sets a rule per action and environment. The serde
/// names are what agents send over MCP.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
pub enum Action {
    #[serde(rename = "read_datastore")]
    ReadData,
    #[serde(rename = "write_datastore")]
    WriteData,
    #[serde(rename = "publish")]
    Publish,
    #[serde(rename = "execute_luau")]
    ExecuteLuau,
    #[serde(rename = "upload_asset")]
    Assets,
    #[serde(rename = "edit_product")]
    Products,
}

impl Action {
    pub const ALL: [Action; 6] =
        [Action::ReadData, Action::WriteData, Action::Publish, Action::ExecuteLuau, Action::Assets, Action::Products];

    pub fn label(self) -> &'static str {
        match self {
            Action::ReadData => "Read DataStores",
            Action::WriteData => "Write DataStores",
            Action::Publish => "Publish places",
            Action::ExecuteLuau => "Execute Luau",
            Action::Assets => "Upload assets",
            Action::Products => "Edit products",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

impl Rule {
    pub const ALL: [Rule; 3] = [Rule::Allow, Rule::Ask, Rule::Deny];

    pub fn label(self) -> &'static str {
        match self {
            Rule::Allow => "Allow",
            Rule::Ask => "Ask",
            Rule::Deny => "Deny",
        }
    }
}

/// An Open Cloud key, held by Hangar: a credential that reaches some experiences. What it may be
/// used for is decided by each game's rules, and what it can do at all by its scopes on Roblox.
/// Only metadata: the secret is in Credential Manager under `id`, never here.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Key {
    /// Random (see `random_id`), since every data folder shares one Credential Manager.
    pub id: String,
    pub name: String,
    /// Who the key belongs to on Roblox: "You", a user, or a group.
    pub owner: String,
    /// The Roblox user whose key it is, from introspection. Uploads without a group go to them.
    /// Keys saved before it was kept have none.
    #[serde(default)]
    pub user: Option<u64>,
    /// The universes the key reaches.
    pub universes: Vec<u64>,
    /// What Roblox lets the key do, from introspection; empty when not known.
    #[serde(default)]
    pub scopes: Vec<Scope>,
    pub expires: Option<SystemTime>,
    pub last_used: Option<SystemTime>,
}

/// One of a key's scopes on Roblox, such as `universe-datastores.objects` with `read`, `update`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Scope {
    pub name: String,
    pub operations: Vec<String>,
}

/// 16 random hex digits, from the OS-seeded hasher keys std already has.
pub fn random_id() -> String {
    format!("{:016x}", std::collections::hash_map::RandomState::new().build_hasher().finish())
}

impl Key {
    /// Whole days left, or None for a key that does not expire. Zero once expired.
    pub fn days_left(&self, now: SystemTime) -> Option<u64> {
        self.expires.map(|at| at.duration_since(now).unwrap_or_default().as_secs() / 86_400)
    }
}

/// A skill, read from `<game folder>/.hangar/skills/<file>.md` (see `skills.rs`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Skill {
    /// The file's name without `.md`; empty until first saved.
    pub file: String,
    pub name: String,
    pub summary: String,
    pub kind: SkillKind,
    /// The instructions agents get.
    pub body: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SkillKind {
    /// Given to every agent.
    General,
    /// Given to agents working in this role, such as UI or Data.
    Role(String),
}

/// An agent session: one MCP client working on one task in one lane. Saved as the header line of
/// its jsonl file; its events follow, one per line.
#[derive(Serialize, Deserialize)]
pub struct Agent {
    pub id: AgentId,
    /// The MCP client, such as Codex or Claude Code.
    pub client: String,
    pub title: String,
    pub goal: String,
    pub place: String,
    pub lane: u8,
    pub studio: Studio,
    pub skills: Vec<String>,
    pub phase: Phase,
    #[serde(skip)]
    pub events: Vec<Event>,
    /// Actions the user allowed for the rest of this session, per environment.
    #[serde(default)]
    pub session_allows: Vec<(Action, Env)>,
    /// Studio's Output from the agent's lane, oldest first. Runtime only, never saved.
    #[serde(skip)]
    pub output: Vec<OutputLine>,
}

/// The agent's own Studio window.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Studio {
    Shown,
    Hidden,
    Closed,
}

impl Studio {
    /// Show or hide; a closed Studio opens shown.
    pub fn toggled(self) -> Studio {
        match self {
            Studio::Shown => Studio::Hidden,
            Studio::Hidden | Studio::Closed => Studio::Shown,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputLine {
    pub at: SystemTime,
    pub level: Level,
    pub text: String,
}

/// A Studio Output line's MessageType, least severe first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// A plain print.
    Output,
    Info,
    Warning,
    Error,
}

/// Where the session is, apart from approvals, which make it Waiting (see `Agent::status`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The user made the task; no agent has connected to take it yet.
    Queued,
    Running,
    Done,
    Failed,
    /// The user ended it: its tools are revoked and its Studio and lane closed.
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Queued,
    Running,
    Waiting,
    Done,
    Failed,
    Ended,
}

/// One entry of an agent's activity, and one line of its jsonl file.
#[derive(Debug, Serialize, Deserialize)]
pub struct Event {
    pub at: SystemTime,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// The user made the task.
    Queued,
    Started,
    ReadData {
        store: String,
        env: Env,
    },
    Changed {
        files: Vec<String>,
        added: u32,
        removed: u32,
    },
    Playtest {
        players: u8,
        result: String,
    },
    Approval(Approval),
    /// A keyed Open Cloud call Hangar made for the agent once it was allowed; `error` when it
    /// failed (no secret, refused by Roblox, rate limited). Never the result or the key.
    Cloud {
        action: Action,
        env: Env,
        target: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// A call to the outside Studio MCP, by its tool name.
    StudioTool {
        tool: String,
    },
    /// The user ended the session.
    Ended,
    /// The agent ended the session itself, or its MCP client went away.
    Finished {
        finish: Finish,
        #[serde(default)]
        summary: Option<String>,
    },
}

/// How an agent's session ended without the user ending it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    Done,
    Failed,
    /// The MCP client closed HangarMCP, or it died, without ending.
    Disconnected,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Approval {
    pub action: Action,
    pub env: Env,
    pub target: String,
    /// The key Hangar picked, empty when none reaches the experience.
    pub key: String,
    pub state: ApprovalState,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    Pending,
    Allowed,
    AllowedForSession,
    Denied,
    /// Allowed or denied by the game's rule (or a session approval) without asking.
    ByRule(Rule),
    /// No key reaches the experience, so nothing was asked.
    NoKey,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    AllowForSession,
    Deny,
}

/// What a request comes back with right away.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Allowed,
    Denied,
    NoKey,
    /// Waiting on the user; the event index to decide.
    Asked(usize),
}

impl Agent {
    /// A task the user made, waiting for an agent to connect and take it.
    pub fn queued(
        id: AgentId,
        title: String,
        goal: String,
        place: String,
        client: String,
        skills: Vec<String>,
        now: SystemTime,
    ) -> Agent {
        Agent {
            id,
            client,
            title,
            goal,
            place,
            lane: 0,
            studio: Studio::Closed,
            skills,
            phase: Phase::Queued,
            events: vec![Event { at: now, kind: EventKind::Queued }],
            session_allows: Vec::new(),
            output: Vec::new(),
        }
    }

    /// Whether an agent is working: running, or waiting on an approval.
    pub fn live(&self) -> bool {
        self.phase == Phase::Running
    }

    /// Only agents not working can be removed: queued, done, failed or ended.
    pub fn removable(&self) -> bool {
        !self.live()
    }

    pub fn status(&self) -> Status {
        match self.phase {
            Phase::Queued => Status::Queued,
            Phase::Running if self.pending().next().is_some() => Status::Waiting,
            Phase::Running => Status::Running,
            Phase::Done => Status::Done,
            Phase::Failed => Status::Failed,
            Phase::Ended => Status::Ended,
        }
    }

    /// Indexes of events that are approvals still waiting on the user.
    pub fn pending(&self) -> impl Iterator<Item = usize> + '_ {
        self.events.iter().enumerate().filter_map(|(index, event)| match &event.kind {
            EventKind::Approval(approval) if approval.state == ApprovalState::Pending => Some(index),
            _ => None,
        })
    }

    /// Answers the pending approval at `event`. Returns false if there is none there.
    pub fn decide(&mut self, event: usize, decision: Decision) -> bool {
        let Some(Event { kind: EventKind::Approval(approval), .. }) = self.events.get_mut(event) else {
            return false;
        };
        if approval.state != ApprovalState::Pending {
            return false;
        }
        approval.state = match decision {
            Decision::Allow => ApprovalState::Allowed,
            Decision::AllowForSession => ApprovalState::AllowedForSession,
            Decision::Deny => ApprovalState::Denied,
        };
        let allow = (approval.action, approval.env);
        if decision == Decision::AllowForSession && !self.session_allows.contains(&allow) {
            self.session_allows.push(allow);
        }
        true
    }

    /// The user ends the session: anything still waiting is denied.
    pub fn end(&mut self, now: SystemTime) {
        self.close(Phase::Ended, EventKind::Ended, now);
    }

    /// The agent ends the session, or its MCP client went away: done, failed, or ended for a
    /// disconnect. Anything still waiting is denied.
    pub fn finish(&mut self, finish: Finish, summary: Option<String>, now: SystemTime) {
        let phase = match finish {
            Finish::Done => Phase::Done,
            Finish::Failed => Phase::Failed,
            Finish::Disconnected => Phase::Ended,
        };
        self.close(phase, EventKind::Finished { finish, summary }, now);
    }

    fn close(&mut self, phase: Phase, event: EventKind, now: SystemTime) {
        let pending: Vec<usize> = self.pending().collect();
        for index in pending {
            self.decide(index, Decision::Deny);
        }
        self.phase = phase;
        self.studio = Studio::Closed;
        self.session_allows.clear();
        self.events.push(Event { at: now, kind: event });
    }
}

/// A short relative time: "now", "40s ago", "14 min ago", "3 h ago", "2 d ago".
pub fn ago(at: SystemTime, now: SystemTime) -> String {
    let secs = now.duration_since(at).unwrap_or(Duration::ZERO).as_secs();
    match secs {
        0..10 => "now".into(),
        10..60 => format!("{secs}s ago"),
        60..3_600 => format!("{} min ago", secs / 60),
        3_600..86_400 => format!("{} h ago", secs / 3_600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_saved_before_sync_modes_sync_with_hangar() {
        let old: Place = serde_json::from_str(r#"{"name": "Lobby", "place_id": 1, "folder": "C:/MyGame"}"#).unwrap();
        assert_eq!(old.mode, SyncMode::Hangar);
        let custom = SyncMode::Custom { command: "tool serve {project} --port {port}".into() };
        let saved = serde_json::to_string(&Place { mode: custom.clone(), ..old }).unwrap();
        assert_eq!(serde_json::from_str::<Place>(&saved).unwrap().mode, custom);
    }

    fn game(name: &str, live: u64, test: u64) -> Workspace {
        Workspace {
            id: WorkspaceId(live),
            name: name.into(),
            folder: None,
            experiences: vec![
                Experience { universe_id: live, env: Env::Live },
                Experience { universe_id: test, env: Env::Test },
            ],
            rules: Rules::default(),
            places: vec![],
            skills: vec![],
            agents: vec![Agent {
                id: AgentId(1),
                client: "Codex".into(),
                title: "Task".into(),
                goal: String::new(),
                place: "Lobby".into(),
                lane: 1,
                studio: Studio::Hidden,
                skills: vec![],
                phase: Phase::Running,
                events: vec![],
                session_allows: vec![],
                output: vec![],
            }],
            studio_tools: StudioTools::Hangar,
        }
    }

    fn key(universes: &[u64]) -> Key {
        Key {
            id: "fake".into(),
            name: "Main".into(),
            owner: "You".into(),
            user: None,
            universes: universes.to_vec(),
            scopes: vec![],
            expires: None,
            last_used: None,
        }
    }

    #[test]
    fn the_game_rule_for_the_environment_decides() {
        // One key reaches both games' live experiences but neither test one.
        let (keys, now) = (vec![key(&[1, 3])], SystemTime::now());
        let (mut first, mut second) = (game("First", 1, 2), game("Second", 3, 4));
        first.rules.set(Env::Live, Action::ReadData, Rule::Allow);
        second.rules.set(Env::Live, Action::ReadData, Rule::Deny);
        assert_eq!(first.request(0, &keys, Action::ReadData, Env::Live, "PlayerData", now), Outcome::Allowed);
        assert_eq!(second.request(0, &keys, Action::ReadData, Env::Live, "PlayerData", now), Outcome::Denied);
        assert_eq!(first.request(0, &keys, Action::ReadData, Env::Test, "PlayerData", now), Outcome::NoKey);

        let Outcome::Asked(event) = first.request(0, &keys, Action::Publish, Env::Live, "Lobby", now) else { panic!() };
        assert_eq!(first.agents[0].status(), Status::Waiting);
        assert!(first.agents[0].decide(event, Decision::AllowForSession));
        assert!(!first.agents[0].decide(event, Decision::Deny), "an answered approval stays answered");
        assert_eq!(first.agents[0].status(), Status::Running);
        assert_eq!(first.request(0, &keys, Action::Publish, Env::Live, "Lobby", now), Outcome::Allowed);
    }

    #[test]
    fn ending_a_session_denies_what_waits() {
        let (keys, now) = (vec![key(&[1])], SystemTime::now());
        let mut game = game("First", 1, 2);
        let Outcome::Asked(event) = game.request(0, &keys, Action::Publish, Env::Live, "Lobby", now) else { panic!() };
        game.agents[0].end(now);
        assert_eq!(game.agents[0].status(), Status::Ended);
        let EventKind::Approval(approval) = &game.agents[0].events[event].kind else { panic!() };
        assert_eq!(approval.state, ApprovalState::Denied);
    }

    #[test]
    fn only_agents_not_working_are_removed() {
        let now = SystemTime::now();
        let mut game = game("First", 1, 2);
        let next = Agent::queued(AgentId(2), "Next".into(), String::new(), "Lobby".into(), "Codex".into(), vec![], now);
        game.agents.push(next);
        assert_eq!(game.agents[1].status(), Status::Queued);
        assert!(game.remove_agent(0).is_none(), "a running agent stays");
        assert!(game.remove_agent(1).is_some());
        game.agents[0].end(now);
        assert!(game.remove_agent(0).is_some());
        assert!(game.agents.is_empty());
    }

    #[test]
    fn indexes_follow_a_removal() {
        assert_eq!(after_removal(1, 0), Some(0));
        assert_eq!(after_removal(1, 1), None);
        assert_eq!(after_removal(1, 2), Some(1));

        let workspaces = vec![game("A", 1, 2), game("B", 3, 4), game("C", 5, 6)];
        let mut account = Account { keys: vec![], workspaces, next_id: 0 };
        assert_eq!(account.remove_workspace(0, 2), Some(1), "the current workspace keeps pointing at C");
        assert_eq!(account.remove_workspace(1, 1), Some(0), "removing the current one falls back to a neighbor");
        assert_eq!(account.remove_workspace(0, 0), None, "the last workspace stays");
        assert_eq!(account.workspaces[0].name, "B");
    }

    #[test]
    fn ids_are_never_handed_out_twice() {
        let mut account = Account { keys: vec![], workspaces: vec![game("A", 7, 8)], next_id: 0 };
        // Past every id in use (workspace 7, agent 1), then counting up.
        assert_eq!(account.next_id(), 8);
        assert_eq!(account.next_id(), 9);
        account.workspaces.clear();
        assert_eq!(account.next_id(), 10, "a removed workspace's id is not reused");
    }
}

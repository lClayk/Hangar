//! Hangar's model. The account holds Open Cloud keys, which are only credentials: one key can
//! reach many experiences. Each workspace is one game and sets the rules for what agents may do
//! to it, separately for its live and test experience. Agents never see keys: every keyed action
//! goes through `Workspace::request`, which picks a key that reaches the experience and applies the
//! game's rule and the agent's session approvals.

pub mod demo;
mod settings;

pub use settings::{Choice, ExpiryWarning, IdleClose, Notify, Settings, Theme, Unanswered, data_dir};

use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Everything the signed-in user has: keys shared across games, and a workspace per game.
pub struct Account {
    pub keys: Vec<Key>,
    pub workspaces: Vec<Workspace>,
}

impl Account {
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

/// One game: everything Hangar manages for it.
pub struct Workspace {
    pub name: String,
    pub experiences: Vec<Experience>,
    pub rules: Rules,
    pub places: Vec<Place>,
    pub skills: Vec<Skill>,
    pub agents: Vec<Agent>,
    pub studio_tools: StudioTools,
}

/// A Roblox experience (universe) of the game, either the live one players use or a test copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Experience {
    pub universe_id: u64,
    pub env: Env,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    pub fn new(name: String, live: Option<u64>, test: Option<u64>) -> Workspace {
        let mut workspace = Workspace {
            name,
            experiences: Vec::new(),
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

    /// Removes agent `index` if it is not working (see `Agent::removable`).
    pub fn remove_agent(&mut self, index: usize) -> bool {
        if !self.agents.get(index).is_some_and(Agent::removable) {
            return false;
        }
        self.agents.remove(index);
        true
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
/// allow everything on test.
#[derive(Clone, Debug)]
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

/// A Roblox place the workspace syncs from files.
pub struct Place {
    pub name: String,
    pub place_id: u64,
    /// The project folder the place syncs from.
    pub folder: PathBuf,
    pub sync: Sync,
    /// Extra copies of the place agents work in side by side, each with its own Studio.
    pub lanes: u8,
}

impl Place {
    pub const MAX_LANES: u8 = 8;

    /// Starts serving a place that is off, or stops one that serves.
    pub fn toggle_sync(&mut self) {
        self.sync = match self.sync {
            Sync::Off => Sync::Serving,
            Sync::Serving | Sync::Connected => Sync::Off,
        };
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sync {
    Off,
    /// Serving, but no Studio is connected.
    Serving,
    Connected,
}

/// Which MCP gives agents their Studio tools. Hangar's own replaces outside ones as it covers them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StudioTools {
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

/// What agents do with Open Cloud. Each game sets a rule per action and environment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    ReadData,
    WriteData,
    Publish,
    ExecuteLuau,
    Assets,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
pub struct Key {
    pub name: String,
    pub secret: Secret,
    /// Who the key belongs to on Roblox: "You", or a group.
    pub owner: String,
    /// The universes the key reaches.
    pub universes: Vec<u64>,
    pub expires: Option<SystemTime>,
    pub last_used: Option<SystemTime>,
}

/// A key's secret. It never prints (Debug is redacted, there is no Display), is never
/// serialized, and is never shown in the window or given to an agent.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(secret: String) -> Secret {
        Secret(secret)
    }

    /// The secret itself, only for the Open Cloud request that uses it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(redacted)")
    }
}

impl Key {
    /// Whole days left, or None for a key that does not expire. Zero once expired.
    pub fn days_left(&self, now: SystemTime) -> Option<u64> {
        self.expires.map(|at| at.duration_since(now).unwrap_or_default().as_secs() / 86_400)
    }
}

pub struct Skill {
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

/// An agent session: one MCP client working on one task in one lane.
pub struct Agent {
    /// The MCP client, such as Codex or Claude Code.
    pub client: String,
    pub title: String,
    pub goal: String,
    pub place: String,
    pub lane: u8,
    pub studio: Studio,
    pub skills: Vec<String>,
    pub phase: Phase,
    pub events: Vec<Event>,
    /// Actions the user allowed for the rest of this session, per environment.
    pub session_allows: Vec<(Action, Env)>,
    /// Studio's Output from the agent's lane, oldest first.
    pub output: Vec<OutputLine>,
}

/// The agent's own Studio window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

pub struct OutputLine {
    pub at: SystemTime,
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// Where the session is, apart from approvals, which make it Waiting (see `Agent::status`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

pub struct Event {
    pub at: SystemTime,
    pub kind: EventKind,
}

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
    Ended,
}

pub struct Approval {
    pub action: Action,
    pub env: Env,
    pub target: String,
    /// The key Hangar picked, empty when none reaches the experience.
    pub key: String,
    pub state: ApprovalState,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
        title: String,
        goal: String,
        place: String,
        client: String,
        skills: Vec<String>,
        now: SystemTime,
    ) -> Agent {
        Agent {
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

    /// Ends the session: anything still waiting is denied.
    pub fn end(&mut self, now: SystemTime) {
        let pending: Vec<usize> = self.pending().collect();
        for event in pending {
            self.decide(event, Decision::Deny);
        }
        self.phase = Phase::Ended;
        self.studio = Studio::Closed;
        self.session_allows.clear();
        self.events.push(Event { at: now, kind: EventKind::Ended });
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

    fn game(name: &str, live: u64, test: u64) -> Workspace {
        Workspace {
            name: name.into(),
            experiences: vec![
                Experience { universe_id: live, env: Env::Live },
                Experience { universe_id: test, env: Env::Test },
            ],
            rules: Rules::default(),
            places: vec![],
            skills: vec![],
            agents: vec![Agent {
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
            name: "Main".into(),
            secret: Secret::new("fake-secret".into()),
            owner: "You".into(),
            universes: universes.to_vec(),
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
        game.agents.push(Agent::queued("Next".into(), String::new(), "Lobby".into(), "Codex".into(), vec![], now));
        assert_eq!(game.agents[1].status(), Status::Queued);
        assert!(!game.remove_agent(0), "a running agent stays");
        assert!(game.remove_agent(1));
        game.agents[0].end(now);
        assert!(game.remove_agent(0));
        assert!(game.agents.is_empty());
    }

    #[test]
    fn indexes_follow_a_removal() {
        assert_eq!(after_removal(1, 0), Some(0));
        assert_eq!(after_removal(1, 1), None);
        assert_eq!(after_removal(1, 2), Some(1));

        let mut account = Account { keys: vec![], workspaces: vec![game("A", 1, 2), game("B", 3, 4), game("C", 5, 6)] };
        assert_eq!(account.remove_workspace(0, 2), Some(1), "the current workspace keeps pointing at C");
        assert_eq!(account.remove_workspace(1, 1), Some(0), "removing the current one falls back to a neighbor");
        assert_eq!(account.remove_workspace(0, 0), None, "the last workspace stays");
        assert_eq!(account.workspaces[0].name, "B");
    }

    #[test]
    fn secrets_never_print() {
        assert_eq!(format!("{:?}", Secret::new("fake-secret".into())), "Secret(redacted)");
    }
}

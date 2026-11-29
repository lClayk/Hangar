//! Hangar's model: a workspace per game holds its places, Open Cloud keys, skills and the agents
//! working on it. Agents never hold keys; every keyed action goes through `Agent::request`, which
//! applies the key's rule for that action and the agent's session approvals.

pub mod demo;
mod settings;

pub use settings::{Choice, ExpiryWarning, IdleClose, Notify, Settings, Theme, Unanswered, Unruled, data_dir};

use std::time::{Duration, SystemTime};

/// One game: everything Hangar manages for it.
pub struct Workspace {
    pub name: String,
    pub places: Vec<Place>,
    pub keys: Vec<Key>,
    pub skills: Vec<Skill>,
    pub agents: Vec<Agent>,
    pub studio_tools: StudioTools,
}

impl Workspace {
    pub fn key(&self, name: &str) -> Option<&Key> {
        self.keys.iter().find(|key| key.name == name)
    }

    /// Approvals waiting on the user, across agents, as (agent index, event index).
    pub fn pending(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.agents.iter().enumerate().flat_map(|(agent, a)| a.pending().map(move |event| (agent, event)))
    }
}

/// A Roblox place the workspace syncs from files.
pub struct Place {
    pub name: String,
    pub place_id: u64,
    pub sync: Sync,
    /// Extra copies of the place agents work in side by side, each with its own Studio.
    pub lanes: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sync {
    Off,
    /// Serving, but no Studio is connected.
    Serving,
    Connected,
}

/// Which MCP gives agents their Studio tools. Hangar's own replaces outside ones as it covers them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum StudioTools {
    Hangar,
    External(String),
}

/// What a key can be used for. Each key sets a rule per action.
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
    pub fn label(self) -> &'static str {
        match self {
            Rule::Allow => "Allow",
            Rule::Ask => "Ask",
            Rule::Deny => "Deny",
        }
    }
}

/// An Open Cloud key, held by Hangar. Actions without a rule follow the user's `Unruled` setting.
pub struct Key {
    pub name: String,
    /// What the key reaches, as shown to the user ("MyGame, live").
    pub scope: String,
    pub expires: Option<SystemTime>,
    pub last_used: Option<SystemTime>,
    pub rules: Vec<(Action, Rule)>,
}

impl Key {
    pub fn rule(&self, action: Action) -> Option<Rule> {
        self.rules.iter().find(|(a, _)| *a == action).map(|(_, rule)| *rule)
    }

    pub fn set_rule(&mut self, action: Action, rule: Rule) {
        match self.rules.iter_mut().find(|(a, _)| *a == action) {
            Some(entry) => entry.1 = rule,
            None => self.rules.push((action, rule)),
        }
    }

    /// Whole days left, or None for a key that does not expire. Zero once expired.
    pub fn days_left(&self, now: SystemTime) -> Option<u64> {
        self.expires.map(|at| at.duration_since(now).unwrap_or_default().as_secs() / 86_400)
    }
}

pub struct Skill {
    pub name: String,
    pub summary: String,
    pub kind: SkillKind,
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
    pub studio_hidden: bool,
    pub key: Option<String>,
    pub skills: Vec<String>,
    pub phase: Phase,
    pub events: Vec<Event>,
    /// Actions the user allowed for the rest of this session.
    pub session_allows: Vec<Action>,
    /// Studio's Output from the agent's lane, oldest first.
    pub output: Vec<OutputLine>,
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
    Running,
    Done,
    Failed,
    /// The user ended it: its tools are revoked and its Studio and lane closed.
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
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
    Started,
    ReadData { store: String },
    Changed { files: Vec<String>, added: u32, removed: u32 },
    Playtest { players: u8, result: String },
    Approval(Approval),
    Ended,
}

pub struct Approval {
    pub action: Action,
    pub target: String,
    pub key: String,
    pub state: ApprovalState,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApprovalState {
    Pending,
    Allowed,
    AllowedForSession,
    Denied,
    /// Allowed or denied by the key's rule without asking.
    ByRule(Rule),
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
    /// Waiting on the user; the event index to decide.
    Asked(usize),
}

impl Agent {
    pub fn status(&self) -> Status {
        match self.phase {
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

    /// The agent asks to use `key` for `action` on `target`. Session approvals and Allow rules
    /// pass, Deny rules refuse, and Ask rules wait for `decide`. `unruled` stands in for an
    /// action the key has no rule for.
    pub fn request(&mut self, key: &Key, action: Action, target: &str, unruled: Rule, now: SystemTime) -> Outcome {
        let rule =
            if self.session_allows.contains(&action) { Rule::Allow } else { key.rule(action).unwrap_or(unruled) };
        let state = match rule {
            Rule::Ask => ApprovalState::Pending,
            rule => ApprovalState::ByRule(rule),
        };
        let approval = Approval { action, target: target.into(), key: key.name.clone(), state };
        self.events.push(Event { at: now, kind: EventKind::Approval(approval) });
        match rule {
            Rule::Allow => Outcome::Allowed,
            Rule::Deny => Outcome::Denied,
            Rule::Ask => Outcome::Asked(self.events.len() - 1),
        }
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
        if decision == Decision::AllowForSession && !self.session_allows.contains(&approval.action) {
            self.session_allows.push(approval.action);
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

    fn agent() -> Agent {
        Agent {
            client: "Codex".into(),
            title: "Task".into(),
            goal: String::new(),
            place: "Lobby".into(),
            lane: 1,
            studio_hidden: true,
            key: Some("live".into()),
            skills: vec![],
            phase: Phase::Running,
            events: vec![],
            session_allows: vec![],
            output: vec![],
        }
    }

    fn key() -> Key {
        Key {
            name: "live".into(),
            scope: "MyGame".into(),
            expires: None,
            last_used: None,
            rules: vec![(Action::ReadData, Rule::Allow), (Action::Publish, Rule::Ask)],
        }
    }

    #[test]
    fn rules_and_session_approvals_gate_requests() {
        let (mut agent, key, now) = (agent(), key(), SystemTime::now());
        assert_eq!(agent.request(&key, Action::ReadData, "PlayerData", Rule::Deny, now), Outcome::Allowed);
        // An action without a rule follows the user's setting.
        assert_eq!(agent.request(&key, Action::WriteData, "PlayerData", Rule::Deny, now), Outcome::Denied);
        let Outcome::Asked(write) = agent.request(&key, Action::WriteData, "PlayerData", Rule::Ask, now) else {
            panic!()
        };
        assert!(agent.decide(write, Decision::Deny));

        let Outcome::Asked(event) = agent.request(&key, Action::Publish, "Lobby", Rule::Deny, now) else { panic!() };
        assert_eq!(agent.status(), Status::Waiting);
        assert!(agent.decide(event, Decision::AllowForSession));
        assert!(!agent.decide(event, Decision::Deny), "an answered approval stays answered");
        assert_eq!(agent.status(), Status::Running);
        assert_eq!(agent.request(&key, Action::Publish, "Lobby", Rule::Deny, now), Outcome::Allowed);
    }

    #[test]
    fn ending_a_session_denies_what_waits() {
        let (mut agent, key, now) = (agent(), key(), SystemTime::now());
        let Outcome::Asked(event) = agent.request(&key, Action::Publish, "Lobby", Rule::Deny, now) else { panic!() };
        agent.end(now);
        assert_eq!(agent.status(), Status::Ended);
        let EventKind::Approval(approval) = &agent.events[event].kind else { panic!() };
        assert_eq!(approval.state, ApprovalState::Denied);
    }
}

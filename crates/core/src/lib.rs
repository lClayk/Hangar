//! Hangar's model. The account holds Open Cloud keys, which are only credentials: one key can
//! reach many experiences. Each workspace is one game and sets the rules for what agents may do
//! to it, separately for its live and test experience. Agents never see keys: every keyed action
//! goes through `Workspace::request`, which picks a key that reaches the experience and applies the
//! game's rule and the agent's session approvals.
//!
//! The model is saved by [`Store`] (`store.rs`): account.json for keys and workspaces, one jsonl
//! file per agent. Skills are markdown files in the game's repo (`skills.rs`). Key secrets are
//! never in the model; the host keeps them in Windows Credential Manager or the macOS Keychain
//! under each `Key::id`.

pub mod app_tool;
pub mod changes;
mod command;
pub mod demo;
pub mod discover;
pub mod guidance;
pub mod instructions;
pub mod rojo;
mod saver;
mod settings;
pub mod skills;
mod snapshot;
mod store;

pub use changes::{ChangeOp, StudioChange};
pub use command::{Applied, Command};
pub use rojo::{Pulled, RojoAction, RojoBackup, RojoChanges, RojoDone, RojoPending, RojoState, RojoSync};
pub use saver::Saver;
pub use settings::{
    AgentChanges, Choice, ColorMode, Editor, ExpiryWarning, IdleClose, KeepCursor, NewPlaces, NewStudios, Notify,
    Settings, StudioTools, Switcher, SyncTool, Theme, Unanswered, custom_background, data_dir,
};
pub use snapshot::{
    BridgeStatus, Events, LaneStudio, OpenStudio, PlaceStudio, RojoPlugin, RojoPluginState, Sent, Snapshot,
};
pub use store::{SetAside, Store, write_atomic};

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Everything the signed-in user has: keys shared across games, and a workspace per game.
#[derive(Default, Serialize, Deserialize)]
#[serde(from = "SavedAccount")]
pub struct Account {
    pub keys: Vec<Key>,
    pub workspaces: Vec<Workspace>,
    /// The next workspace or agent id to hand out (see `Account::next_id`).
    pub next_id: u64,
    /// The default rules: every game follows them where it has no rule of its own.
    pub rules: Rules,
}

/// account.json as read. Before there were default rules it held none, and each game all of its own.
#[derive(Deserialize)]
struct SavedAccount {
    keys: Vec<Key>,
    workspaces: Vec<Workspace>,
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    rules: Option<Rules>,
}

impl From<SavedAccount> for Account {
    fn from(saved: SavedAccount) -> Account {
        let SavedAccount { keys, mut workspaces, next_id, rules } = saved;
        if rules.is_none() {
            // A game keeps as its own only the rules the user had changed.
            let defaults = Rules::default();
            for w in &mut workspaces {
                for (env, action) in rule_cells() {
                    if w.rules.get(env, action) == Some(defaults.get(env, action)) {
                        w.rules.set(env, action, None);
                    }
                }
            }
        }
        Account { keys, workspaces, next_id, rules: rules.unwrap_or_default() }
    }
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
    /// sort by age. Only a hand-edited account.json gets near u64::MAX: past it, ids start again
    /// at 1, skipping those in use.
    pub fn next_id(&mut self) -> u64 {
        let used: std::collections::HashSet<u64> = self
            .workspaces
            .iter()
            .flat_map(|w| std::iter::once(w.id.0).chain(w.agents.iter().map(|a| a.id.0)))
            .collect();
        if let Some(past) = used.iter().max().map_or(Some(1), |id| id.checked_add(1)) {
            self.next_id = self.next_id.max(past);
        }
        let mut id = self.next_id.max(1);
        while used.contains(&id) {
            id = id.checked_add(1).unwrap_or(1);
        }
        self.next_id = id.checked_add(1).unwrap_or(1);
        id
    }

    /// Reads every game's skills again; the user's own, which each game lists, once for all.
    pub fn reload_skills(&mut self) {
        let own = skills::load(None);
        for workspace in &mut self.workspaces {
            workspace.skills = workspace.folder.as_deref().map(skills::load_game).unwrap_or_default();
            workspace.skills.extend_from_slice(&own);
        }
    }

    /// Brings what an older account.json held into today's shape: a place's single ID becomes its
    /// live one, or its test one in a game with only a test experience.
    pub fn migrate(&mut self) {
        for workspace in &mut self.workspaces {
            let test_only = workspace.experience(Env::Live).is_none() && workspace.experience(Env::Test).is_some();
            for place in &mut workspace.places {
                let Some(id) = place.legacy_id.take() else { continue };
                let slot = if test_only { &mut place.ids.test } else { &mut place.ids.live };
                slot.get_or_insert(id);
            }
        }
    }

    /// The workspaces games are grouped in, each name once, sorted ignoring case.
    pub fn groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = self.workspaces.iter().filter_map(|w| w.group.clone()).collect();
        groups.sort_by_key(|g| g.to_lowercase());
        groups.dedup();
        groups
    }
}

/// `name`, or "name 2", "name 3"... when `taken` has it, ignoring case: place names key lanes and
/// folders, and Windows paths ignore case.
pub fn unique_name(name: &str, taken: &[String]) -> String {
    let free = |candidate: &String| !taken.iter().any(|t| t.eq_ignore_ascii_case(candidate));
    std::iter::once(name.to_string()).chain((2..).map(|n| format!("{name} {n}"))).find(free).unwrap_or_default()
}

/// A UTC time as GitHub and Studio's logs write it ("2026-12-01T17:06:03Z", with or without a
/// fraction) in whole seconds since 1970.
pub fn parse_time(text: &str) -> Option<u64> {
    let (date, time) = text.strip_suffix('Z')?.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.split('.').next()?.parse::<i64>().ok());
    let (h, min, s) = (t.next()??, t.next()??, t.next()??);
    // Days from 1970-01-01 to the date (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + min * 60 + s).ok()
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
    /// `.agents/skills`, and agent sessions working in it belong to this workspace.
    pub folder: Option<PathBuf>,
    /// The picture shown in place of the game's letter: a file name in the data folder (see
    /// `custom_background`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The workspace the window groups this game under in Workspaces mode: a name shared by the
    /// games in it (see `Account::groups`). None leaves it only under All games.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The rules it sets itself, in place of the account's (see `Workspace::rule`).
    #[serde(default)]
    pub rules: OwnRules,
    #[serde(default)]
    pub places: Vec<Place>,
    #[serde(skip)]
    pub skills: Vec<Skill>,
    #[serde(skip)]
    pub agents: Vec<Agent>,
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
    /// A new game that follows the default rules, with nothing in it yet.
    pub fn new(id: WorkspaceId, name: String, live: Option<u64>, test: Option<u64>) -> Workspace {
        let mut workspace = Workspace {
            id,
            name,
            experiences: Vec::new(),
            folder: None,
            icon: None,
            group: None,
            rules: OwnRules::default(),
            places: Vec::new(),
            skills: Vec::new(),
            agents: Vec::new(),
        };
        workspace.set_experience(Env::Live, live);
        workspace.set_experience(Env::Test, test);
        workspace
    }

    pub fn experience(&self, env: Env) -> Option<Experience> {
        self.experiences.iter().copied().find(|e| e.env == env)
    }

    /// The experience an agent's Open Cloud call reaches when it names none: test, so trying
    /// things never touches players, or the game's only experience.
    pub fn default_env(&self) -> Option<Env> {
        [Env::Test, Env::Live].into_iter().find(|&env| self.experience(env).is_some())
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

    /// Reads the skills again: the game folder's, then the user's own (see `skills::load`).
    pub fn reload_skills(&mut self) {
        self.skills = skills::load(self.folder.as_deref());
    }

    /// The names of the game's own skills, which Hangar hands every new agent. Agents read the
    /// user's own skills by themselves.
    pub fn skill_names(&self) -> Vec<String> {
        self.skills.iter().filter(|s| s.scope == SkillScope::Game).map(|s| s.name.clone()).collect()
    }

    /// The place named `name` and its ID in the `env` experience, for publishing and Open Cloud
    /// Luau; or what is missing, said so an agent can pass it on.
    pub fn place_in(&self, name: &str, env: Env) -> Result<(&Place, u64), String> {
        let place = self.places.iter().find(|p| p.name == name);
        let place = place.ok_or_else(|| format!("No place named {name}. See places."))?;
        let env_name = env.label().to_lowercase();
        let id = place
            .ids
            .get(env)
            .ok_or_else(|| format!("{name} has no {env_name} place ID in Hangar. places link sets it."))?;
        Ok((place, id))
    }

    /// The published place Studio opens for `place`'s sync, as (place id, universe id): its live
    /// one, else its test one. None builds a place file instead.
    pub fn published(&self, place: &Place) -> Option<(u64, u64)> {
        let env = self.published_env(place)?;
        Some((place.ids.get(env)?, self.experience(env)?.universe_id))
    }

    /// Which experience's place `published` opens: live when it has a live ID, else test.
    pub fn published_env(&self, place: &Place) -> Option<Env> {
        Env::ALL.into_iter().find(|env| place.ids.get(*env).is_some() && self.experience(*env).is_some())
    }

    /// Whether native sync must never send files into `place`'s Studio: the place is protected
    /// and its sync opens the live place. Studio's edits still come back to the files.
    pub fn protects(&self, place: &Place) -> bool {
        place.protected && self.published_env(place) == Some(Env::Live)
    }

    /// Whether `key` reaches any of this game's experiences.
    pub fn uses(&self, key: &Key) -> bool {
        self.experiences.iter().any(|e| key.reaches(e.universe_id))
    }

    /// What agents may do on `env`: the game's own rule, else the account's (`Account::rules`).
    pub fn rule(&self, defaults: &Rules, env: Env, action: Action) -> Rule {
        self.rules.get(env, action).unwrap_or_else(|| defaults.get(env, action))
    }

    /// The actions agents may try on the `env` experience (rule Allow or Ask) that no key can do
    /// there (see `Coverage::gap`). Empty when the game has no such experience.
    pub fn gaps(&self, keys: &[Key], defaults: &Rules, env: Env, now: SystemTime) -> Vec<Action> {
        let Some(experience) = self.experience(env) else { return Vec::new() };
        let tried = Action::ALL.into_iter().filter(|action| self.rule(defaults, env, *action) != Rule::Deny);
        tried.filter(|action| coverage(keys, experience.universe_id, *action, now).gap()).collect()
    }

    /// Approvals waiting on the user, across agents, as (agent index, event index).
    pub fn pending(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.agents.iter().enumerate().flat_map(|(agent, a)| a.pending().map(move |event| (agent, event)))
    }

    /// Whether each agent is at work, by index: it waits on an approval, or it is its connected
    /// session's current entry (the newest) and recorded something within `QUIET`. The sidebar and
    /// Overview list only these; every other agent is settled, under Earlier, until it works
    /// again. Nobody settles an agent by hand, and an agent never has to say it finished.
    pub fn at_work(&self, now: SystemTime) -> Vec<bool> {
        let current = self.current_entries();
        let at_work = |a: &Agent| {
            a.pending().next().is_some() || current.contains(&a.id) && a.quiet_at().is_some_and(|at| at > now)
        };
        self.agents.iter().map(at_work).collect()
    }

    /// When the next of its agents at work goes quiet and settles (see `at_work`), so the window
    /// draws it then, with no timer ticking in between.
    pub fn next_quiet(&self, now: SystemTime) -> Option<SystemTime> {
        let current = self.current_entries();
        let quiet = self.agents.iter().filter(|a| current.contains(&a.id)).filter_map(Agent::quiet_at);
        quiet.filter(|&at| at > now).min()
    }

    /// The newest entry of each connected session: ids grow, and a session's entries share its
    /// `Agent::session`.
    fn current_entries(&self) -> HashSet<AgentId> {
        let mut newest: HashMap<AgentId, AgentId> = HashMap::new();
        for agent in self.agents.iter().filter(|a| a.connected) {
            let id = newest.entry(agent.session.unwrap_or(agent.id)).or_insert(agent.id);
            *id = (*id).max(agent.id);
        }
        newest.into_values().collect()
    }

    /// Agent `agent` asks to do `action` to `target` in the `env` experience; `detail` is the full
    /// call the approval can unfold (code, a value, a path). Hangar picks a key that reaches it;
    /// then Deny rules refuse, session approvals and Allow rules pass, and Ask rules wait for
    /// `Agent::decide`. A Deny set after "Allow for session" still wins.
    pub fn request(&mut self, agent: usize, keys: &[Key], defaults: &Rules, ask: Ask, now: SystemTime) -> Outcome {
        let Ask { action, scopes, env, target, detail } = ask;
        let key = self.experience(env).and_then(|e| pick_key_for(keys, e.universe_id, action, scopes, now));
        let key = key.map(|k| k.name.clone());
        let rule = self.rule(defaults, env, action);
        let agent = &mut self.agents[agent];
        let (state, outcome) = match key {
            None => (ApprovalState::NoKey, Outcome::NoKey),
            Some(_) if rule == Rule::Deny => (ApprovalState::ByRule(Rule::Deny), Outcome::Denied),
            Some(_) if rule == Rule::Allow || agent.session_allows.contains(&(action, env)) => {
                (ApprovalState::ByRule(Rule::Allow), Outcome::Allowed)
            }
            Some(_) => (ApprovalState::Pending, Outcome::Asked(agent.events.len())),
        };
        // An agent that asks lists, even one that never started, so its approval is seen.
        if state == ApprovalState::Pending {
            agent.started = true;
        }
        let approval = Approval { action, env, target, detail, key: key.unwrap_or_default(), state, upload: None };
        agent.events.push(Event { at: now, kind: EventKind::Approval(approval) });
        outcome
    }

    /// Agent `agent` asks for `change`, which its `rule` refuses, passes, or has wait for
    /// `Agent::decide` unless an "Allow for session" covers it. No key is needed.
    pub fn request_change(&mut self, agent: usize, change: Change, now: SystemTime) -> Outcome {
        let Change { action, env, target, detail, rule } = change;
        let agent = &mut self.agents[agent];
        let (state, outcome) = match rule {
            Rule::Deny => (ApprovalState::ByRule(Rule::Deny), Outcome::Denied),
            _ if rule == Rule::Allow || agent.session_allows.contains(&(action, env)) => {
                (ApprovalState::ByRule(Rule::Allow), Outcome::Allowed)
            }
            _ => {
                agent.started = true;
                (ApprovalState::Pending, Outcome::Asked(agent.events.len()))
            }
        };
        let approval = Approval { action, env, target, detail, key: String::new(), state, upload: None };
        agent.events.push(Event { at: now, kind: EventKind::Approval(approval) });
        outcome
    }
}

/// What an agent asks to do, for `Workspace::request`.
pub struct Ask {
    pub action: Action,
    /// What the call needs of a key, every one (see `pick_key_for`).
    pub scopes: Scopes,
    pub env: Env,
    /// A short line naming what it touches.
    pub target: String,
    /// The whole call, when the line leaves something out.
    pub detail: Option<String>,
}

/// A change in Hangar an agent asks for, for `Workspace::request_change`: to the game's places
/// (`Action::Places`) or to Hangar itself (`Action::App`).
pub struct Change {
    pub action: Action,
    /// The experience whose IDs or rules it touches; an app change that touches none says live.
    pub env: Env,
    pub target: String,
    pub detail: Option<String>,
    /// The user's rule for what it touches (`AgentChanges`).
    pub rule: Rule,
}

/// Open Cloud scopes as (name, operation), such as `("universe-places", "write")`.
pub type Scopes = &'static [(&'static str, &'static str)];

/// The first key that reaches the universe and has not expired.
pub fn pick_key(keys: &[Key], universe_id: u64, now: SystemTime) -> Option<&Key> {
    keys.iter().find(|key| key.reaches(universe_id) && !key.expired(now))
}

/// The key for a call of `action` in the universe that needs `scopes`, every one: one whose scopes
/// grant them all there, else one whose scopes Hangar does not know, else any that reaches it
/// (Roblox then says what it lacks). Among several, the one that lasts longest, so keys from
/// different accounts mix per call by themselves. An experience-free action (an upload) takes a
/// key with its scopes even when it reaches no experience of the game.
pub fn pick_key_for<'a>(
    keys: &'a [Key],
    universe_id: u64,
    action: Action,
    scopes: &[(&str, &str)],
    now: SystemTime,
) -> Option<&'a Key> {
    pick(keys, universe_id, action.experience_free(), now, |key| key.has(scopes, universe_id))
}

/// The key `pick_key_for` and `coverage` pick, by how `check` says it can do the call.
fn pick(
    keys: &[Key],
    universe_id: u64,
    anywhere: bool,
    now: SystemTime,
    check: impl Fn(&Key) -> Option<bool>,
) -> Option<&Key> {
    let usable = || keys.iter().filter(|key| !key.expired(now));
    // A key that never expires lasts longest; ties keep the first.
    let longest = |found: Option<bool>, reaching: bool| {
        usable()
            .filter(|&key| check(key) == found && key.reaches(universe_id) == reaching)
            .min_by_key(|key| std::cmp::Reverse((key.expires.is_none(), key.expires)))
    };
    longest(Some(true), true)
        .or_else(|| longest(Some(true), false).filter(|_| anywhere))
        .or_else(|| longest(None, true))
        .or_else(|| usable().find(|key| key.reaches(universe_id)))
}

/// Where an experience stands for one action: the key Hangar uses there, and whether it can.
#[derive(Clone, Copy, Debug)]
pub enum Coverage<'a> {
    /// The key's scopes cover the action there.
    Covered(&'a Key),
    /// Hangar does not know the key's scopes; Roblox decides.
    Unknown(&'a Key),
    /// Keys reach the experience but none has the scope; Hangar would try this one.
    Lacking(&'a Key),
    /// No key that has not expired reaches the experience.
    NoKey,
}

impl<'a> Coverage<'a> {
    /// The key Hangar uses there, if any.
    pub fn key(self) -> Option<&'a Key> {
        match self {
            Coverage::Covered(key) | Coverage::Unknown(key) | Coverage::Lacking(key) => Some(key),
            Coverage::NoKey => None,
        }
    }

    /// Whether the action is known to fail there for want of a key or scope.
    pub fn gap(self) -> bool {
        matches!(self, Coverage::Lacking(_) | Coverage::NoKey)
    }
}

/// How `action` stands in the universe: the key Hangar would try for it, and whether any of the
/// action's scopes (`Action::scopes`) lets that key do it there.
pub fn coverage(keys: &[Key], universe_id: u64, action: Action, now: SystemTime) -> Coverage<'_> {
    match pick(keys, universe_id, action.experience_free(), now, |key| key.can(action, universe_id)) {
        None => Coverage::NoKey,
        Some(key) => match key.can(action, universe_id) {
            Some(true) => Coverage::Covered(key),
            None => Coverage::Unknown(key),
            Some(false) => Coverage::Lacking(key),
        },
    }
}

/// A rule for every action, in each environment: the account's, for every game. Hangar's own allow
/// reads on live, ask before the rest there (Luau on Roblox's servers can write), and allow
/// everything on test. Saved by action name, so reordering actions keeps the rules.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(from = "OwnRules", into = "OwnRules")]
pub struct Rules {
    live: [Rule; Action::ALL.len()],
    test: [Rule; Action::ALL.len()],
}

impl Default for Rules {
    fn default() -> Self {
        let mut live = [Rule::Ask; Action::ALL.len()];
        live[Action::ReadData as usize] = Rule::Allow;
        live[Action::ReadConfig as usize] = Rule::Allow;
        Rules { live, test: [Rule::Allow; Action::ALL.len()] }
    }
}

impl Rules {
    /// The rule for `action` on `env`; Ask for an action no rule covers (`Action::Places`, `Action::App`).
    pub fn get(&self, env: Env, action: Action) -> Rule {
        let rules = match env {
            Env::Live => &self.live,
            Env::Test => &self.test,
        };
        rules.get(action as usize).copied().unwrap_or(Rule::Ask)
    }

    /// Sets the rule for `action` on `env`; an action no rule covers keeps none.
    pub fn set(&mut self, env: Env, action: Action, rule: Rule) {
        let rules = match env {
            Env::Live => &mut self.live,
            Env::Test => &mut self.test,
        };
        if let Some(slot) = rules.get_mut(action as usize) {
            *slot = rule;
        }
    }
}

/// Every rule there is, by where it holds.
pub fn rule_cells() -> impl Iterator<Item = (Env, Action)> {
    Env::ALL.into_iter().flat_map(|env| Action::ALL.into_iter().map(move |action| (env, action)))
}

/// A whole set of rules at once, from the Rules page's Presets menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulePreset {
    /// Allow everything, on live too.
    AllowAll,
    /// Ask before everything on live, allow everything on test.
    AskLive,
    /// Deny everything on live.
    LockDownLive,
    /// Allow reading DataStores, products and settings on live, deny the rest.
    ReadOnlyLive,
}

impl RulePreset {
    pub const ALL: [RulePreset; 4] =
        [RulePreset::AllowAll, RulePreset::AskLive, RulePreset::ReadOnlyLive, RulePreset::LockDownLive];

    /// Its rule for `action` on `env`. None leaves it as it was: the live-only presets say nothing
    /// of test.
    pub fn rule(self, env: Env, action: Action) -> Option<Rule> {
        Some(match (self, env, action) {
            (RulePreset::AllowAll, ..) | (RulePreset::AskLive, Env::Test, _) => Rule::Allow,
            (RulePreset::AskLive, Env::Live, _) => Rule::Ask,
            (RulePreset::ReadOnlyLive, Env::Live, Action::ReadData | Action::ReadConfig) => Rule::Allow,
            (RulePreset::ReadOnlyLive | RulePreset::LockDownLive, Env::Live, _) => Rule::Deny,
            (RulePreset::ReadOnlyLive | RulePreset::LockDownLive, Env::Test, _) => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            RulePreset::AllowAll => "Allow everything",
            RulePreset::AskLive => "Ask on live, allow on test",
            RulePreset::LockDownLive => "Lock down live",
            RulePreset::ReadOnlyLive => "Read-only live",
        }
    }
}

/// The rules a game sets itself, by action name; it follows the account's for the rest. One stays
/// the game's own when the account's comes to say the same, so a later change there never lifts it.
/// `Rules` is saved in this shape too, and an action its file misses keeps Hangar's own rule.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnRules {
    live: BTreeMap<Action, Rule>,
    test: BTreeMap<Action, Rule>,
}

impl OwnRules {
    pub fn get(&self, env: Env, action: Action) -> Option<Rule> {
        let rules = match env {
            Env::Live => &self.live,
            Env::Test => &self.test,
        };
        rules.get(&action).copied()
    }

    /// Sets the game's own rule for `action` on `env`, or with None goes back to the account's.
    pub fn set(&mut self, env: Env, action: Action, rule: Option<Rule>) {
        let rules = match env {
            Env::Live => &mut self.live,
            Env::Test => &mut self.test,
        };
        match rule {
            Some(rule) => rules.insert(action, rule),
            None => rules.remove(&action),
        };
    }

    /// How many rules the game sets itself.
    pub fn count(&self) -> usize {
        self.live.len() + self.test.len()
    }
}

impl From<OwnRules> for Rules {
    fn from(saved: OwnRules) -> Rules {
        let mut rules = Rules::default();
        for (env, action) in rule_cells() {
            if let Some(rule) = saved.get(env, action) {
                rules.set(env, action, rule);
            }
        }
        rules
    }
}

impl From<Rules> for OwnRules {
    fn from(rules: Rules) -> OwnRules {
        let mut saved = OwnRules::default();
        for (env, action) in rule_cells() {
            saved.set(env, action, Some(rules.get(env, action)));
        }
        saved
    }
}

/// A Roblox place the workspace syncs from files.
#[derive(Debug, Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    /// The place in each experience: publishing and Open Cloud Luau on an environment use its own.
    #[serde(default)]
    pub ids: PlaceIds,
    /// The single place ID account.json held before `ids`; `Account::migrate` moves it.
    #[serde(default, rename = "place_id", skip_serializing)]
    legacy_id: Option<u64>,
    /// The project folder the place syncs from.
    pub folder: PathBuf,
    /// The project file in `folder` to sync from, when one was chosen (an import from Rojo Manager
    /// keeps its project's); else, or when the folder lacks it, Hangar finds the project file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// How its files reach Studio; its lanes sync the same way.
    #[serde(default)]
    pub mode: SyncMode,
    /// Two-way sync: edits made in its Studio, and its lanes', are written to its files.
    #[serde(default = "yes")]
    pub two_way: bool,
    /// Files never reach the Studio of its live place (see `Workspace::protects`); Studio's edits
    /// still come back. Off for a new place unless Settings > Places turns it on; places saved
    /// before the switch existed stay protected.
    #[serde(default = "yes")]
    pub protected: bool,
    /// File edits also reach the server of a playtest running in its Studio, and its lanes'.
    #[serde(default)]
    pub playtest_sync: bool,
    /// Its lanes start from its published place, downloaded with Open Cloud, with the files served
    /// into it as Rojo does, rather than from the files alone. Off by default.
    #[serde(default)]
    pub published_lanes: bool,
    /// Runtime state from the places engine, never saved: every place starts off.
    #[serde(skip)]
    pub sync: SyncStatus,
}

impl Place {
    pub fn new(name: String, ids: PlaceIds, folder: PathBuf, mode: SyncMode) -> Place {
        Place {
            name,
            ids,
            legacy_id: None,
            folder,
            project: None,
            mode,
            two_way: true,
            protected: false,
            playtest_sync: false,
            published_lanes: false,
            sync: SyncStatus::default(),
        }
    }

    pub fn flag(&self, flag: PlaceFlag) -> bool {
        match flag {
            PlaceFlag::TwoWay => self.two_way,
            PlaceFlag::Protected => self.protected,
            PlaceFlag::PlaytestSync => self.playtest_sync,
            PlaceFlag::PublishedLanes => self.published_lanes,
        }
    }

    pub fn set_flag(&mut self, flag: PlaceFlag, on: bool) {
        match flag {
            PlaceFlag::TwoWay => self.two_way = on,
            PlaceFlag::Protected => self.protected = on,
            PlaceFlag::PlaytestSync => self.playtest_sync = on,
            PlaceFlag::PublishedLanes => self.published_lanes = on,
        }
    }
}

fn yes() -> bool {
    true
}

/// A place's switches the window and the engine act on (see the `Place` fields of the same names).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceFlag {
    TwoWay,
    Protected,
    PlaytestSync,
    PublishedLanes,
}

/// A place's ID in the game's live and test experience; either may be unset.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct PlaceIds {
    pub live: Option<u64>,
    pub test: Option<u64>,
}

impl PlaceIds {
    pub fn get(self, env: Env) -> Option<u64> {
        match env {
            Env::Live => self.live,
            Env::Test => self.test,
        }
    }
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
    /// Every Studio of the target has applied the latest change, or its Rojo is connected.
    Connected,
    /// A Studio cannot sync: its bridge is too old, it failed to apply a change, or Rojo failed.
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
    /// Two-way sync is on, but a Studio's bridge is older than 5, so its edits stay in Studio.
    #[serde(default)]
    pub one_way: bool,
    /// Hangar sync: where a Studio and the files disagree. Studio's edits there wait until each is
    /// resolved (keep the files or keep Studio).
    #[serde(default)]
    pub diverged: Vec<Divergence>,
    /// Hangar sync: the folder holding copies of the files two-way sync overwrote or deleted.
    pub journal: Option<PathBuf>,
    /// Team Create: the user whose Studio holds the sync lock, when it is not this one.
    pub locked_by: Option<String>,
    /// What is selected in its Studio: each synced instance and the file it comes from.
    #[serde(default)]
    pub selection: Vec<Selected>,
    /// Hangar sync: each of its Studios and the revision it applied, against `revision`.
    #[serde(default)]
    pub studios: Vec<StudioSync>,
    /// The Hangar bridge version its syncing Studio loaded: None with no such Studio, 0 for a
    /// bridge too old to report one.
    pub bridge: Option<u32>,
    /// That bridge said this Hangar's version but is another build of it, so `bridge` counts it as
    /// one older, and the window names it as an older build of this version.
    #[serde(default)]
    pub older_build: bool,
    /// What the user should know or do, in a sentence: Rojo waits for an answer in Studio, or a
    /// second tool writes to it.
    pub warning: Option<String>,
    /// Rojo mode: where Rojo stands, and its backups.
    pub rojo: Option<RojoSync>,
}

/// One Studio of a Hangar-synced place or lane.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct StudioSync {
    pub pid: Option<u32>,
    /// The revision it last applied; None until known.
    pub applied: Option<u64>,
    /// Why it cannot sync, worded to follow "Studio ".
    pub problem: Option<String>,
}

/// One place where a Studio and the files disagree, found when Hangar matched a Studio it did not
/// open (see docs/sync.md, "Divergence").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Divergence {
    /// What resolving takes.
    pub key: String,
    pub kind: DivergenceKind,
    /// The instance's path in the place: "ReplicatedStorage/Shared/Util".
    pub instance: String,
    /// The file behind it, relative to the project folder; none for a Studio-only instance.
    pub file: Option<String>,
    /// One mismatched property, with the two readings where safe to display (bridge 22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DivergenceKind {
    /// Source, properties, attributes, tags or references differ.
    Differs,
    /// In the files, missing from Studio.
    FilesOnly,
    /// In Studio where the files own the children, missing from the files.
    StudioOnly,
}

/// Which side wins when resolving a divergence: the files (sent to Studio) or Studio (written to
/// the files).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Keep {
    Files,
    Studio,
}

/// One problem luau-lsp found in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Relative to the folder checked, with forward slashes.
    pub file: String,
    pub line: u32,
    pub column: u32,
    /// TypeError, LocalUnused, SyntaxError, ...
    pub kind: String,
    pub message: String,
}

/// An instance selected in a Studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selected {
    /// Its path in the place: "Workspace/Door".
    pub instance: String,
    /// The file it comes from, relative to the project folder; none when it is not synced.
    pub file: Option<String>,
}

/// What two-way sync wrote for one batch of edits made in a Studio.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioWrite {
    /// One line per file, relative to the target's folder: "wrote src/shared/Util.luau",
    /// "created src/shared/Ui/Hud.client.luau", "deleted ...", "moved a to b".
    pub files: Vec<String>,
    /// Changes not written, with why: "Workspace/Baseplate: it is declared in
    /// default.project.json; change it there".
    pub skipped: Vec<String>,
}

/// A tool by its executable name ("rojo", "luau-lsp"): Rokit's bin first (it may be newer than
/// this process's PATH), then PATH.
pub fn find_tool(executable: &str) -> Option<PathBuf> {
    let file = format!("{executable}{}", std::env::consts::EXE_SUFFIX);
    let rokit = std::env::home_dir().map(|home| home.join(".rokit").join("bin").join(&file));
    if let Some(candidate) = rokit.filter(|candidate| candidate.is_file()) {
        return Some(candidate);
    }
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = match cfg!(windows) {
        true => {
            let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
            pathext.split(';').filter(|ext| !ext.is_empty()).map(str::to_ascii_lowercase).collect()
        }
        false => vec![String::new()],
    };
    std::env::split_paths(&path)
        .flat_map(|folder| extensions.iter().map(move |ext| folder.join(format!("{executable}{ext}"))))
        .find(|candidate| candidate.is_file())
}

/// What agents do with Open Cloud. Each game sets a rule per action and environment; one rule may
/// gate several of the cloud tool's actions (`calls`). The serde names are how rules are saved, so
/// they never change.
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
    /// Uploading, reading and changing assets, and letting experiences use them.
    #[serde(rename = "upload_asset")]
    Assets,
    /// Reading developer products, game passes, badges, experience settings, secrets' names,
    /// place versions and bans.
    #[serde(rename = "read_config")]
    ReadConfig,
    /// Creating and changing developer products and game passes, and changing badges.
    #[serde(rename = "edit_product")]
    Products,
    /// Changing experience and place settings, and secrets.
    #[serde(rename = "edit_settings")]
    Settings,
    #[serde(rename = "publish_message")]
    Message,
    /// Banning and unbanning players.
    #[serde(rename = "ban_user")]
    Bans,
    /// Adding places to a game and linking their IDs and experiences (`places add` and `link`). No
    /// Open Cloud call: the user's `AgentChanges` decide, so it is in no rule table (`Action::ALL`).
    #[serde(rename = "edit_places")]
    Places,
    /// Changing Hangar itself: its settings, a game's page, rules and places (the `app` tool). No
    /// Open Cloud call either: `AgentChanges` decide, by what the change touches.
    #[serde(rename = "change_hangar")]
    App,
}

impl Action {
    pub const ALL: [Action; 10] = [
        Action::ReadData,
        Action::WriteData,
        Action::Publish,
        Action::ExecuteLuau,
        Action::Assets,
        Action::ReadConfig,
        Action::Products,
        Action::Settings,
        Action::Message,
        Action::Bans,
    ];

    /// The cloud tool's actions this rule gates, as agents name them.
    pub fn calls(self) -> &'static [&'static str] {
        match self {
            Action::ReadData => &["read_datastore", "read_memory"],
            Action::WriteData => &[
                "write_datastore",
                "delete_entry",
                "increment_entry",
                "delete_datastore",
                "undelete_datastore",
                "snapshot_datastores",
                "write_memory",
                "delete_memory",
                "queue_add",
                "queue_read",
                "queue_discard",
                "flush_memory",
            ],
            Action::Publish => &["publish", "restart_servers"],
            Action::ExecuteLuau => &["execute_luau"],
            Action::Assets => &[
                "upload_asset",
                "update_asset",
                "grant_asset",
                "get_asset",
                "asset_versions",
                "rollback_asset",
                "archive_asset",
                "restore_asset",
            ],
            Action::ReadConfig => &[
                "list_products",
                "get_product",
                "list_passes",
                "get_pass",
                "list_badges",
                "read_settings",
                "list_secrets",
                "place_versions",
                "read_bans",
            ],
            Action::Products => &["create_product", "edit_product", "create_pass", "edit_pass", "edit_badge"],
            Action::Settings => &["edit_settings", "set_secret", "delete_secret"],
            Action::Message => &["publish_message"],
            Action::Bans => &["ban_user", "unban_user"],
            Action::Places | Action::App => &[],
        }
    }

    /// The Open Cloud scopes, any one of which lets a key do some of the action's calls: what the
    /// Rules and Keys pages show. Each call picks its key by the scopes it needs itself.
    pub fn scopes(self) -> Scopes {
        match self {
            Action::ReadData => &[
                ("universe-datastores.objects", "read"),
                ("universe-datastores.objects", "list"),
                ("universe-datastores.control", "list"),
                ("universe-datastores.versions", "list"),
                ("universe-datastores.versions", "read"),
                ("universe.ordered-data-store.scope.entry", "read"),
                ("memory-store.sorted-map", "read"),
            ],
            Action::WriteData => &[
                ("universe-datastores.objects", "create"),
                ("universe-datastores.objects", "update"),
                ("universe-datastores.objects", "delete"),
                ("universe-datastores.control", "delete"),
                ("universe-datastores.control", "snapshot"),
                ("universe.ordered-data-store.scope.entry", "write"),
                ("memory-store.sorted-map", "write"),
                ("memory-store.queue", "add"),
                ("memory-store.queue", "dequeue"),
                ("memory-store.queue", "discard"),
                ("memory-store", "flush"),
            ],
            Action::Publish => &[("universe-places", "write")],
            Action::ExecuteLuau => &[("universe.place.luau-execution-session", "write")],
            Action::Assets => &[("asset", "write"), ("asset", "read"), ("asset-permissions", "write")],
            Action::ReadConfig => &[
                ("developer-product", "read"),
                ("game-pass", "read"),
                ("universe", "write"),
                ("universe.place", "read"),
                ("universe.secret", "read"),
                ("universe.user-restriction", "read"),
            ],
            Action::Products => {
                &[("developer-product", "write"), ("game-pass", "write"), ("legacy-universe.badge", "write")]
            }
            Action::Settings => &[("universe", "write"), ("universe.place", "write"), ("universe.secret", "write")],
            Action::Message => &[("universe-messaging-service", "publish")],
            Action::Bans => &[("universe.user-restriction", "write")],
            Action::Places | Action::App => &[],
        }
    }

    /// Whether it can change the experience: everything but reads and uploads.
    pub fn writes(self) -> bool {
        !matches!(self, Action::ReadData | Action::ReadConfig | Action::Assets)
    }

    /// Whether it acts on no experience: an asset belongs to a user or group, so a key whose scopes
    /// allow uploads does, whatever experiences it reaches.
    pub fn experience_free(self) -> bool {
        self == Action::Assets
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::ReadData => "Read DataStores",
            Action::WriteData => "Write DataStores",
            Action::Publish => "Publish places",
            Action::ExecuteLuau => "Execute Luau",
            Action::Assets => "Manage assets",
            Action::ReadConfig => "Read products and settings",
            Action::Products => "Edit products, passes and badges",
            Action::Settings => "Edit settings and secrets",
            Action::Message => "Message live servers",
            Action::Bans => "Ban players",
            Action::Places => "Edit places",
            Action::App => "Change Hangar",
        }
    }
}

/// The strictest last.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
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
    /// Who the key belongs to on Roblox: "You", a user ("@name") or a group, as Roblox named it
    /// when the key was last checked; the user can rename it.
    pub owner: String,
    /// The Roblox user whose key it is, from introspection. Uploads without a group go to them,
    /// unless the key is a group's. Keys saved before it was kept have none.
    pub user: Option<u64>,
    /// The group that owns the key, from introspection: uploads without a group go to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u64>,
    /// The universes the key reaches. For a key that reaches every experience (`all_universes`),
    /// the games' experiences when it was last checked, for showing.
    pub universes: Vec<u64>,
    /// Roblox says the key reaches every experience of its owner, so games added later too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_universes: bool,
    /// What Roblox lets the key do, from introspection; empty when not known.
    #[serde(default)]
    pub scopes: Vec<Scope>,
    pub expires: Option<SystemTime>,
    pub last_used: Option<SystemTime>,
    /// The names of experiences it reaches, by universe, from Roblox when the key was last
    /// checked. Some may be missing.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub experience_names: BTreeMap<u64, String>,
}

/// One of a key's scopes on Roblox, such as `universe-datastores.objects` with `read`, `update`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Scope {
    pub name: String,
    pub operations: Vec<String>,
    /// The experiences it is limited to; None for every one the key reaches (also for scopes saved
    /// before Hangar kept this).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub universes: Option<Vec<u64>>,
}

/// A key's secret on its way to Credential Manager. Its Debug never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// 16 random hex digits, from the OS-seeded hasher keys std already has.
pub fn random_id() -> String {
    format!("{:016x}", std::collections::hash_map::RandomState::new().build_hasher().finish())
}

impl Key {
    /// Whole days left, or None for a key that does not expire. Zero in its last day and once
    /// expired (see `expired`).
    pub fn days_left(&self, now: SystemTime) -> Option<u64> {
        self.expires.map(|at| at.duration_since(now).unwrap_or_default().as_secs() / 86_400)
    }

    pub fn expired(&self, now: SystemTime) -> bool {
        self.expires.is_some_and(|at| at <= now)
    }

    /// Whether the key reaches `universe`.
    pub fn reaches(&self, universe: u64) -> bool {
        self.all_universes || self.universes.contains(&universe)
    }

    /// Whether the key's scopes on Roblox let it do `action` in some experience; None when Hangar
    /// does not know them. A scope listed without operations counts as having all of them.
    pub fn covers(&self, action: Action) -> Option<bool> {
        self.known().then(|| action.scopes().iter().any(|&scope| self.grants(scope, None)))
    }

    /// Whether the key's scopes let it do `action` in `universe`, as `covers` does. Whether the
    /// key reaches `universe` at all is `reaches`.
    pub fn can(&self, action: Action, universe: u64) -> Option<bool> {
        self.known().then(|| action.scopes().iter().any(|&scope| self.grants(scope, Some(universe))))
    }

    /// Whether the key's scopes grant every one of `scopes` in `universe`; None when Hangar does
    /// not know them.
    pub fn has(&self, scopes: &[(&str, &str)], universe: u64) -> Option<bool> {
        self.known().then(|| scopes.iter().all(|&scope| self.grants(scope, Some(universe))))
    }

    fn known(&self) -> bool {
        !self.scopes.is_empty()
    }

    /// Whether one of the key's scopes grants `(name, operation)`, in `universe` when given.
    fn grants(&self, (name, operation): (&str, &str), universe: Option<u64>) -> bool {
        self.scopes.iter().any(|s| {
            s.name == name
                && (s.operations.is_empty() || s.operations.iter().any(|o| o == operation))
                && universe.is_none_or(|universe| s.universes.as_ref().is_none_or(|ids| ids.contains(&universe)))
        })
    }

    /// The universes it reaches that are none of `account`'s games' experiences.
    pub fn unclaimed<'a>(&'a self, account: &'a Account) -> impl Iterator<Item = u64> + 'a {
        let claimed = |id: &u64| account.workspaces.iter().any(|w| w.experiences.iter().any(|e| e.universe_id == *id));
        self.universes.iter().copied().filter(move |id| !claimed(id))
    }
}

/// A skill: a folder with a SKILL.md, in the game's repo or the user's own folder (see `skills.rs`).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Skill {
    /// Its folder's name; empty until first saved.
    pub file: String,
    pub scope: SkillScope,
    pub name: String,
    pub summary: String,
    /// The instructions agents get.
    pub body: String,
    /// Where it came from on GitHub, for skills imported from there (see `skills::Source`).
    pub source: Option<skills::Source>,
    /// Front matter Hangar doesn't edit, written back as it was.
    pub kept: skills::Kept,
}

/// Where a skill lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SkillScope {
    /// In the game's repo, `.agents/skills`: Hangar hands it to the game's agents.
    #[default]
    Game,
    /// In the user's own `~/.agents/skills`, for every game: agents read it by themselves.
    Global,
}

/// One entry on the agent list: a session's task, or the session itself until it names one (see
/// `Hub` in the app). A session starts with one entry, listed once `started`; each task it names
/// after finishing one is a new entry. Saved as the header line of its jsonl file; its events
/// follow, one per line.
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
    pub events: Events,
    /// Actions the user allowed for the rest of this session, per environment.
    #[serde(default)]
    pub session_allows: Vec<(Action, Env)>,
    /// The folder its session worked in (its MCP client's working directory, or the folder of the
    /// game it named from outside every game folder); the diff sheet reads its changes there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Studio's Output from the agent's lane, oldest first. Runtime only, never saved. Lines are
    /// added with `print`.
    #[serde(skip)]
    pub output: VecDeque<OutputLine>,
    /// How many lines `output` ever took, the ones it let go included, so a snapshot sends the
    /// window only the lines printed since its last one. Runtime only.
    #[serde(skip)]
    pub printed: u64,
    /// The agent started it with the task tool, or asked the user something. Until then the
    /// window never sees it, so a client that only connects lists nowhere; its work so far shows
    /// once it starts.
    #[serde(default = "started")]
    pub started: bool,
    /// The session it belongs to, by the session's first entry, so a session that comes back
    /// after Hangar restarted finds its entries again. None in files from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AgentId>,
    /// Its session is still open, so its Studio changes can be reverted and the session ended even
    /// after the task finished. Runtime only: the host sets it for each snapshot.
    #[serde(skip)]
    pub connected: bool,
}

/// Entries saved before `Agent::started` existed were all listed.
fn started() -> bool {
    true
}

/// How long a connected session's current entry stays at work after the last thing it recorded
/// (see `Workspace::at_work`). An agent's Hangar calls record nearly everything it does in the
/// game; one that sits waiting on the user, or forgot to finish its task, settles after this.
pub const QUIET: Duration = Duration::from_secs(60 * 60);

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
    /// The synced scripts the line names (an error's `Script:12:`, a stack line), as the host
    /// found them; empty for most lines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<ScriptRef>,
}

/// A script an Output line names, found in the files its lane syncs from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRef {
    /// The bytes of the line's text that name it, such as `ServerScriptService.Main:12`.
    pub span: (usize, usize),
    pub file: PathBuf,
    pub line: u32,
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

/// Where the entry is, apart from approvals, which make it Waiting (see `Agent::status`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Running,
    /// The agent finished its task (done or failed); its session may go on to another.
    Done,
    Failed,
    /// Its session ended unfinished: the user ended it, or its MCP client went away.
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

/// The most file names one `EventKind::Changed` holds. A folder with thousands of untracked files
/// would otherwise repeat them all in every event, in the agent's file and in the memory of the
/// host and the window.
pub const CHANGED_NAMES: usize = 200;

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One entry of an agent's activity, and one line of its jsonl file.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Event {
    pub at: SystemTime,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// The session started, or started this task after finishing another.
    Started,
    /// The session came back after Hangar restarted, and the entry its leaving ended runs again.
    Reconnected,
    ReadData {
        store: String,
        env: Env,
    },
    /// What the session changed in its folder: up to `CHANGED_NAMES` file names, how many `more`
    /// there are, and the lines added and removed in all of them.
    Changed {
        files: Vec<String>,
        #[serde(default, skip_serializing_if = "is_zero")]
        more: usize,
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
        error: Option<String>,
    },
    /// A Studio tool call, by its tool name, with what it changed in Studio when it did.
    StudioTool {
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change: Option<StudioChange>,
    },
    /// Luau the agent ran in its lane's Studio; `error` when it failed.
    RanLuau {
        code: String,
        error: Option<String>,
    },
    /// Two-way sync wrote edits made in the agent's lane Studio to its files: one line per file
    /// ("wrote src/shared/Util.luau", "created ...", "deleted ...", "moved a to b"), and the edits
    /// it did not write, with why.
    StudioWrote {
        files: Vec<String>,
        #[serde(default)]
        skipped: Vec<String>,
    },
    /// The agent opened (`open`) or closed its lane `lane` of `place`; `saved` says where closing it
    /// saved what was changed only in its Studio.
    Lane {
        place: String,
        lane: u8,
        open: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved: Option<String>,
    },
    /// The user ended the session.
    Ended,
    /// The agent finished its task, or its MCP client went away.
    Finished {
        finish: Finish,
        summary: Option<String>,
    },
}

/// How an entry ended without the user ending it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    Done,
    Failed,
    /// The MCP client closed HangarMCP, or it died, before the task finished.
    Disconnected,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Approval {
    pub action: Action,
    pub env: Env,
    pub target: String,
    /// The whole call when `target` leaves something out: the Luau, the value written, the file.
    pub detail: Option<String>,
    /// The key Hangar picked, empty when none reaches the experience.
    pub key: String,
    pub state: ApprovalState,
    /// The file it uploads, as it was when the agent asked, for the Inbox to preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<Upload>,
}

/// A file an approval uploads (an asset, or a product's or pass's icon) as it was when the agent
/// asked: what the Inbox previews, and how it tells the file changed since (`changed`).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Upload {
    pub path: PathBuf,
    pub kind: UploadKind,
    pub size: u64,
    /// When it was last written, in ms since the Unix epoch.
    pub modified: u64,
    /// An image's or video's size in pixels, when its header says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixels: Option<(u32, u32)>,
    /// A sound's or video's length in ms, when its header says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_ms: Option<u64>,
    /// Whose it becomes on Roblox, as the approval says it: "your account", a group. None for an
    /// icon, which goes to the experience.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadKind {
    Image,
    Audio,
    Video,
    Model,
    Animation,
}

impl Upload {
    /// `path`'s size and when it was last written, in ms; None when it can't be read.
    pub fn stamp(path: &Path) -> Option<(u64, u64)> {
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
        Some((meta.len(), modified))
    }

    /// Whether the file is no longer what the agent asked to upload: written since, or gone.
    pub fn changed(&self) -> bool {
        Upload::stamp(&self.path) != Some((self.size, self.modified))
    }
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
    /// A running entry that starts now, for a session's client working in `cwd`.
    pub fn start(
        id: AgentId,
        client: String,
        title: String,
        cwd: PathBuf,
        skills: Vec<String>,
        now: SystemTime,
    ) -> Agent {
        Agent {
            id,
            client,
            title,
            goal: String::new(),
            place: String::new(),
            lane: 0,
            studio: Studio::Closed,
            skills,
            phase: Phase::Running,
            events: vec![Event { at: now, kind: EventKind::Started }].into(),
            session_allows: Vec::new(),
            started: false,
            session: Some(id),
            cwd: Some(cwd),
            output: VecDeque::new(),
            printed: 0,
            connected: false,
        }
    }

    /// Denies every approval still waiting.
    pub fn deny_pending(&mut self) {
        let pending: Vec<usize> = self.pending().collect();
        for index in pending {
            self.decide(index, Decision::Deny);
        }
    }

    /// When the entry goes quiet: `QUIET` after the last thing it recorded (see
    /// `Workspace::at_work`).
    pub fn quiet_at(&self) -> Option<SystemTime> {
        Some(self.events.last()?.at + QUIET)
    }

    /// Adds a line of its lane's Studio Output, keeping the newest `kept`.
    pub fn print(&mut self, line: OutputLine, kept: usize) {
        self.output.push_back(line);
        if self.output.len() > kept {
            self.output.drain(..self.output.len() - kept);
        }
        self.printed += 1;
    }

    /// Whether the entry recorded nothing but its start.
    pub fn idle(&self) -> bool {
        self.events.iter().all(|e| matches!(e.kind, EventKind::Started))
    }

    /// Whether an agent is working: running, or waiting on an approval.
    pub fn live(&self) -> bool {
        self.phase == Phase::Running
    }

    /// Only agents not working can be removed: done, failed or ended.
    pub fn removable(&self) -> bool {
        !self.live()
    }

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

    /// Answers the pending approval at `event`. Returns false if there is none there. A change to
    /// Hangar itself is allowed once at most: for the session, an agent could then lift any rule.
    pub fn decide(&mut self, event: usize, decision: Decision) -> bool {
        let Some(Event { kind: EventKind::Approval(approval), .. }) = self.events.get_mut(event) else {
            return false;
        };
        if approval.state != ApprovalState::Pending {
            return false;
        }
        let decision = match (approval.action, decision) {
            (Action::App, Decision::AllowForSession) => Decision::Allow,
            (_, decision) => decision,
        };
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

    /// Takes back what the user allowed for the rest of the session for `action` on `env`. Returns
    /// false if it was not allowed.
    pub fn revoke_allow(&mut self, action: Action, env: Env) -> bool {
        let before = self.session_allows.len();
        self.session_allows.retain(|allow| *allow != (action, env));
        self.session_allows.len() != before
    }

    /// The user ends the session: anything still waiting is denied.
    pub fn end(&mut self, now: SystemTime) {
        self.close(Phase::Ended, EventKind::Ended, now);
    }

    /// The agent finishes its task (done or failed), or its MCP client went away (ended).
    /// Anything still waiting is denied. A finished task keeps its session's Studio and allowances,
    /// since the session goes on; a disconnect closes them.
    pub fn finish(&mut self, finish: Finish, summary: Option<String>, now: SystemTime) {
        let phase = match finish {
            Finish::Done => Phase::Done,
            Finish::Failed => Phase::Failed,
            Finish::Disconnected => Phase::Ended,
        };
        self.close(phase, EventKind::Finished { finish, summary }, now);
    }

    /// The session went away: an unfinished task ends as disconnected, anything still waiting is
    /// denied (a finished task can ask too), and the session's Studio and allowances end. No
    /// longer connected, the entry settles (see `Workspace::at_work`); one that did something is
    /// started, so its work lists under Earlier.
    pub fn leave(&mut self, now: SystemTime) {
        self.started |= !self.idle();
        (self.studio, self.session_allows) = (Studio::Closed, Vec::new());
        if self.live() {
            self.finish(Finish::Disconnected, None, now);
        } else {
            self.deny_pending();
        }
    }

    /// The session came back after Hangar restarted (see `leave`): the entry runs again when its
    /// leaving ended its task, and is at work at once.
    pub fn resume(&mut self, now: SystemTime) {
        let left = matches!(
            self.events.last(),
            Some(Event { kind: EventKind::Finished { finish: Finish::Disconnected, .. }, .. })
        );
        if left {
            self.phase = Phase::Running;
            self.events.push(Event { at: now, kind: EventKind::Reconnected });
        }
    }

    fn close(&mut self, phase: Phase, event: EventKind, now: SystemTime) {
        self.deny_pending();
        self.phase = phase;
        if phase == Phase::Ended {
            self.studio = Studio::Closed;
            self.session_allows.clear();
        }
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

/// An instance's name as the Studio tools write it in a path: "/" and "\" escaped by "\", so the
/// path "StarterGui/Hud/HP\/MP" names "HP/MP" inside Hud.
pub fn path_name(name: &str) -> String {
    name.replace('\\', "\\\\").replace('/', "\\/")
}

/// The parts of an instance path as the Studio tools write it, split at each "/" no "\" escapes,
/// escapes kept: what to compare, or join again with "/". Empty parts are left out.
pub fn path_parts(path: &str) -> Vec<&str> {
    let (mut parts, mut start, mut escaped) = (Vec::new(), 0, false);
    for (at, c) in path.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '/' => {
                parts.push(&path[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&path[start..]);
    parts.retain(|part| !part.is_empty());
    parts
}

/// The instance names an instance path holds (see `path_parts`), escapes undone.
pub fn path_names(path: &str) -> Vec<String> {
    let unescape = |part: &str| {
        let mut name = String::with_capacity(part.len());
        let mut chars = part.chars();
        while let Some(c) = chars.next() {
            name.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
        }
        name
    };
    path_parts(path).into_iter().map(unescape).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_times_read_as_unix_seconds() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2024-02-29T12:30:15Z"), Some(1_709_209_815));
        assert_eq!(parse_time("2024-02-29T12:30:15.904Z"), Some(1_709_209_815), "as Studio's logs write it");
        assert_eq!(parse_time("yesterday"), None);
    }

    #[test]
    fn instance_paths_round_trip_names_with_slashes() {
        let names = ["StarterGui", "HP/MP", "a\\b", "1/2\\"];
        let path = names.map(path_name).join("/");
        assert_eq!(path, "StarterGui/HP\\/MP/a\\\\b/1\\/2\\\\");
        assert_eq!(path_parts(&path), ["StarterGui", "HP\\/MP", "a\\\\b", "1\\/2\\\\"]);
        assert_eq!(path_names(&path), names);
    }

    #[test]
    fn games_saved_before_default_rules_keep_only_what_the_user_changed() {
        // Every rule was saved with the game; here the user had denied publishing on live.
        let mut all = Rules::default();
        all.set(Env::Live, Action::Publish, Rule::Deny);
        let mut old = serde_json::to_value(Account { workspaces: vec![game("MyGame", 1, 2)], ..Account::default() });
        let saved = old.as_mut().unwrap().as_object_mut().unwrap();
        saved.remove("rules");
        saved["workspaces"][0]["rules"] = serde_json::to_value(all).unwrap();
        let mut account: Account = serde_json::from_value(old.unwrap()).unwrap();
        assert_eq!(account.workspaces[0].rules.count(), 1);

        // So the game follows the defaults for the rest, and still does once saved again.
        account.rules.set(Env::Live, Action::Bans, Rule::Allow);
        account.rules.set(Env::Live, Action::Publish, Rule::Allow);
        let again: Account = serde_json::from_value(serde_json::to_value(&account).unwrap()).unwrap();
        let rule = |action| again.workspaces[0].rule(&again.rules, Env::Live, action);
        assert_eq!((rule(Action::Publish), rule(Action::Bans)), (Rule::Deny, Rule::Allow));
        assert_eq!(rule(Action::ExecuteLuau), Rule::Ask, "Luau on live can write");
    }

    #[test]
    fn places_saved_before_sync_modes_sync_with_hangar() {
        let old: Place = serde_json::from_str(r#"{"name": "Lobby", "place_id": 1, "folder": "C:/MyGame"}"#).unwrap();
        assert_eq!(old.mode, SyncMode::Hangar);
        let custom = SyncMode::Custom { command: "tool serve {project} --port {port}".into() };
        let saved = serde_json::to_string(&Place { mode: custom.clone(), ..old }).unwrap();
        assert_eq!(serde_json::from_str::<Place>(&saved).unwrap().mode, custom);
    }

    #[test]
    fn a_places_old_single_id_becomes_the_id_of_the_experience_it_fits() {
        let old = |json: &str| serde_json::from_str::<Place>(json).unwrap();
        let (mut both, mut test_only) = (game("Both", 1, 2), game("TestOnly", 3, 4));
        test_only.set_experience(Env::Live, None);
        both.places.push(old(r#"{"name": "Lobby", "place_id": 10, "folder": "C:/MyGame"}"#));
        test_only.places.push(old(r#"{"name": "Lobby", "place_id": 30, "folder": "C:/MyGame"}"#));
        let mut account =
            Account { keys: vec![], workspaces: vec![both, test_only], next_id: 0, rules: Rules::default() };
        account.migrate();
        assert_eq!(account.workspaces[0].places[0].ids, PlaceIds { live: Some(10), test: None });
        assert_eq!(account.workspaces[1].places[0].ids, PlaceIds { live: None, test: Some(30) });
        let saved = serde_json::to_value(&account.workspaces[0].places[0]).unwrap();
        assert!(saved.get("place_id").is_none(), "only ids is saved: {saved}");

        // Publishing and Luau on an environment reach that environment's place.
        let game = &account.workspaces[0];
        assert_eq!(game.place_in("Lobby", Env::Live).map(|(_, id)| id), Ok(10));
        assert!(game.place_in("Lobby", Env::Test).unwrap_err().contains("no test place ID"));
        assert!(game.place_in("Arena", Env::Live).unwrap_err().contains("No place named Arena"));
        assert_eq!(game.published(&game.places[0]), Some((10, 1)));
        assert_eq!(account.workspaces[1].published(&account.workspaces[1].places[0]), Some((30, 4)));
        // An agent's call that names no experience reaches test, or the only one there is.
        assert_eq!((game.default_env(), account.workspaces[1].default_env()), (Some(Env::Test), Some(Env::Test)));

        // Places saved before the switches are two-way and protected. Protection only holds back
        // files from a live place's Studio.
        let lobby = &game.places[0];
        assert!(lobby.two_way && lobby.protected && !lobby.playtest_sync);
        assert!(game.protects(lobby));
        let test_only = &account.workspaces[1];
        assert!(!test_only.protects(&test_only.places[0]), "a test place is never protected");
        let mut arena = old(r#"{"name": "Arena", "ids": {"live": 11}, "folder": "C:/MyGame", "protected": false}"#);
        assert!(!game.protects(&arena), "the user turned it off");
        arena.set_flag(PlaceFlag::Protected, true);
        assert!(game.protects(&arena));
        let new =
            Place::new("Shop".into(), PlaceIds { live: Some(12), test: None }, "C:/MyGame".into(), SyncMode::Hangar);
        assert!(!new.protected, "a new place starts unprotected, as Settings > Places does");
    }

    fn game(name: &str, live: u64, test: u64) -> Workspace {
        Workspace {
            id: WorkspaceId(live),
            name: name.into(),
            folder: None,
            icon: None,
            group: None,
            experiences: vec![
                Experience { universe_id: live, env: Env::Live },
                Experience { universe_id: test, env: Env::Test },
            ],
            rules: OwnRules::default(),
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
                events: Events::default(),
                session_allows: vec![],
                started: true,
                session: None,
                cwd: None,
                output: VecDeque::new(),
                printed: 0,
                connected: false,
            }],
        }
    }

    fn ask(action: Action, env: Env, target: &str) -> Ask {
        Ask { action, scopes: &action.scopes()[..1], env, target: target.into(), detail: None }
    }

    #[test]
    fn at_work_is_asking_or_a_connected_sessions_newest_entry_that_recorded_something_lately() {
        let (keys, t0) = (vec![key(&[1])], UNIX_EPOCH + Duration::from_secs(1_000_000));
        let minutes = |m: u64| t0 + Duration::from_secs(m * 60);
        let entry = |id: u64, session: u64| Agent {
            session: Some(AgentId(session)),
            connected: true,
            ..Agent::start(AgentId(id), "Codex".into(), "Task".into(), PathBuf::new(), vec![], t0)
        };
        let mut game = game("MyGame", 1, 2);
        // Session 1 finished a task and started the next; session 3 works on its own.
        game.agents = vec![entry(1, 1), entry(2, 1), entry(3, 3)];
        game.agents[0].finish(Finish::Done, None, t0);
        assert_eq!(game.at_work(minutes(1)), [false, true, true], "a finished task settles once the next starts");
        assert_eq!(game.next_quiet(minutes(1)), Some(t0 + QUIET));

        // Session 3 goes away. Session 1 asks, and the approval keeps it listed past `QUIET`.
        game.agents[2].connected = false;
        let Outcome::Asked(event) =
            game.request(1, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), t0)
        else {
            panic!("publishing on live asks by default")
        };
        assert_eq!(game.at_work(minutes(90)), [false, true, false]);

        // Answered, it is quiet: nothing recorded for over an hour, though its task never finished.
        assert!(game.agents[1].decide(event, Decision::Allow));
        assert_eq!(game.at_work(minutes(90)), [false, false, false]);
        assert_eq!(game.next_quiet(minutes(90)), None);
        // Its next call brings it back.
        let call = EventKind::StudioTool { tool: "inspect".into(), change: None };
        game.agents[1].events.push(Event { at: minutes(100), kind: call });
        assert_eq!(game.at_work(minutes(101)), [false, true, false]);

        // A finished task asks too; when its session leaves, the approval is denied and it settles.
        let asked = game.request(0, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), minutes(101));
        assert!(matches!(asked, Outcome::Asked(_)) && game.at_work(minutes(102))[0]);
        game.agents[0].leave(minutes(103));
        assert!(!game.at_work(minutes(104))[0] && game.agents[0].pending().next().is_none());
    }

    fn key(universes: &[u64]) -> Key {
        Key {
            id: "fake".into(),
            name: "Main".into(),
            owner: "You".into(),
            user: None,
            group: None,
            universes: universes.to_vec(),
            all_universes: false,
            scopes: vec![],
            expires: None,
            last_used: None,
            experience_names: BTreeMap::new(),
        }
    }

    fn scope(name: &str, operations: &[&str], universes: Option<Vec<u64>>) -> Scope {
        Scope { name: name.into(), operations: operations.iter().map(|o| o.to_string()).collect(), universes }
    }

    #[test]
    fn the_game_rule_for_the_environment_decides() {
        // One key reaches both games' live experiences but neither test one.
        let (keys, now) = (vec![key(&[1, 3])], SystemTime::now());
        let (mut first, mut second) = (game("First", 1, 2), game("Second", 3, 4));
        first.rules.set(Env::Live, Action::ReadData, Some(Rule::Allow));
        second.rules.set(Env::Live, Action::ReadData, Some(Rule::Deny));
        assert_eq!(
            first.request(0, &keys, &Rules::default(), ask(Action::ReadData, Env::Live, "PlayerData"), now),
            Outcome::Allowed
        );
        assert_eq!(
            second.request(0, &keys, &Rules::default(), ask(Action::ReadData, Env::Live, "PlayerData"), now),
            Outcome::Denied
        );
        assert_eq!(
            first.request(0, &keys, &Rules::default(), ask(Action::ReadData, Env::Test, "PlayerData"), now),
            Outcome::NoKey
        );

        let Outcome::Asked(event) =
            first.request(0, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), now)
        else {
            panic!()
        };
        assert_eq!(first.agents[0].status(), Status::Waiting);
        assert!(first.agents[0].decide(event, Decision::AllowForSession));
        assert!(!first.agents[0].decide(event, Decision::Deny), "an answered approval stays answered");
        assert_eq!(first.agents[0].status(), Status::Running);
        assert_eq!(
            first.request(0, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), now),
            Outcome::Allowed
        );

        // A Deny set later beats the session's allowance, and the user can take an allowance back.
        first.rules.set(Env::Live, Action::Publish, Some(Rule::Deny));
        assert_eq!(
            first.request(0, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), now),
            Outcome::Denied
        );
        first.rules.set(Env::Live, Action::Publish, Some(Rule::Ask));
        assert!(!first.agents[0].revoke_allow(Action::Publish, Env::Test), "only what was allowed");
        assert!(first.agents[0].revoke_allow(Action::Publish, Env::Live));
        assert!(matches!(
            first.request(0, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), now),
            Outcome::Asked(_)
        ));
    }

    #[test]
    fn keys_are_picked_by_the_scopes_a_call_needs_and_expire_at_their_time() {
        const PUBLISH: Scopes = &[("universe-places", "write")];
        const UPDATE: Scopes = &[("universe-datastores.objects", "update")];
        const UPLOAD: Scopes = &[("asset", "write")];
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let scoped = |name: &str, s: &str, operations: &[&str]| Key {
            name: name.into(),
            scopes: vec![scope(s, operations, None)],
            ..key(&[1])
        };
        let data = scoped("Data", "universe-datastores.objects", &["read", "update"]);
        let places = scoped("Places", "universe-places", &["write"]);
        let unknown = Key { name: "Unknown".into(), ..key(&[1]) };
        let keys = vec![data.clone(), unknown.clone(), places.clone()];
        let pick =
            |keys: &[Key], action, scopes: Scopes| pick_key_for(keys, 1, action, scopes, now).map(|k| k.name.clone());
        assert_eq!(pick(&keys, Action::Publish, PUBLISH).as_deref(), Some("Places"), "the key whose scopes grant it");
        assert_eq!(pick(&keys, Action::WriteData, UPDATE).as_deref(), Some("Data"));
        assert_eq!(
            pick(&keys, Action::Assets, UPLOAD).as_deref(),
            Some("Unknown"),
            "then one whose scopes are unknown"
        );
        let reaching = [data.clone(), places.clone()];
        assert_eq!(pick(&reaching, Action::Assets, UPLOAD).as_deref(), Some("Data"), "then any that reaches it");

        // One rule gates products and passes, but each call takes the key for its own system.
        let products = Key {
            expires: Some(now + Duration::from_secs(90 * 86_400)),
            ..scoped("Products", "developer-product", &["read", "write"])
        };
        let both = [products, scoped("Passes", "game-pass", &["read", "write"])];
        assert_eq!(pick(&both, Action::Products, &[("developer-product", "write")]).as_deref(), Some("Products"));
        assert_eq!(pick(&both, Action::Products, &[("game-pass", "write")]).as_deref(), Some("Passes"));

        // An asset key reaches no experience yet uploads for every game; a key Roblox says reaches
        // every experience also reaches games added after it was checked.
        let assets = Key { name: "Assets".into(), scopes: vec![scope("asset", &["read", "write"], None)], ..key(&[]) };
        assert_eq!(pick(&[data.clone(), assets.clone()], Action::Assets, UPLOAD).as_deref(), Some("Assets"));
        assert_eq!(pick(&[assets], Action::Publish, PUBLISH), None, "it reaches no experience");
        let everywhere = Key { all_universes: true, ..places.clone() };
        assert!(pick_key_for(&[everywhere], 9, Action::Publish, PUBLISH, now).is_some());

        // A key works until its expiry, even within its last day.
        let expiring = |secs| Key { expires: Some(now + Duration::from_secs(secs)), ..unknown.clone() };
        assert_eq!(expiring(3_600).days_left(now), Some(0));
        assert!(pick_key(&[expiring(3_600)], 1, now).is_some(), "an hour left still counts");
        assert!(pick_key(&[expiring(0)], 1, now).is_none(), "expired at its time");

        // Of keys that all cover it, the one that lasts longest; one that never expires beats all.
        let lasting = |name: &str, secs| Key {
            name: name.into(),
            expires: Some(now + Duration::from_secs(secs)),
            ..places.clone()
        };
        let (soon, later) = (lasting("Soon", 86_400), lasting("Later", 90 * 86_400));
        assert_eq!(pick(&[soon.clone(), later.clone()], Action::Publish, PUBLISH).as_deref(), Some("Later"));
        assert_eq!(pick(&[soon, later, places.clone()], Action::Publish, PUBLISH).as_deref(), Some("Places"));
    }

    #[test]
    fn coverage_follows_scopes_per_experience_and_flags_gaps() {
        let now = SystemTime::now();
        // Another account's key reaches both experiences but may only publish to the live one.
        let data =
            Key { name: "Data".into(), scopes: vec![scope("universe-datastores.objects", &[], None)], ..key(&[1]) };
        let places = Key {
            name: "Places".into(),
            scopes: vec![scope("universe-places", &["write"], Some(vec![1]))],
            ..key(&[1, 2])
        };
        let keys = vec![data, places];
        let used = |universe, action| coverage(&keys, universe, action, now);
        assert!(matches!(used(1, Action::Publish), Coverage::Covered(k) if k.name == "Places"));
        assert!(matches!(used(1, Action::WriteData), Coverage::Covered(k) if k.name == "Data"), "no operations, all");
        assert!(matches!(used(2, Action::Publish), Coverage::Lacking(k) if k.name == "Places"), "scoped to 1 only");
        assert!(matches!(used(3, Action::Publish), Coverage::NoKey));

        // Gaps are the actions agents may try that no key can do; a denied one is no gap.
        let mut game = game("First", 1, 2);
        game.rules.set(Env::Live, Action::Assets, Some(Rule::Deny));
        let lacking = [
            Action::ExecuteLuau,
            Action::ReadConfig,
            Action::Products,
            Action::Settings,
            Action::Message,
            Action::Bans,
        ];
        assert_eq!(game.gaps(&keys, &Rules::default(), Env::Live, now), lacking);
        assert_eq!(
            game.gaps(&keys, &Rules::default(), Env::Test, now),
            Action::ALL,
            "test only reaches a key without these scopes"
        );
    }

    #[test]
    fn ending_a_session_denies_what_waits() {
        let (keys, now) = (vec![key(&[1])], SystemTime::now());
        let mut game = game("First", 1, 2);
        let Outcome::Asked(event) =
            game.request(0, &keys, &Rules::default(), ask(Action::Publish, Env::Live, "Lobby"), now)
        else {
            panic!()
        };
        game.agents[0].end(now);
        assert_eq!(game.agents[0].status(), Status::Ended);
        let EventKind::Approval(approval) = &game.agents[0].events[event].kind else { panic!() };
        assert_eq!(approval.state, ApprovalState::Denied);
    }

    #[test]
    fn only_agents_not_working_are_removed() {
        let now = SystemTime::now();
        let mut game = game("First", 1, 2);
        let mut next = Agent::start(AgentId(2), "Codex".into(), "Next".into(), "C:/MyGame".into(), vec![], now);
        next.finish(Finish::Done, Some("Shipped".into()), now);
        game.agents.push(next);
        assert_eq!(game.agents[1].status(), Status::Done);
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
    }

    #[test]
    fn ids_are_never_handed_out_twice() {
        let mut account =
            Account { keys: vec![], workspaces: vec![game("A", 7, 8)], next_id: 0, rules: Rules::default() };
        // Past every id in use (workspace 7, agent 1), then counting up.
        assert_eq!(account.next_id(), 8);
        assert_eq!(account.next_id(), 9);
        account.workspaces.clear();
        assert_eq!(account.next_id(), 10, "a removed workspace's id is not reused");

        // A hand-edited id at u64::MAX: ids wrap to 1 instead of to 0, skipping those in use.
        let mut edited = Account {
            keys: vec![],
            workspaces: vec![game("B", u64::MAX, 2)],
            next_id: u64::MAX - 1,
            rules: Rules::default(),
        };
        assert_eq!(edited.next_id(), u64::MAX - 1);
        assert_eq!(edited.next_id(), 2, "workspace u64::MAX and agent 1 are in use");
        assert_eq!(edited.next_id(), 3);
    }
}

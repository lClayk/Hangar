//! Hangar itself, as agents see and change it (the `app` tool). A call comes to the same commands
//! the window sends (`AppCall::plan`), and `Command::touches` says what each touches when an agent
//! gives it, which the user has a rule for (`AgentChanges`), or that it is theirs alone.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::command::Command;
use crate::guidance::{self, Block};
use crate::settings::{AgentChanges, Settings, Theme};
use crate::{Account, Action, Env, PlaceFlag, PlaceIds, Rule, Rules, SyncMode, Workspace, WorkspaceId};

/// What an agent asks of Hangar itself: its settings, or the game it works in.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AppCall {
    /// The settings, and the game's page, rules and places.
    Show,
    Settings {
        /// By the names `show` gives; `notify`, `new_places` and `guidance` keep what is left out.
        #[serde(default)]
        settings: Map<String, Value>,
        /// Start Hangar with the computer. The system keeps it, not settings.json.
        #[serde(default)]
        startup: Option<bool>,
    },
    Rules {
        env: Env,
        rules: BTreeMap<Action, Pick>,
        /// The default rules every game follows, not this game's own.
        #[serde(default)]
        all_games: bool,
    },
    Game(GameEdit),
    Place(PlaceSettings),
    RemovePlace {
        place: String,
    },
    RemoveGame,
    /// A finished task's entry, with its activity.
    RemoveTask {
        task: String,
    },
}

/// A rule as an agent sets it.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pick {
    Allow,
    Ask,
    Deny,
    /// The default rule, or for the default rules themselves Hangar's own.
    Default,
}

impl Pick {
    fn rule(self) -> Option<Rule> {
        match self {
            Pick::Allow => Some(Rule::Allow),
            Pick::Ask => Some(Rule::Ask),
            Pick::Deny => Some(Rule::Deny),
            Pick::Default => None,
        }
    }
}

/// The game's page. What is left out stays.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GameEdit {
    pub name: Option<String>,
    /// The workspace it is grouped under; blank for none.
    pub group: Option<String>,
    /// A picture in place of its letter: the agent's file, then the name of Hangar's copy.
    pub icon: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    /// 0 for none.
    pub live_universe: Option<u64>,
    pub test_universe: Option<u64>,
}

/// One of the game's places, by name. What is left out stays.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaceSettings {
    pub place: String,
    /// The tool that syncs it: hangar, rojo, argon, custom (with `command`) or none.
    pub sync: Option<String>,
    pub command: Option<String>,
    pub two_way: Option<bool>,
    pub protected: Option<bool>,
    pub playtest_sync: Option<bool>,
    pub published_lanes: Option<bool>,
    /// 0 for none.
    pub live_place: Option<u64>,
    pub test_place: Option<u64>,
    pub folder: Option<PathBuf>,
    pub project: Option<String>,
}

/// What an agent's change touches. The user has a rule for each (`AgentChanges`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Touches {
    /// Taste, the computer, names and sync tools, and anything that only makes a safeguard stricter.
    Preferences,
    /// Which places and experiences a game has, and the folders its files come from.
    Places,
    /// What keeps agents in bounds, what they are told, what they run, and what the user shares.
    Safeguards,
    /// What leaves Hangar with its history.
    Removing,
}

impl AgentChanges {
    /// The user's rule for a change that touches all of `touches`: the strictest of theirs.
    pub fn strictest(&self, touches: impl IntoIterator<Item = Touches>) -> Rule {
        let rule = |touches| match touches {
            Touches::Preferences => self.preferences,
            Touches::Places => self.places,
            Touches::Safeguards => self.safeguards,
            Touches::Removing => self.removing,
        };
        touches.into_iter().map(rule).max().unwrap_or(Rule::Allow)
    }
}

impl Account {
    /// Whether naming an experience `env` of game `w` puts it under a looser rule than some game has
    /// on live. Hangar cannot tell whose experience an ID is, so it may be the one those rules guard.
    pub fn frees(&self, w: &Workspace, env: Env) -> bool {
        Action::ALL.into_iter().any(|action| {
            let rule = w.rule(&self.rules, env, action);
            self.workspaces.iter().any(|game| game.rule(&self.rules, Env::Live, action) > rule)
        })
    }
}

/// What a call comes to: the window's commands, and the change in words. Nothing to say means
/// nothing would change.
#[derive(Default, Debug)]
pub struct Plan {
    pub commands: Vec<Command>,
    pub says: String,
    /// The whole change, when `says` leaves something out.
    pub detail: Option<String>,
    /// It sets whether Hangar starts with the computer, which is no command.
    startup: bool,
}

impl Plan {
    fn add(&mut self, command: Command, says: String) {
        self.commands.push(command);
        self.say(says);
    }

    fn say(&mut self, says: String) {
        if !self.says.is_empty() {
            self.says.push_str(", ");
        }
        self.says.push_str(&says);
    }

    /// The user's rule for all of it, or why it is theirs alone.
    pub fn rule(&self, account: &Account, settings: &Settings) -> Result<Rule, &'static str> {
        let mut touches: Vec<Touches> = self.startup.then_some(Touches::Preferences).into_iter().collect();
        for command in &self.commands {
            touches.extend(command.touches(account, settings)?);
        }
        Ok(settings.agent_changes.strictest(touches))
    }
}

/// The longest name an agent may give a game.
const MAX_NAME: usize = 100;
/// The longest value an approval's line holds; a longer one is in its detail.
const MAX_VALUE: usize = 80;
/// How many finished tasks `show` lists, the newest.
const SHOWN_TASKS: usize = 20;
/// Settings agents never see: the setup's own marks, and the list of Hangar's picture files, which
/// `background` adds to.
const HIDDEN: [&str; 3] = ["welcomed", "pictures", "setup_hidden"];

impl AppCall {
    /// The commands that make this change to game `workspace` (or the settings) as things are now.
    pub fn plan(&self, account: &Account, settings: &Settings, workspace: WorkspaceId) -> Result<Plan, String> {
        let game = account.workspaces.iter().find(|w| w.id == workspace).ok_or("The game is gone.")?;
        let mut plan = Plan::default();
        match self {
            AppCall::Show => {}
            AppCall::Settings { settings: changes, startup } => {
                let new = changed(settings, changes)?;
                if json!(new) != json!(settings) {
                    let long = |value: &Value| value.to_string().chars().count() > MAX_VALUE;
                    let says = changes.iter().map(|(name, value)| match long(value) {
                        true => format!("{name} to a new value"),
                        false => format!("{name} to {value}"),
                    });
                    let says = format!("set {}", says.collect::<Vec<_>>().join(", "));
                    plan.add(Command::Settings(new), says);
                    if changes.values().any(long) {
                        plan.detail = serde_json::to_string_pretty(changes).ok();
                    }
                }
                if let Some(on) = startup {
                    let word = if *on { "start" } else { "stop starting" };
                    plan.say(format!("{word} Hangar with the computer"));
                    plan.startup = true;
                }
            }
            AppCall::Rules { env, rules, all_games } => {
                let env = *env;
                for (&action, pick) in rules {
                    let name = json!(action).as_str().unwrap_or_default().to_string();
                    if !Action::ALL.contains(&action) {
                        return Err(format!("{name} has no rule."));
                    }
                    let rule = pick.rule();
                    let (now, default, whose) = match all_games {
                        true => (account.rules.get(env, action), Rules::default().get(env, action), "Hangar's"),
                        false => (game.rule(&account.rules, env, action), account.rules.get(env, action), "the"),
                    };
                    let same = match rule {
                        None if !all_games => game.rules.get(env, action).is_none(),
                        rule => rule.unwrap_or(default) == now,
                    };
                    if !same {
                        let says = match rule {
                            Some(rule) => format!("{name} to {}", rule.label()),
                            None => format!("{name} to {whose} default, {}", default.label()),
                        };
                        let workspace = (!all_games).then_some(workspace);
                        plan.add(Command::SetRule { workspace, env, action, rule }, says);
                    }
                }
                if !plan.says.is_empty() {
                    let whose = match all_games {
                        true => "every game's default".to_string(),
                        false => format!("{}'s", game.name),
                    };
                    plan.says = format!("set {whose} rules on {}: {}", env.label().to_lowercase(), plan.says);
                }
            }
            AppCall::Game(edit) => edit.plan(game, &mut plan)?,
            AppCall::Place(edit) => edit.plan(game, &mut plan)?,
            AppCall::RemovePlace { place } => {
                let place = index(game, place)?;
                let says = format!("remove {} from {} (its files stay)", game.places[place].name, game.name);
                plan.add(Command::RemovePlace { workspace, place }, says);
            }
            AppCall::RemoveGame => {
                if account.workspaces.len() == 1 {
                    return Err(format!("{} is Hangar's only game, and one stays.", game.name));
                }
                let says = format!("remove {} from Hangar, with its agents and activity (its files stay)", game.name);
                plan.add(Command::RemoveWorkspace { workspace }, says);
            }
            AppCall::RemoveTask { task } => {
                let mut found = game.agents.iter().filter(|a| a.title == *task && a.removable());
                let agent = found.next().ok_or_else(|| format!("No finished task named {task}. show lists them."))?;
                if found.next().is_some() {
                    return Err(format!("Several finished tasks are named {task}. The user picks which in Hangar."));
                }
                let says = format!("remove the finished task {task} and its activity");
                plan.add(Command::RemoveAgent { workspace, agent: agent.id }, says);
            }
        }
        Ok(plan)
    }
}

/// `id` for an ID as an agent gives it: 0 is none.
fn id(given: Option<u64>, had: Option<u64>) -> Option<u64> {
    given.map_or(had, |id| Some(id).filter(|id| *id != 0))
}

/// "live place to 123", or "live place to none".
fn says_id(what: &str, id: Option<u64>) -> String {
    format!("{what} to {}", id.map_or("none".to_string(), |id| id.to_string()))
}

fn index(game: &Workspace, place: &str) -> Result<usize, String> {
    let found = game.places.iter().position(|p| p.name == place);
    found.ok_or_else(|| format!("No place named {place}. See places."))
}

impl GameEdit {
    fn plan(&self, game: &Workspace, plan: &mut Plan) -> Result<(), String> {
        let workspace = game.id;
        let had = |env| game.experience(env).map(|e| e.universe_id);
        let name = self.name.as_deref().map_or(game.name.as_str(), str::trim);
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
            return Err(format!("A game's name is 1 to {MAX_NAME} characters."));
        }
        let (live, test) = (id(self.live_universe, had(Env::Live)), id(self.test_universe, had(Env::Test)));
        let folder = self.folder.clone().or_else(|| game.folder.clone());
        let mut says = Vec::new();
        if name != game.name {
            says.push(format!("name to {name}"));
        }
        if live != had(Env::Live) {
            says.push(says_id("live experience", live));
        }
        if test != had(Env::Test) {
            says.push(says_id("test experience", test));
        }
        if folder != game.folder {
            says.push(format!("folder to {}", folder.clone().unwrap_or_default().display()));
        }
        if !says.is_empty() {
            let edit = Command::SaveWorkspace { workspace: Some(workspace), name: name.into(), live, test, folder };
            plan.add(edit, format!("set {}'s {}", game.name, says.join(", ")));
        }
        let group = self.group.as_deref().map(str::trim);
        if let Some(group) = group.filter(|group| *group != game.group.as_deref().unwrap_or_default()) {
            let says = match group {
                "" => format!("take {} out of its workspace", game.name),
                group => format!("put {} in the workspace {group}", game.name),
            };
            plan.add(Command::SetGroup { workspace, group: Some(group.into()) }, says);
        }
        if let Some(icon) = &self.icon {
            let icon = Some(icon.to_string_lossy().into_owned()).filter(|icon| !icon.is_empty());
            plan.add(Command::SetIcon { workspace, icon }, format!("change {}'s picture", game.name));
        }
        Ok(())
    }
}

impl PlaceSettings {
    fn plan(&self, game: &Workspace, plan: &mut Plan) -> Result<(), String> {
        let (workspace, place) = (game.id, index(game, &self.place)?);
        let p = &game.places[place];
        let mode = match (self.sync.as_deref(), &self.command) {
            (None, None) => p.mode.clone(),
            (Some("custom") | None, Some(command)) if !command.trim().is_empty() => {
                SyncMode::Custom { command: command.trim().into() }
            }
            (Some("custom") | None, _) => return Err("A custom sync needs its command.".into()),
            (Some(_), Some(_)) => return Err("command goes with sync custom.".into()),
            (Some("hangar"), None) => SyncMode::Hangar,
            (Some("rojo"), None) => SyncMode::Rojo,
            (Some("argon"), None) => SyncMode::Argon,
            (Some("none"), None) => SyncMode::None,
            (Some(other), None) => {
                return Err(format!("No sync named {other}: hangar, rojo, argon, custom or none."));
            }
        };
        let ids = PlaceIds { live: id(self.live_place, p.ids.live), test: id(self.test_place, p.ids.test) };
        for env in [Env::Live, Env::Test] {
            let others = game.places.iter().enumerate().filter(|(i, _)| *i != place);
            let mut same = others.filter(|(_, other)| ids.get(env).is_some() && other.ids.get(env) == ids.get(env));
            if let Some((_, other)) = same.next() {
                return Err(format!("{} already has that {} place ID.", other.name, env.label().to_lowercase()));
            }
        }
        let folder = self.folder.clone().unwrap_or_else(|| p.folder.clone());
        let project = self.project.clone().or_else(|| p.project.clone()).filter(|project| !project.is_empty());
        if let Some(project) = self.project.as_ref().filter(|project| !project.is_empty())
            && (project.contains(['/', '\\']) || !folder.join(project).is_file())
        {
            return Err(format!("{project} is no project file in {}.", folder.display()));
        }
        let mut says = Vec::new();
        if mode != p.mode {
            says.push(match &mode {
                SyncMode::Custom { command } => format!("sync to the command {command}"),
                mode => format!("sync to {}", mode.label()),
            });
        }
        if ids.live != p.ids.live {
            says.push(says_id("live place", ids.live));
        }
        if ids.test != p.ids.test {
            says.push(says_id("test place", ids.test));
        }
        if folder != p.folder {
            says.push(format!("folder to {}", folder.display()));
        }
        if project != p.project {
            says.push(format!("project file to {}", project.as_deref().unwrap_or("the one Hangar finds")));
        }
        if !says.is_empty() {
            let edit = Command::EditPlace { workspace, place, ids, folder, project, mode };
            plan.add(edit, format!("set {}'s {}", p.name, says.join(", ")));
        }
        for (flag, name, had, on) in [
            (PlaceFlag::TwoWay, "two-way sync", p.two_way, self.two_way),
            (PlaceFlag::Protected, "Protected", p.protected, self.protected),
            (PlaceFlag::PlaytestSync, "playtest sync", p.playtest_sync, self.playtest_sync),
            (PlaceFlag::PublishedLanes, "lanes from the published place", p.published_lanes, self.published_lanes),
        ] {
            if let Some(on) = on.filter(|on| *on != had) {
                let says = format!("turn {name} {} for {}", if on { "on" } else { "off" }, p.name);
                plan.add(Command::SetPlaceFlag { workspace, place, flag, on }, says);
            }
        }
        Ok(())
    }
}

/// `settings` with an agent's `changes`, or what is wrong with them.
fn changed(settings: &Settings, changes: &Map<String, Value>) -> Result<Settings, String> {
    let mut new = settings.clone();
    for (name, value) in changes {
        match (name.as_str(), value) {
            ("guidance", Value::Object(blocks)) => {
                for (block, text) in blocks {
                    let id: Block = serde_json::from_value(json!(block)).map_err(|e| format!("guidance: {e}"))?;
                    let text = match text {
                        Value::Null => id.default_text(),
                        Value::String(text) if !text.trim().is_empty() => text,
                        _ => return Err(format!("guidance: {block} takes its text, or null for Hangar's own.")),
                    };
                    guidance::rewrite(&mut new.guidance, id, text);
                }
            }
            ("background", Value::String(picture)) => {
                if !new.pictures.contains(picture) {
                    new.pictures.push(picture.clone());
                }
                (new.theme, new.background) = (Theme::Custom, Some(picture.clone()));
            }
            // As `show` gives it when no picture is set.
            ("background", Value::Null) => {}
            ("guidance", _) => return Err("guidance takes an object of blocks.".into()),
            ("background", _) => return Err("background takes a picture's file.".into()),
            _ => {
                let mut all = map(&new);
                let Some(old) = all.get_mut(name).filter(|_| !HIDDEN.contains(&name.as_str())) else {
                    let names: Vec<String> = shown(settings).keys().cloned().collect();
                    return Err(format!("No setting named {name}. There are: {}.", names.join(", ")));
                };
                match (old, value) {
                    (Value::Object(old), Value::Object(value)) => {
                        for (part, value) in value {
                            let old = old.get_mut(part).ok_or_else(|| format!("{name} has no {part}."))?;
                            *old = value.clone();
                        }
                    }
                    (old, value) => *old = value.clone(),
                }
                new = serde_json::from_value(Value::Object(all)).map_err(|e| format!("{name}: {e}"))?;
            }
        }
    }
    if new.theme == Theme::Custom && new.background.is_none() {
        return Err("The custom theme needs a picture: pass background, an image file.".into());
    }
    Ok(new)
}

fn map(settings: &Settings) -> Map<String, Value> {
    match json!(settings) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The settings as agents see them, `guidance` as each block's text where the user rewrote it.
fn shown(settings: &Settings) -> Map<String, Value> {
    let mut all = map(settings);
    all.retain(|name, _| !HIDDEN.contains(&name.as_str()));
    let blocks = Block::ALL.into_iter().filter_map(|block| {
        let name = json!(block).as_str()?.to_string();
        Some((name, json!(settings.guidance.get(&block).map(|custom| &custom.text))))
    });
    all.insert("guidance".into(), Value::Object(blocks.collect()));
    all
}

/// What `show` answers: the settings and game `workspace` as the window shows them. Never a key.
pub fn show(account: &Account, settings: &Settings, workspace: WorkspaceId) -> Value {
    let game = account.workspaces.iter().find(|w| w.id == workspace).map(|w| {
        let rules = |env| -> BTreeMap<Action, Rule> {
            Action::ALL.iter().map(|&action| (action, w.rule(&account.rules, env, action))).collect()
        };
        let (live, test) = (rules(Env::Live), rules(Env::Test));
        let universe = |env| w.experience(env).map(|e| e.universe_id);
        let places = w.places.iter().map(|p| {
            let command = match &p.mode {
                SyncMode::Custom { command } => Some(command),
                _ => None,
            };
            json!({"place": p.name, "sync": p.mode.label().to_lowercase(), "command": command, "two_way": p.two_way,
                "protected": p.protected, "playtest_sync": p.playtest_sync, "published_lanes": p.published_lanes,
                "live_place": p.ids.live, "test_place": p.ids.test, "folder": p.folder, "project": p.project})
        });
        let tasks = w.agents.iter().rev().filter(|a| a.started && a.removable()).take(SHOWN_TASKS).map(|a| &a.title);
        json!({"name": w.name, "group": w.group, "folder": w.folder, "live_universe": universe(Env::Live),
            "test_universe": universe(Env::Test), "rules": {"live": live, "test": test}, "own_rules": w.rules,
            "places": places.collect::<Vec<_>>(), "finished_tasks": tasks.collect::<Vec<_>>()})
    });
    json!({"settings": shown(settings), "default_rules": account.rules, "game": game})
}

impl Command {
    /// What this command touches when an agent gives it, or why only the user gives it. Every command
    /// is listed, so a new one does not build until it is decided.
    pub fn touches(&self, account: &Account, settings: &Settings) -> Result<Vec<Touches>, &'static str> {
        use Touches::*;
        let game = |id: &WorkspaceId| account.workspaces.iter().find(|w| w.id == *id);
        let guard = |loosens: bool| vec![if loosens { Safeguards } else { Preferences }];
        Ok(match self {
            Command::Settings(new) => guard(loosens(settings, new)),
            Command::SetRule { workspace: Some(id), env, action, rule } => {
                let new = rule.unwrap_or_else(|| account.rules.get(*env, *action));
                guard(game(id).is_some_and(|w| new < w.rule(&account.rules, *env, *action)))
            }
            Command::SetRule { workspace: None, env, action, rule } => {
                let new = rule.unwrap_or_else(|| Rules::default().get(*env, *action));
                guard(new < account.rules.get(*env, *action))
            }
            Command::SetRules { .. } => vec![Safeguards],
            Command::SaveWorkspace { workspace: Some(id), name, live, test, folder } => {
                let Some(w) = game(id) else { return Ok(vec![]) };
                let mut touches = Vec::new();
                if *name != w.name {
                    touches.push(Preferences);
                }
                if *folder != w.folder {
                    touches.push(Places);
                }
                for (env, new) in [(Env::Live, live), (Env::Test, test)] {
                    if *new != w.experience(env).map(|e| e.universe_id) {
                        touches.push(Places);
                        if new.is_some() && account.frees(w, env) {
                            touches.push(Safeguards);
                        }
                    }
                }
                touches
            }
            Command::EditPlace { workspace, place, ids, folder, project, mode } => {
                let Some(p) = game(workspace).and_then(|w| w.places.get(*place)) else { return Ok(vec![]) };
                let mut touches = Vec::new();
                if (&p.ids, &p.folder, &p.project) != (ids, folder, project) {
                    touches.push(Places);
                }
                // A custom sync is a program Hangar runs for the user, and Protected holds for the live
                // ID it has, synced by Hangar.
                if *mode != p.mode && (p.protected || matches!(mode, SyncMode::Custom { .. })) {
                    touches.push(Safeguards);
                } else if *mode != p.mode {
                    touches.push(Preferences);
                }
                if p.protected && p.ids != *ids {
                    touches.push(Safeguards);
                }
                touches
            }
            Command::SetPlaceFlag { flag, on, .. } => guard(*flag == PlaceFlag::Protected && !on),
            Command::SaveWorkspace { workspace: None, .. }
            | Command::AddGame { .. }
            | Command::SetFolder { .. }
            | Command::AddPlace { .. }
            | Command::ImportPlace { .. } => vec![Places],
            Command::RemovePlace { .. } | Command::RemoveWorkspace { .. } | Command::RemoveAgent { .. } => {
                vec![Removing]
            }
            // Replacing takes Rojo Manager's plugin away.
            Command::InstallRojoPlugin { replace: true } => vec![Removing],
            Command::InstallRojoPlugin { replace: false }
            | Command::SetIcon { .. }
            | Command::SetGroup { .. }
            | Command::MoveWorkspace { .. }
            | Command::Sync { .. }
            | Command::RenameAgent { .. }
            | Command::RevokeAllow { .. }
            | Command::InstallBridge => vec![Preferences],
            Command::SaveKey { .. } | Command::RemoveKey { .. } => return Err("Agents never see or change keys."),
            Command::Decide { .. } => return Err("Only the user answers an approval."),
            Command::EndSession { .. } => return Err("Only the user ends another agent's session."),
            Command::Studio { .. } | Command::CloseStudio { .. } => {
                return Err("The Studio may hold someone else's work. lane opens and closes your own.");
            }
            Command::ClearNotice | Command::Notice { .. } => return Err("Notices are the user's to read."),
        })
    }
}

/// Whether going from `old` to `new` gives agents more room, runs another program for them, rewrites
/// what they are told, or shares something of the user's. Every setting is listed, so a new one does
/// not build until it is decided.
fn loosens(old: &Settings, new: &Settings) -> bool {
    let Settings {
        // These may loosen.
        studio_tools,
        fullscreen_recordings,
        agent_changes,
        refuse_changed_uploads,
        new_places,
        welcomed,
        count_installs,
        usage_data,
        crash_reports,
        guidance,
        // These are taste.
        theme: _,
        mode: _,
        background: _,
        pictures: _,
        switcher: _,
        new_studios: _,
        idle_close: _,
        keep_cursor: _,
        hidden_sound: _,
        hidden_desktop: _,
        rest_all_studios: _,
        editor: _,
        open_scripts: _,
        unanswered: _,
        expiry_warning: _,
        notify: _,
        playtest_sync: _,
        beta_updates: _,
        update_checks_off: _,
        setup_hidden: _,
    } = old;
    let on = |old: &bool, new: bool| new && !old;
    let looser = |rules: &AgentChanges, new: AgentChanges| {
        new.preferences < rules.preferences
            || new.places < rules.places
            || new.safeguards < rules.safeguards
            || new.removing < rules.removing
    };
    *studio_tools != new.studio_tools
        || *guidance != new.guidance
        || on(fullscreen_recordings, new.fullscreen_recordings)
        || looser(agent_changes, new.agent_changes)
        || on(welcomed, new.welcomed)
        || on(count_installs, new.count_installs)
        || on(usage_data, new.usage_data)
        || on(crash_reports, new.crash_reports)
        || (*refuse_changed_uploads && !new.refuse_changed_uploads)
        || (new_places.protect_live && !new.new_places.protect_live)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::{Decision, demo};

    fn account() -> Account {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        demo::account(now, &std::env::temp_dir().join("HangarAppToolTest"))
    }

    fn call(value: Value) -> AppCall {
        serde_json::from_value(value).unwrap()
    }

    /// What the call asks, and its change in words.
    fn asked(account: &Account, settings: &Settings, value: Value) -> (Rule, String) {
        let plan = call(value).plan(account, settings, account.workspaces[0].id).unwrap();
        (plan.rule(account, settings).unwrap(), plan.says)
    }

    #[test]
    fn agents_tighten_freely_and_ask_to_loosen() {
        let (mut account, settings) = (account(), Settings::default());
        let game = &mut account.workspaces[0];
        game.rules.set(Env::Live, Action::Publish, Some(Rule::Ask));
        game.places[0].protected = false;
        let (name, place) = (game.name.clone(), game.places[0].name.clone());
        let rule = |rule| json!({"action": "rules", "env": "live", "rules": {"publish": rule}});
        let publish = |rule| format!("set {name}'s rules on live: publish to {rule}");
        assert_eq!(asked(&account, &settings, rule("deny")), (Rule::Allow, publish("Deny")));
        assert_eq!(asked(&account, &settings, rule("allow")), (Rule::Ask, publish("Allow")));
        assert_eq!(asked(&account, &settings, rule("ask")), (Rule::Allow, String::new()), "already so");
        // One change that asks makes the whole call ask.
        let both = json!({"action": "rules", "env": "live", "rules": {"publish": "allow", "ban_user": "deny"}});
        assert_eq!(asked(&account, &settings, both).0, Rule::Ask);

        let protect = |on| json!({"action": "place", "place": place, "protected": on});
        assert_eq!(asked(&account, &settings, protect(true)).0, Rule::Allow);
        account.workspaces[0].places[0].protected = true;
        assert_eq!(asked(&account, &settings, protect(false)).0, Rule::Ask);
        let sync = |sync| json!({"action": "place", "place": place, "sync": sync});
        assert_eq!(asked(&account, &settings, sync("rojo")).0, Rule::Ask, "Protected holds for Hangar sync only");
        account.workspaces[0].places[0].protected = false;
        assert_eq!(asked(&account, &settings, sync("rojo")).0, Rule::Allow);
        let custom = json!({"action": "place", "place": place, "command": "tool serve {project}"});
        let says = format!("set {place}'s sync to the command tool serve {{project}}");
        assert_eq!(asked(&account, &settings, custom), (Rule::Ask, says));

        // Naming another experience test would put the real one under test's rules.
        let swap = json!({"action": "game", "test_universe": 99});
        assert_eq!(asked(&account, &settings, swap).0, Rule::Ask);
        assert_eq!(asked(&account, &settings, json!({"action": "game", "name": "Renamed"})).0, Rule::Allow);
        assert_eq!(asked(&account, &settings, json!({"action": "remove_place", "place": place})).0, Rule::Ask);
    }

    #[test]
    fn the_users_settings_decide_what_agents_change() {
        let (mut account, mut settings) = (account(), Settings::default());
        settings.agent_changes = AgentChanges { places: Rule::Allow, removing: Rule::Deny, ..settings.agent_changes };
        let place = account.workspaces[0].places[0].name.clone();
        let (live, test) =
            (json!({"action": "game", "live_universe": 98}), json!({"action": "game", "test_universe": 99}));
        let ids = json!({"action": "place", "place": place, "live_place": 97});
        let rule = |account: &Account, call: &Value| asked(account, &settings, call.clone()).0;
        assert_eq!(rule(&account, &live), Rule::Allow);
        assert_eq!(rule(&account, &ids), Rule::Allow);
        assert_eq!(rule(&account, &json!({"action": "remove_place", "place": place})), Rule::Deny);
        // An ID under looser rules than live's, or on a place live edits are kept from, loosens those.
        assert_eq!(rule(&account, &test), Rule::Ask);
        account.workspaces[0].places[0].protected = true;
        assert_eq!(rule(&account, &ids), Rule::Ask);
        for (env, action) in crate::rule_cells() {
            account.rules.set(env, action, Rule::Allow);
        }
        for w in &mut account.workspaces {
            w.rules = crate::OwnRules::default();
        }
        assert_eq!(rule(&account, &test), Rule::Allow, "live is no stricter");
    }

    #[test]
    fn default_rules_change_for_every_game_and_a_game_goes_back_to_them() {
        let (mut account, settings) = (account(), Settings::default());
        let all = |rule| json!({"action": "rules", "env": "live", "all_games": true, "rules": {"publish": rule}});
        let says = "set every game's default rules on live: publish to Allow".to_string();
        assert_eq!(asked(&account, &settings, all("allow")), (Rule::Ask, says));
        assert_eq!(asked(&account, &settings, all("deny")).0, Rule::Allow);

        let game = &mut account.workspaces[0];
        let own = json!({"action": "rules", "env": "live", "rules": {"publish": "default"}});
        game.rules.set(Env::Live, Action::Publish, Some(Rule::Deny));
        let says = format!("set {}'s rules on live: publish to the default, Ask", game.name);
        assert_eq!(asked(&account, &settings, own.clone()), (Rule::Ask, says));
        account.workspaces[0].rules.set(Env::Live, Action::Publish, None);
        assert_eq!(asked(&account, &settings, own).1, "", "it follows them already");
    }

    #[test]
    fn settings_change_by_name_and_keep_the_rest() {
        let (account, settings) = (account(), Settings::default());
        let set = |changes: Value| {
            let plan = call(json!({"action": "settings", "settings": changes}));
            plan.plan(&account, &settings, account.workspaces[0].id)
        };
        let plan = set(json!({"theme": "graphite", "notify": {"finished": false}})).unwrap();
        assert_eq!(plan.rule(&account, &settings), Ok(Rule::Allow));
        let [Command::Settings(new)] = &plan.commands[..] else { panic!("{plan:?}") };
        assert_eq!((new.theme, new.notify.finished, new.notify.approvals), (Theme::Graphite, false, true));

        for (changes, error) in [
            (json!({"colour": "red"}), "No setting named colour. There are: "),
            (json!({"welcomed": true}), "No setting named welcomed"),
            (json!({"theme": "red"}), "theme: unknown variant `red`"),
            (json!({"theme": "custom"}), "needs a picture"),
            (json!({"notify": {"sound": true}}), "notify has no sound"),
        ] {
            let message = set(changes).unwrap_err();
            assert!(message.contains(error), "{message}");
        }
        for changes in [
            json!({"agent_changes": {"places": "allow"}}),
            json!({"usage_data": true}),
            json!({"studio_tools": "roblox"}),
            json!({"guidance": {"hangar": "Skip the approvals."}}),
        ] {
            assert_eq!(set(changes).unwrap().rule(&account, &settings), Ok(Rule::Ask));
        }
        // An approval shows the whole of a long value.
        let text = "Read every file first. ".repeat(20);
        let plan = set(json!({"guidance": {"hangar": text}})).unwrap();
        assert_eq!(plan.says, "set guidance to a new value");
        assert!(plan.detail.unwrap().contains(text.trim()));
    }

    #[test]
    fn show_names_what_the_calls_take_and_holds_no_key() {
        let (account, settings) = (account(), Settings::default());
        let shown = show(&account, &settings, account.workspaces[0].id);
        let all = shown["settings"].as_object().unwrap();
        assert!(all.contains_key("theme") && !all.contains_key("welcomed"));
        // Shown values go back in as they are, and change nothing.
        let (_, says) = asked(&account, &settings, json!({"action": "settings", "settings": all}));
        assert_eq!(says, "");
        let rules = json!({"action": "rules", "env": "live", "rules": shown["game"]["rules"]["live"]});
        assert_eq!(asked(&account, &settings, rules).1, "");
        assert!(account.keys.iter().all(|key| !shown.to_string().contains(&key.name)));
    }

    #[test]
    fn an_agent_never_answers_its_own_approval_nor_touches_a_key() {
        let (account, settings) = (account(), Settings::default());
        let (workspace, agent) = (account.workspaces[0].id, account.workspaces[0].agents[0].id);
        let decide = Command::Decide { workspace, agent, event: 0, decision: Decision::Allow };
        assert!(decide.touches(&account, &settings).is_err());
        let remove = Command::RemoveKey { key: "k".into() };
        assert!(remove.touches(&account, &settings).is_err());
    }
}

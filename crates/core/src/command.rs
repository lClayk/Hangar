//! Every change the window makes, as one serde enum. The window applies a command to its own copy
//! of the account at once, so the page follows the click, and sends it to the host. The host
//! applies it to the real account, saves what `apply` says changed, and makes the side effects the
//! window cannot: key secrets in Credential Manager, the places engine, revoking sessions. The
//! host's next snapshot then replaces the window's copy.

use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{
    Account, Action, Agent, AgentId, Decision, Env, Key, Place, PlaceFlag, PlaceIds, Rule, RulePreset, Rules, Secret,
    Settings, Studio, SyncMode, Workspace, WorkspaceId,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    /// Adds the key, or replaces the one with its id (keeping when it was last used). A `secret`
    /// is new: the host stores it in Credential Manager before the key is listed.
    SaveKey {
        key: Key,
        secret: Option<Secret>,
    },
    RemoveKey {
        key: String,
    },
    /// Edits a workspace, or adds one when `workspace` is None.
    SaveWorkspace {
        workspace: Option<WorkspaceId>,
        name: String,
        live: Option<u64>,
        test: Option<u64>,
        folder: Option<PathBuf>,
    },
    /// Adds a game for the live experience `live`, named `name`, with places as `AddPlace` adds them,
    /// each (name, live place ID, folder): a Rojo Manager import's projects of an experience no game
    /// has. One command, so the places reach the game the command made.
    AddGame {
        name: String,
        live: u64,
        /// Name, live place ID, folder and chosen project file (see `Place::project`).
        places: Vec<(String, u64, PathBuf, Option<String>)>,
        mode: SyncMode,
        two_way: bool,
        protected: bool,
    },
    /// The last workspace stays.
    RemoveWorkspace {
        workspace: WorkspaceId,
    },
    SetFolder {
        workspace: WorkspaceId,
        folder: PathBuf,
    },
    /// Shows the picture saved as `icon` in the data folder in place of the game's letter; None
    /// goes back to the letter.
    SetIcon {
        workspace: WorkspaceId,
        icon: Option<String>,
    },
    /// Puts the game in the workspace `group`, or in none. The name is trimmed, blank is none, and
    /// a name another game's workspace has in other letter case takes that one's spelling.
    SetGroup {
        workspace: WorkspaceId,
        group: Option<String>,
    },
    /// Moves the game to where game `to` is: just before it when coming from below, just after it
    /// when from above. A drag in the sidebar; games are listed in this order.
    MoveWorkspace {
        workspace: WorkspaceId,
        to: WorkspaceId,
    },
    /// Sets a rule of the game's own, or with None goes back to the default rule. Without a
    /// workspace, sets the default itself (None: Hangar's own).
    SetRule {
        workspace: Option<WorkspaceId>,
        env: Env,
        action: Action,
        rule: Option<Rule>,
    },
    /// Sets the rules a preset names, the game's or the default ones, or with None goes back as
    /// `SetRule` does.
    SetRules {
        workspace: Option<WorkspaceId>,
        preset: Option<RulePreset>,
    },
    /// A place whose name the workspace already has is numbered ("Lobby 2"). Built by
    /// `NewPlaces::add`, so its switches come from the user's defaults.
    AddPlace {
        workspace: WorkspaceId,
        name: String,
        ids: PlaceIds,
        folder: PathBuf,
        project: Option<String>,
        mode: SyncMode,
        two_way: bool,
        protected: bool,
    },
    /// Edits a place; its name stays, since lanes and agents know it by name.
    EditPlace {
        workspace: WorkspaceId,
        place: usize,
        ids: PlaceIds,
        folder: PathBuf,
        /// The project file it syncs from (see `Place::project`); None lets discovery pick.
        project: Option<String>,
        mode: SyncMode,
    },
    RemovePlace {
        workspace: WorkspaceId,
        place: usize,
    },
    /// Turns one of a place's switches on or off (two-way sync, protected, playtest sync); the
    /// host passes it on to the engine, for the place and its lanes.
    SetPlaceFlag {
        workspace: WorkspaceId,
        place: usize,
        flag: PlaceFlag,
        on: bool,
    },
    /// Makes a project in `folder` (missing or empty) from the place open in the Studio whose
    /// bridge is `studio` (see `Snapshot::open`), then adds it as the place `name`. The host only;
    /// it adds the place once the files are written.
    ImportPlace {
        workspace: WorkspaceId,
        studio: u64,
        name: String,
        folder: PathBuf,
    },
    /// Starts or stops the place's sync. The host's engine only; its state comes back in snapshots.
    Sync {
        workspace: WorkspaceId,
        place: usize,
        on: bool,
    },
    RenameAgent {
        workspace: WorkspaceId,
        agent: AgentId,
        title: String,
    },
    /// Only an agent that is not working is removed.
    RemoveAgent {
        workspace: WorkspaceId,
        agent: AgentId,
    },
    Decide {
        workspace: WorkspaceId,
        agent: AgentId,
        event: usize,
        decision: Decision,
    },
    /// Ends the session an entry belongs to, working or finished: the host revokes its tools and
    /// closes its lane's Studio.
    EndSession {
        workspace: WorkspaceId,
        agent: AgentId,
    },
    /// Takes back the "Allow for session" the user gave the agent for `action` on `env`.
    RevokeAllow {
        workspace: WorkspaceId,
        agent: AgentId,
        action: Action,
        env: Env,
    },
    /// Dismisses the host's notice. The host only.
    ClearNotice,
    /// A problem the window ran into, such as a skill file it could not write: the host shows it
    /// as its notice. The host only.
    Notice {
        message: String,
    },
    /// Shows, hides or closes a lane's Studio; lane 0 shown opens the place's own. The host's engine
    /// only. `confirmed`: the user agreed to what that loses, a playtest its Studio opening again
    /// ends, or what Hangar could not save there as it last closed (see `LaneStudio`).
    Studio {
        workspace: WorkspaceId,
        place: String,
        lane: u8,
        studio: Studio,
        #[serde(default)]
        confirmed: bool,
    },
    /// Asks the Studio whose bridge is `studio` (see `Snapshot::open`) to close as its own close
    /// button does, whoever opened it. The host's engine only.
    CloseStudio {
        studio: u64,
    },
    /// The settings the host acts on changed; the window has saved them.
    Settings(Settings),
    /// Builds and installs Hangar's Studio bridge plugin. The host only; how it went comes back in
    /// snapshots.
    InstallBridge,
    /// Download Rojo's plugin, add HangarRojo, and install it, so Rojo connects by itself. Rojo
    /// Manager's Rojo plugin is removed for it only with `replace`.
    InstallRojoPlugin {
        replace: bool,
    },
}

/// What `Command::apply` changed, so the host saves exactly that.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Applied {
    /// Nothing in the account changed, or the command no longer applies.
    Nothing,
    /// account.json.
    Account,
    /// This agent's file, and account.json with it (a new agent takes an id).
    Agent(WorkspaceId, AgentId),
    /// These agents' files go; account.json changed too.
    Removed(Vec<AgentId>),
}

/// Sets the rule of a game, or the account's (see `Command::SetRule`).
fn set_rule(
    account: &mut Account,
    workspace: Option<WorkspaceId>,
    env: Env,
    action: Action,
    rule: Option<Rule>,
) -> Applied {
    match workspace {
        Some(id) => {
            let Some(w) = account.workspaces.iter_mut().find(|w| w.id == id) else { return Applied::Nothing };
            w.rules.set(env, action, rule);
        }
        None => account.rules.set(env, action, rule.unwrap_or_else(|| Rules::default().get(env, action))),
    }
    Applied::Account
}

impl Command {
    /// Makes the command's change to `account`. Commands that name something gone do nothing.
    pub fn apply(&self, account: &mut Account, now: SystemTime) -> Applied {
        let workspace = |account: &mut Account, id: WorkspaceId| account.workspaces.iter().position(|w| w.id == id);
        match self {
            Command::SaveKey { key, .. } => {
                match account.keys.iter_mut().find(|k| k.id == key.id) {
                    Some(existing) => *existing = Key { last_used: existing.last_used, ..key.clone() },
                    None => account.keys.push(key.clone()),
                }
                Applied::Account
            }
            Command::RemoveKey { key } => {
                account.keys.retain(|k| &k.id != key);
                Applied::Account
            }
            Command::SaveWorkspace { workspace: Some(id), name, live, test, folder } => {
                let Some(w) = account.workspaces.iter_mut().find(|w| w.id == *id) else { return Applied::Nothing };
                w.name = name.clone();
                w.set_experience(Env::Live, *live);
                w.set_experience(Env::Test, *test);
                if w.folder != *folder {
                    w.folder = folder.clone();
                    w.reload_skills();
                }
                Applied::Account
            }
            Command::SaveWorkspace { workspace: None, name, live, test, folder } => {
                let id = WorkspaceId(account.next_id());
                let mut new = Workspace::new(id, name.clone(), *live, *test);
                new.folder = folder.clone();
                new.reload_skills();
                account.workspaces.push(new);
                Applied::Account
            }
            Command::AddGame { name, live, places, mode, two_way, protected } => {
                let mut game = Workspace::new(WorkspaceId(account.next_id()), name.clone(), Some(*live), None);
                for (place, id, folder, project) in places {
                    let taken: Vec<String> = game.places.iter().map(|p| p.name.clone()).collect();
                    let ids = PlaceIds { live: Some(*id), test: None };
                    let new = Place::new(crate::unique_name(place, &taken), ids, folder.clone(), mode.clone());
                    game.places.push(Place {
                        two_way: *two_way,
                        protected: *protected,
                        project: project.clone(),
                        ..new
                    });
                }
                game.reload_skills();
                account.workspaces.push(game);
                Applied::Account
            }
            Command::RemoveWorkspace { workspace: id } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let removed = account.workspaces.remove(index);
                Applied::Removed(removed.agents.iter().map(|a| a.id).collect())
            }
            Command::SetFolder { workspace: id, folder } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let w = &mut account.workspaces[index];
                w.folder = Some(folder.clone());
                w.reload_skills();
                Applied::Account
            }
            Command::SetIcon { workspace: id, icon } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                account.workspaces[index].icon = icon.clone();
                Applied::Account
            }
            Command::SetGroup { workspace: id, group } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let group = group.as_deref().map(str::trim).filter(|g| !g.is_empty());
                let group = group.map(|g| {
                    let lower = g.to_lowercase();
                    let others = account.workspaces.iter().enumerate().filter(|(i, _)| *i != index);
                    let known =
                        others.filter_map(|(_, w)| w.group.as_ref()).find(|known| known.to_lowercase() == lower);
                    known.cloned().unwrap_or(g.to_string())
                });
                if account.workspaces[index].group == group {
                    return Applied::Nothing;
                }
                account.workspaces[index].group = group;
                Applied::Account
            }
            Command::MoveWorkspace { workspace: id, to } => {
                let (Some(from), Some(to)) = (workspace(account, *id), workspace(account, *to)) else {
                    return Applied::Nothing;
                };
                if from == to {
                    return Applied::Nothing;
                }
                let game = account.workspaces.remove(from);
                account.workspaces.insert(to, game);
                Applied::Account
            }
            Command::SetRule { workspace, env, action, rule } => set_rule(account, *workspace, *env, *action, *rule),
            Command::SetRules { workspace, preset } => {
                let mut applied = Applied::Nothing;
                for (env, action) in crate::rule_cells() {
                    let rule = preset.map(|preset| preset.rule(env, action));
                    // What the preset says nothing of stays.
                    if rule != Some(None) {
                        applied = set_rule(account, *workspace, env, action, rule.flatten());
                    }
                }
                applied
            }
            Command::AddPlace { workspace: id, name, ids, folder, project, mode, two_way, protected } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let places = &mut account.workspaces[index].places;
                let taken: Vec<String> = places.iter().map(|p| p.name.clone()).collect();
                let place = Place::new(crate::unique_name(name, &taken), *ids, folder.clone(), mode.clone());
                places.push(Place { two_way: *two_way, protected: *protected, project: project.clone(), ..place });
                Applied::Account
            }
            Command::EditPlace { workspace: id, place, ids, folder, project, mode } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let Some(p) = account.workspaces[index].places.get_mut(*place) else { return Applied::Nothing };
                (p.ids, p.folder, p.project, p.mode) = (*ids, folder.clone(), project.clone(), mode.clone());
                Applied::Account
            }
            Command::RemovePlace { workspace: id, place } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let places = &mut account.workspaces[index].places;
                if *place >= places.len() {
                    return Applied::Nothing;
                }
                places.remove(*place);
                Applied::Account
            }
            Command::SetPlaceFlag { workspace: id, place, flag, on } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let Some(p) = account.workspaces[index].places.get_mut(*place) else { return Applied::Nothing };
                p.set_flag(*flag, *on);
                Applied::Account
            }
            Command::RenameAgent { workspace: id, agent, title } => with_agent(account, *id, *agent, |a| {
                a.title = title.clone();
                true
            }),
            Command::RemoveAgent { workspace: id, agent } => {
                let Some(index) = workspace(account, *id) else { return Applied::Nothing };
                let w = &mut account.workspaces[index];
                let Some(position) = w.agents.iter().position(|a| a.id == *agent) else { return Applied::Nothing };
                match w.remove_agent(position) {
                    Some(removed) => Applied::Removed(vec![removed.id]),
                    None => Applied::Nothing,
                }
            }
            Command::Decide { workspace: id, agent, event, decision } => {
                with_agent(account, *id, *agent, |a| a.decide(*event, *decision))
            }
            Command::EndSession { workspace: id, agent } => with_agent(account, *id, *agent, |a| {
                let live = a.live();
                if live {
                    a.end(now);
                }
                live
            }),
            Command::RevokeAllow { workspace: id, agent, action, env } => {
                with_agent(account, *id, *agent, |a| a.revoke_allow(*action, *env))
            }
            Command::Sync { .. }
            | Command::ImportPlace { .. }
            | Command::ClearNotice
            | Command::Notice { .. }
            | Command::Studio { .. }
            | Command::CloseStudio { .. }
            | Command::Settings(_)
            | Command::InstallBridge
            | Command::InstallRojoPlugin { .. } => Applied::Nothing,
        }
    }
}

/// Runs `change` on the agent; it answers whether it changed anything.
fn with_agent(
    account: &mut Account,
    workspace: WorkspaceId,
    agent: AgentId,
    change: impl FnOnce(&mut Agent) -> bool,
) -> Applied {
    let found = account
        .workspaces
        .iter_mut()
        .find(|w| w.id == workspace)
        .and_then(|w| w.agents.iter_mut().find(|a| a.id == agent));
    match found.map(change) {
        Some(true) => Applied::Agent(workspace, agent),
        _ => Applied::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{Action, ApprovalState, Env, EventKind, NewPlaces, NewStudios, Phase, SyncTool, demo};

    fn account() -> (Account, SystemTime) {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        (demo::account(now, &std::env::temp_dir().join("HangarCommandTest")), now)
    }

    #[test]
    fn commands_name_things_by_id_and_say_what_to_save() {
        let (mut account, now) = account();
        let first = account.workspaces[0].id;
        let agent = account.workspaces[0].agents[0].id;
        let rename = Command::RenameAgent { workspace: first, agent, title: "Fix the shop door".into() };
        assert_eq!(rename.apply(&mut account, now), Applied::Agent(first, agent));
        assert_eq!(account.workspaces[0].agents[0].title, "Fix the shop door");

        // A removed workspace's agents go with it, and a command naming it does nothing after.
        let second = account.workspaces[1].id;
        let remove = Command::RemoveWorkspace { workspace: first };
        let ids: Vec<AgentId> = account.workspaces[0].agents.iter().map(|a| a.id).collect();
        assert_eq!(remove.apply(&mut account, now), Applied::Removed(ids));
        assert_eq!(account.workspaces[0].id, second);
        let rule = Command::SetRule {
            workspace: Some(first),
            env: Env::Live,
            action: Action::Publish,
            rule: Some(Rule::Deny),
        };
        assert_eq!(rule.apply(&mut account, now), Applied::Nothing);

        let ids = PlaceIds { live: Some(1), test: None };
        // A name the workspace has, in any case, is numbered: two worktrees of one game share a folder name.
        let add = NewPlaces::default().add(second, "main".into(), ids, "C:/MyGame-2".into(), None, None);
        assert_eq!(add.apply(&mut account, now), Applied::Account);
        assert_eq!(account.workspaces[0].places.last().unwrap().name, "main 2");
    }

    #[test]
    fn games_follow_the_default_rules_until_they_set_their_own() {
        let (mut account, now) = account();
        let (first, second) = (account.workspaces[0].id, account.workspaces[1].id);
        let set = |account: &mut Account, workspace, rule| {
            let (env, action) = (Env::Live, Action::Publish);
            assert_eq!(Command::SetRule { workspace, env, action, rule }.apply(account, now), Applied::Account);
        };
        let publish = |account: &Account, env| {
            let rule = |w: usize| account.workspaces[w].rule(&account.rules, env, Action::Publish);
            (rule(0), rule(1))
        };
        set(&mut account, Some(first), Some(Rule::Deny));
        // The default moves the other game only, even after it once said the same as the first's own.
        set(&mut account, None, Some(Rule::Deny));
        let all = Command::SetRules { workspace: None, preset: Some(RulePreset::AllowAll) };
        assert_eq!(all.apply(&mut account, now), Applied::Account);
        assert_eq!(publish(&account, Env::Live), (Rule::Deny, Rule::Allow));
        set(&mut account, Some(first), None);
        assert_eq!(publish(&account, Env::Live), (Rule::Allow, Rule::Allow));

        // A live preset says nothing of test, so the game still follows the default there.
        let lock = Command::SetRules { workspace: Some(second), preset: Some(RulePreset::LockDownLive) };
        lock.apply(&mut account, now);
        assert_eq!(publish(&account, Env::Live), (Rule::Allow, Rule::Deny));
        assert_eq!(account.workspaces[1].rules.get(Env::Test, Action::Publish), None);
        Command::SetRules { workspace: Some(second), preset: None }.apply(&mut account, now);
        assert_eq!(account.workspaces[1].rules.count(), 0);
    }

    #[test]
    fn a_game_joins_a_workspace_by_name() {
        let (mut account, now) = account();
        let (my_game, obby) = (account.workspaces[0].id, account.workspaces[1].id);
        let set = |workspace, group: &str| Command::SetGroup { workspace, group: Some(group.into()) };
        // Other letter case and spaces join the workspace MyGame is in, under its spelling. Obby
        // Rush was the last game in Prototypes, so that workspace is gone.
        assert_eq!(set(obby, " main ").apply(&mut account, now), Applied::Account);
        assert_eq!(account.workspaces[1].group.as_deref(), Some("Main"));
        assert_eq!(set(obby, "Main").apply(&mut account, now), Applied::Nothing, "already there");
        assert_eq!(account.groups(), ["Main"]);
        // A blank name leaves every workspace.
        assert_eq!(set(obby, "  ").apply(&mut account, now), Applied::Account);
        assert_eq!(account.workspaces[1].group, None);
        Command::SetGroup { workspace: my_game, group: None }.apply(&mut account, now);
        assert_eq!(account.groups(), ["Main"], "Tycoon Tower is still in it");
    }

    #[test]
    fn a_dragged_game_takes_the_place_of_the_one_it_lands_on() {
        let (mut account, now) = account();
        let ids = |account: &Account| account.workspaces.iter().map(|w| w.id).collect::<Vec<_>>();
        let [a, b, c] = ids(&account)[..] else { panic!("the demo has three games") };
        let to = |workspace, to| Command::MoveWorkspace { workspace, to };
        // Down lands after the target, up before it.
        assert_eq!(to(a, b).apply(&mut account, now), Applied::Account);
        assert_eq!(ids(&account), [b, a, c]);
        assert_eq!(to(c, b).apply(&mut account, now), Applied::Account);
        assert_eq!(ids(&account), [c, b, a]);
        assert_eq!(to(c, c).apply(&mut account, now), Applied::Nothing, "onto itself");
        assert_eq!(to(c, WorkspaceId(999)).apply(&mut account, now), Applied::Nothing, "a game that is gone");
    }

    #[test]
    fn a_new_place_starts_with_the_users_defaults() {
        let (mut account, now) = account();
        let workspace = account.workspaces[0].id;
        let ids = PlaceIds { live: Some(123456), test: None };
        let mine = NewPlaces { sync: SyncTool::Argon, two_way: false, protect_live: false };
        assert_eq!(
            mine.add(workspace, "Docks".into(), ids, "C:/MyGame/Docks".into(), None, None).apply(&mut account, now),
            Applied::Account
        );
        let docks = account.workspaces[0].places.last().unwrap();
        assert_eq!((&docks.mode, docks.two_way, docks.protected), (&SyncMode::Argon, false, false));
        assert!(!account.workspaces[0].protects(docks), "a live place starts unprotected when the user says so");

        // A tool the folder asked for wins over the default; the switches still come from it.
        let add = mine.add(workspace, "Harbor".into(), ids, "C:/MyGame/Harbor".into(), None, Some(SyncMode::Rojo));
        add.apply(&mut account, now);
        let harbor = account.workspaces[0].places.last().unwrap();
        assert_eq!((&harbor.mode, harbor.two_way), (&SyncMode::Rojo, false));

        NewPlaces::default()
            .add(workspace, "Market".into(), ids, "C:/MyGame/Market".into(), None, None)
            .apply(&mut account, now);
        let market = account.workspaces[0].places.last().unwrap();
        assert!(market.two_way && !market.protected && market.mode == SyncMode::Hangar, "files reach a new live place");
    }

    #[test]
    fn deciding_and_ending_change_only_a_working_agent() {
        let (mut account, now) = account();
        let workspace = account.workspaces[0].id;
        // The demo's shop agent waits on an approval to publish.
        let (agent, event) = {
            let (index, event) = account.workspaces[0].pending().next().unwrap();
            (account.workspaces[0].agents[index].id, event)
        };
        let decide = Command::Decide { workspace, agent, event, decision: Decision::Allow };
        assert_eq!(decide.apply(&mut account, now), Applied::Agent(workspace, agent));
        assert_eq!(decide.apply(&mut account, now), Applied::Nothing, "an answered approval stays answered");
        let end = Command::EndSession { workspace, agent };
        assert_eq!(end.apply(&mut account, now), Applied::Agent(workspace, agent));
        assert_eq!(end.apply(&mut account, now), Applied::Nothing, "an ended agent stays ended");
        let ended = account.workspaces[0].agents.iter().find(|a| a.id == agent).unwrap();
        assert_eq!(ended.phase, Phase::Ended);
        let EventKind::Approval(approval) = &ended.events[event].kind else { panic!() };
        assert_eq!(approval.state, ApprovalState::Allowed);
    }

    #[test]
    fn commands_cross_the_pipe() {
        let command = Command::Settings(Settings { new_studios: NewStudios::Hidden, ..Settings::default() });
        let back: Command = serde_json::from_str(&serde_json::to_string(&command).unwrap()).unwrap();
        let Command::Settings(settings) = back else { panic!() };
        assert_eq!(settings.new_studios, NewStudios::Hidden);
    }
}

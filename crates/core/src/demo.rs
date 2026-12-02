//! A made-up account, seeded on the first launch (see `Store::seed`) and by About's Reset demo
//! data. Its games' folders sit in the data folder's `demo`, so their skills are real files and each
//! place has a small real Rojo project (`write_projects`) that syncs as it is.

use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::*;

fn mins(now: SystemTime, minutes: u64) -> SystemTime {
    now - Duration::from_secs(minutes * 60)
}

fn days(now: SystemTime, days: u64) -> SystemTime {
    now + Duration::from_secs(days * 86_400 + 3_600)
}

fn line(at: SystemTime, level: Level, text: &str) -> OutputLine {
    OutputLine { at, level, text: text.into(), refs: Vec::new() }
}

fn skill(name: &str, summary: &str) -> Skill {
    Skill {
        file: String::new(),
        name: name.into(),
        summary: summary.into(),
        body: format!("{summary}.\n"),
        source: None,
    }
}

/// A place whose project folder is inside the game's folder.
fn place(game: &Path, name: &str, place_id: u64) -> Place {
    Place::new(name.into(), PlaceIds { live: Some(place_id), test: None }, game.join(name), SyncMode::Hangar)
}

/// Writes a minimal Rojo project into every demo place's folder: a project file and one server
/// script. Only folders inside `folders` (the data folder's `demo`) are written.
pub fn write_projects(account: &Account, folders: &Path) -> io::Result<()> {
    let places = account.workspaces.iter().flat_map(|w| &w.places);
    for place in places.filter(|p| p.folder.starts_with(folders)) {
        let scripts = place.folder.join("src").join("server");
        std::fs::create_dir_all(&scripts)?;
        let project = serde_json::json!({
            "name": place.name,
            "tree": {
                "$className": "DataModel",
                "ServerScriptService": {"$className": "ServerScriptService", "Server": {"$path": "src/server"}},
            },
        });
        std::fs::write(place.folder.join("default.project.json"), serde_json::to_string_pretty(&project)?)?;
        std::fs::write(scripts.join("Main.server.luau"), format!("print(\"{} started\")\n", place.name))?;
    }
    Ok(())
}

const MY_GAME_LIVE: u64 = 1_111_111;
const MY_GAME_TEST: u64 = 2_222_222;
const OBBY_LIVE: u64 = 3_333_333;
const OBBY_TEST: u64 = 4_444_444;

fn scope(name: &str, operations: &[&str]) -> Scope {
    Scope { name: name.into(), operations: operations.iter().map(|op| op.to_string()).collect() }
}

/// Whether `key` reaches the demo's experiences and nothing else.
pub fn only_reaches_demo(key: &Key) -> bool {
    let demo = [MY_GAME_LIVE, MY_GAME_TEST, OBBY_LIVE, OBBY_TEST];
    !key.universes.is_empty() && key.universes.iter().all(|id| demo.contains(id))
}

/// The demo account, its games' folders under `folders`. The demo keys have no secrets.
pub fn account(now: SystemTime, folders: &Path) -> Account {
    // One key reaches both games' live experiences and MyGame's test one; Obby Rush's test
    // experience has no key yet.
    let keys = vec![
        Key {
            id: random_id(),
            name: "Main key".into(),
            owner: "You".into(),
            user: None,
            universes: vec![MY_GAME_LIVE, MY_GAME_TEST, OBBY_LIVE],
            scopes: vec![
                scope("universe-datastores.objects", &["read", "update"]),
                scope("universe-places", &["write"]),
            ],
            expires: Some(days(now, 120)),
            last_used: Some(mins(now, 11)),
        },
        Key {
            id: random_id(),
            name: "Test automation".into(),
            owner: "You".into(),
            user: None,
            universes: vec![MY_GAME_TEST],
            scopes: vec![scope("universe.place.luau-execution-session", &["write"])],
            expires: Some(days(now, 74)),
            last_used: Some(mins(now, 60 * 26)),
        },
    ];
    let mut my_game = my_game(now, &folders.join("MyGame"));
    my_game.request(
        0,
        &keys,
        Ask { action: Action::Publish, env: Env::Live, target: "Lobby".into(), detail: None },
        now,
    );
    Account { workspaces: vec![my_game, obby(&folders.join("Obby Rush"))], keys, next_id: 6 }
}

fn experiences(live: u64, test: u64) -> Vec<Experience> {
    vec![Experience { universe_id: live, env: Env::Live }, Experience { universe_id: test, env: Env::Test }]
}

fn my_game(now: SystemTime, folder: &Path) -> Workspace {
    let shop = Agent {
        id: AgentId(3),
        client: "Codex".into(),
        title: "Shop purchase fix".into(),
        goal: "New players get ProductNotFound when buying the starter pack. Find why and fix it, then test \
               a purchase in a 2-player playtest."
            .into(),
        place: "Lobby".into(),
        lane: 1,
        studio: Studio::Hidden,
        skills: vec!["roblox-brain".into(), "UI".into(), "Data".into()],
        phase: Phase::Running,
        events: vec![
            Event { at: mins(now, 14), kind: EventKind::Started },
            Event { at: mins(now, 11), kind: EventKind::ReadData { store: "PlayerData".into(), env: Env::Live } },
            Event {
                at: mins(now, 4),
                kind: EventKind::Changed {
                    files: vec!["server/Shop.luau".into(), "shared/Products.luau".into()],
                    added: 22,
                    removed: 10,
                },
            },
            Event { at: mins(now, 3), kind: EventKind::Playtest { players: 2, result: "purchase succeeded".into() } },
        ],
        session_allows: vec![],
        cwd: None,
        output: vec![
            line(mins(now, 3), Level::Output, "Shop loaded 12 products"),
            line(mins(now, 3), Level::Output, "Player1 joined"),
            line(
                mins(now, 3),
                Level::Warning,
                "Infinite yield possible on ReplicatedStorage:WaitForChild(\"Remotes\")",
            ),
            line(mins(now, 2), Level::Info, "Purchase granted: StarterPack"),
        ],
    };

    let lobby_ui = Agent {
        id: AgentId(4),
        client: "Claude Code".into(),
        title: "Lobby UI pass".into(),
        goal: "Tighten the lobby HUD spacing on phones and make the play button the clear first action.".into(),
        place: "Lobby".into(),
        lane: 2,
        studio: Studio::Shown,
        skills: vec!["roblox-brain".into(), "UI".into()],
        phase: Phase::Running,
        events: vec![
            Event { at: mins(now, 32), kind: EventKind::Started },
            Event {
                at: mins(now, 6),
                kind: EventKind::Changed { files: vec!["client/Hud.luau".into()], added: 41, removed: 18 },
            },
        ],
        session_allows: vec![],
        cwd: None,
        output: vec![],
    };

    let migration = Agent {
        id: AgentId(5),
        client: "Codex".into(),
        title: "Data migration test".into(),
        goal: "Run the v3 inventory migration against the test universe and report any players it would break.".into(),
        place: "Arena".into(),
        lane: 0,
        studio: Studio::Hidden,
        skills: vec!["roblox-brain".into(), "Data".into()],
        phase: Phase::Done,
        events: vec![
            Event { at: mins(now, 95), kind: EventKind::Started },
            Event { at: mins(now, 90), kind: EventKind::ReadData { store: "Inventory".into(), env: Env::Test } },
            Event {
                at: mins(now, 70),
                kind: EventKind::Playtest { players: 1, result: "migration kept all 214 items".into() },
            },
        ],
        session_allows: vec![],
        cwd: None,
        output: vec![],
    };

    let mut rules = Rules::default();
    rules.set(Env::Live, Action::ReadData, Rule::Allow);
    rules.set(Env::Live, Action::Products, Rule::Deny);
    Workspace {
        id: WorkspaceId(1),
        name: "MyGame".into(),
        experiences: experiences(MY_GAME_LIVE, MY_GAME_TEST),
        folder: Some(folder.into()),
        rules,
        places: vec![place(folder, "Lobby", 123456), place(folder, "Arena", 234567), place(folder, "Tutorial", 345678)],
        skills: vec![
            skill("roblox-brain", "Roblox engine, Luau and Rojo basics every agent needs"),
            skill("house-style", "This game's naming, folder layout and code conventions"),
            skill("UI", "Building responsive Roblox UI from authored templates"),
            skill("Data", "DataStore schemas, session locking and migrations"),
            skill("Building", "Maps, props and lighting through Studio tools"),
        ],
        agents: vec![shop, lobby_ui, migration],
    }
}

fn obby(folder: &Path) -> Workspace {
    Workspace {
        id: WorkspaceId(2),
        name: "Obby Rush".into(),
        experiences: experiences(OBBY_LIVE, OBBY_TEST),
        folder: Some(folder.into()),
        rules: Rules::default(),
        places: vec![place(folder, "Main", 456789)],
        skills: vec![skill("roblox-brain", "Roblox engine, Luau and Rojo basics every agent needs")],
        agents: vec![],
    }
}

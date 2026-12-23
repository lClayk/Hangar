//! A made-up account, for tests, test windows and screenshots (see `Store::seed`). Its games' folders sit in
//! the data folder's `demo`, so their skills are real files and each place has a small real Rojo
//! project (`write_projects`) that syncs as it is.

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
    Skill { name: name.into(), summary: summary.into(), body: format!("{summary}.\n"), ..Skill::default() }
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
const TYCOON_LIVE: u64 = 5_555_555;
const TYCOON_TEST: u64 = 6_666_666;
/// An experience the main key reaches that is none of the demo's games.
const TOWER_LIVE: u64 = 7_777_777;

fn scope(name: &str, operations: &[&str]) -> Scope {
    Scope { name: name.into(), operations: operations.iter().map(|op| op.to_string()).collect(), universes: None }
}

fn names(names: &[(u64, &str)]) -> BTreeMap<u64, String> {
    names.iter().map(|(id, name)| (*id, name.to_string())).collect()
}

/// The demo account, its games' folders under `folders`. The demo keys have no secrets.
pub fn account(now: SystemTime, folders: &Path) -> Account {
    // One key reaches every game's live experience, MyGame's test one and an experience that is
    // no game yet. A group's key overlaps it on Obby Rush live with other scopes. Obby Rush's and
    // Tycoon Tower's test experiences have no key yet.
    let keys = vec![
        Key {
            id: random_id(),
            name: "Main key".into(),
            owner: "@DemoBuilder".into(),
            user: None,
            group: None,
            all_universes: false,
            universes: vec![MY_GAME_LIVE, MY_GAME_TEST, OBBY_LIVE, TYCOON_LIVE, TOWER_LIVE],
            scopes: vec![
                scope("universe-datastores.objects", &["read", "update"]),
                scope("universe-places", &["write"]),
                scope("developer-product", &["read"]),
                scope("universe-messaging-service", &["publish"]),
            ],
            expires: Some(days(now, 120)),
            last_used: Some(mins(now, 11)),
            experience_names: names(&[
                (MY_GAME_LIVE, "MyGame"),
                (MY_GAME_TEST, "MyGame Testing"),
                (OBBY_LIVE, "Obby Rush"),
                (TYCOON_LIVE, "Tycoon Tower"),
                (TOWER_LIVE, "Tower Siege"),
            ]),
        },
        Key {
            id: random_id(),
            name: "Test automation".into(),
            owner: "@DemoBuilder".into(),
            user: None,
            group: None,
            all_universes: false,
            universes: vec![MY_GAME_TEST],
            scopes: vec![scope("universe.place.luau-execution-session", &["write"])],
            expires: Some(days(now, 74)),
            last_used: Some(mins(now, 60 * 26)),
            experience_names: names(&[(MY_GAME_TEST, "MyGame Testing")]),
        },
        Key {
            id: random_id(),
            name: "Studio ops".into(),
            owner: "Demo Studios".into(),
            user: None,
            group: None,
            all_universes: false,
            universes: vec![OBBY_LIVE],
            scopes: vec![
                scope("universe-datastores.objects", &["read"]),
                scope("universe.place.luau-execution-session", &["write"]),
                scope("developer-product", &["write"]),
            ],
            expires: Some(days(now, 30)),
            last_used: None,
            experience_names: names(&[(OBBY_LIVE, "Obby Rush")]),
        },
    ];
    let mut my_game = my_game(now, &folders.join("MyGame"));
    my_game.request(
        0,
        &keys,
        &Rules::default(),
        Ask {
            action: Action::Publish,
            scopes: &[("universe-places", "write")],
            env: Env::Live,
            target: "Lobby".into(),
            detail: None,
        },
        now,
    );
    let mut tycoon = tycoon(now, &folders.join("Tycoon Tower"));
    tycoon.request(
        0,
        &keys,
        &Rules::default(),
        Ask {
            action: Action::WriteData,
            scopes: &[("universe-datastores.objects", "update")],
            env: Env::Live,
            target: "PlayerData".into(),
            detail: None,
        },
        now,
    );
    let workspaces = vec![my_game, obby(&folders.join("Obby Rush")), tycoon];
    Account { workspaces, keys, next_id: 8, rules: Rules::default() }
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
        skills: vec!["roblox-brain".into(), "ui".into(), "data".into()],
        phase: Phase::Running,
        events: vec![
            Event { at: mins(now, 14), kind: EventKind::Started },
            Event { at: mins(now, 11), kind: EventKind::ReadData { store: "PlayerData".into(), env: Env::Live } },
            Event {
                at: mins(now, 4),
                kind: EventKind::Changed {
                    files: vec!["server/Shop.luau".into(), "shared/Products.luau".into()],
                    more: 0,
                    added: 22,
                    removed: 10,
                },
            },
            Event { at: mins(now, 3), kind: EventKind::Playtest { players: 2, result: "purchase succeeded".into() } },
        ]
        .into(),
        session_allows: vec![],
        started: true,
        session: None,
        connected: true,
        cwd: None,
        printed: 0,
        output: VecDeque::from([
            line(mins(now, 3), Level::Output, "Shop loaded 12 products"),
            line(mins(now, 3), Level::Output, "Player1 joined"),
            line(
                mins(now, 3),
                Level::Warning,
                "Infinite yield possible on ReplicatedStorage:WaitForChild(\"Remotes\")",
            ),
            line(mins(now, 2), Level::Info, "Purchase granted: StarterPack"),
            line(mins(now, 2), Level::Error, "ServerScriptService.Shop:48: attempt to index nil with 'Price'"),
            line(mins(now, 1), Level::Output, "Player2 joined"),
            line(mins(now, 1), Level::Warning, "Shop: product 7 has no icon"),
            line(mins(now, 1), Level::Info, "Purchase granted: CoinBundle"),
        ]),
    };

    let lobby_ui = Agent {
        id: AgentId(4),
        client: "Claude Code".into(),
        title: "Lobby UI pass".into(),
        goal: "Tighten the lobby HUD spacing on phones and make the play button the clear first action.".into(),
        place: "Lobby".into(),
        lane: 2,
        studio: Studio::Shown,
        skills: vec!["roblox-brain".into(), "ui".into()],
        phase: Phase::Running,
        events: vec![
            Event { at: mins(now, 32), kind: EventKind::Started },
            Event {
                at: mins(now, 6),
                kind: EventKind::Changed { files: vec!["client/Hud.luau".into()], more: 0, added: 41, removed: 18 },
            },
        ]
        .into(),
        session_allows: vec![],
        started: true,
        session: None,
        connected: true,
        cwd: None,
        printed: 0,
        output: VecDeque::new(),
    };

    let migration = Agent {
        id: AgentId(5),
        client: "Codex".into(),
        title: "Data migration test".into(),
        goal: "Run the v3 inventory migration against the test universe and report any players it would break.".into(),
        place: "Arena".into(),
        lane: 0,
        studio: Studio::Hidden,
        skills: vec!["roblox-brain".into(), "data".into()],
        phase: Phase::Done,
        events: vec![
            Event { at: mins(now, 95), kind: EventKind::Started },
            Event { at: mins(now, 90), kind: EventKind::ReadData { store: "Inventory".into(), env: Env::Test } },
            Event {
                at: mins(now, 70),
                kind: EventKind::Playtest { players: 1, result: "migration kept all 214 items".into() },
            },
        ]
        .into(),
        session_allows: vec![],
        started: true,
        session: None,
        connected: false,
        cwd: None,
        printed: 0,
        output: VecDeque::new(),
    };

    let mut rules = OwnRules::default();
    rules.set(Env::Live, Action::Products, Some(Rule::Deny));
    Workspace {
        id: WorkspaceId(1),
        name: "MyGame".into(),
        experiences: experiences(MY_GAME_LIVE, MY_GAME_TEST),
        folder: Some(folder.into()),
        icon: None,
        group: Some("Main".into()),
        rules,
        places: vec![place(folder, "Lobby", 123456), place(folder, "Arena", 234567), place(folder, "Tutorial", 345678)],
        skills: vec![
            skill("roblox-brain", "Roblox engine, Luau and Rojo basics every agent needs"),
            skill("house-style", "This game's naming, folder layout and code conventions"),
            skill("ui", "Building responsive Roblox UI from authored templates"),
            skill("data", "DataStore schemas, session locking and migrations"),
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
        icon: None,
        group: Some("Prototypes".into()),
        rules: OwnRules::default(),
        places: vec![place(folder, "Main", 456789)],
        skills: vec![skill("roblox-brain", "Roblox engine, Luau and Rojo basics every agent needs")],
        agents: vec![],
    }
}

/// A third game in MyGame's workspace, whose one agent waits to write live data.
fn tycoon(now: SystemTime, folder: &Path) -> Workspace {
    let rebalance = Agent {
        id: AgentId(7),
        client: "Claude Code".into(),
        title: "Cash rebalance".into(),
        goal: "Halve the late-game dropper payouts and migrate saved upgrade levels to match.".into(),
        place: "Tower".into(),
        lane: 1,
        studio: Studio::Hidden,
        skills: vec!["roblox-brain".into()],
        phase: Phase::Running,
        events: vec![
            Event { at: mins(now, 9), kind: EventKind::Started },
            Event {
                at: mins(now, 2),
                kind: EventKind::Changed { files: vec!["server/Droppers.luau".into()], more: 0, added: 12, removed: 7 },
            },
        ]
        .into(),
        session_allows: vec![],
        started: true,
        session: None,
        connected: true,
        cwd: None,
        printed: 0,
        output: VecDeque::new(),
    };
    Workspace {
        id: WorkspaceId(6),
        name: "Tycoon Tower".into(),
        experiences: experiences(TYCOON_LIVE, TYCOON_TEST),
        folder: Some(folder.into()),
        icon: None,
        group: Some("Main".into()),
        rules: OwnRules::default(),
        places: vec![place(folder, "Tower", 567890)],
        skills: vec![skill("roblox-brain", "Roblox engine, Luau and Rojo basics every agent needs")],
        agents: vec![rebalance],
    }
}

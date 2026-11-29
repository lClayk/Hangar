//! A made-up account the window shows until Hangar runs real agents and places.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::*;

fn mins(now: SystemTime, minutes: u64) -> SystemTime {
    now - Duration::from_secs(minutes * 60)
}

fn days(now: SystemTime, days: u64) -> SystemTime {
    now + Duration::from_secs(days * 86_400 + 3_600)
}

fn line(at: SystemTime, level: Level, text: &str) -> OutputLine {
    OutputLine { at, level, text: text.into() }
}

fn skill(name: &str, summary: &str, kind: SkillKind) -> Skill {
    Skill { name: name.into(), summary: summary.into(), kind, body: format!("{summary}.") }
}

/// A place synced from a made-up project folder.
fn place(name: &str, place_id: u64, sync: Sync, lanes: u8) -> Place {
    Place { name: name.into(), place_id, folder: PathBuf::from(format!(r"C:\Games\{name}")), sync, lanes }
}

const MY_GAME_LIVE: u64 = 1_111_111;
const MY_GAME_TEST: u64 = 2_222_222;
const OBBY_LIVE: u64 = 3_333_333;
const OBBY_TEST: u64 = 4_444_444;

pub fn account(now: SystemTime) -> Account {
    // One key reaches both games' live experiences and MyGame's test one; Obby Rush's test
    // experience has no key yet.
    let keys = vec![
        Key {
            name: "Main key".into(),
            secret: Secret::new("fake-main-key".into()),
            owner: "You".into(),
            universes: vec![MY_GAME_LIVE, MY_GAME_TEST, OBBY_LIVE],
            expires: Some(days(now, 12)),
            last_used: Some(mins(now, 11)),
        },
        Key {
            name: "Test automation".into(),
            secret: Secret::new("fake-test-key".into()),
            owner: "You".into(),
            universes: vec![MY_GAME_TEST],
            expires: Some(days(now, 74)),
            last_used: Some(mins(now, 60 * 26)),
        },
    ];
    let mut my_game = my_game(now);
    my_game.request(0, &keys, Action::Publish, Env::Live, "Lobby", now);
    Account { workspaces: vec![my_game, obby()], keys }
}

fn experiences(live: u64, test: u64) -> Vec<Experience> {
    vec![Experience { universe_id: live, env: Env::Live }, Experience { universe_id: test, env: Env::Test }]
}

fn my_game(now: SystemTime) -> Workspace {
    let shop = Agent {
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
        output: vec![
            line(mins(now, 3), Level::Info, "Shop loaded 12 products"),
            line(mins(now, 3), Level::Info, "Player1 joined"),
            line(
                mins(now, 3),
                Level::Warning,
                "Infinite yield possible on ReplicatedStorage:WaitForChild(\"Remotes\")",
            ),
            line(mins(now, 2), Level::Info, "Purchase granted: StarterPack"),
        ],
    };

    let lobby_ui = Agent {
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
        output: vec![],
    };

    let migration = Agent {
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
        output: vec![],
    };

    let mut rules = Rules::default();
    rules.set(Env::Live, Action::ReadData, Rule::Allow);
    rules.set(Env::Live, Action::Products, Rule::Deny);
    Workspace {
        name: "MyGame".into(),
        experiences: experiences(MY_GAME_LIVE, MY_GAME_TEST),
        rules,
        places: vec![
            place("Lobby", 123456, Sync::Connected, 2),
            place("Arena", 234567, Sync::Serving, 0),
            place("Tutorial", 345678, Sync::Off, 0),
        ],
        skills: vec![
            skill("roblox-brain", "Roblox engine, Luau and Rojo basics every agent needs", SkillKind::General),
            skill("house-style", "This game's naming, folder layout and code conventions", SkillKind::General),
            skill("UI", "Building responsive Roblox UI from authored templates", SkillKind::Role("UI".into())),
            skill("Data", "DataStore schemas, session locking and migrations", SkillKind::Role("Data".into())),
            skill("Building", "Maps, props and lighting through Studio tools", SkillKind::Role("Building".into())),
        ],
        agents: vec![shop, lobby_ui, migration],
        studio_tools: StudioTools::Hangar,
    }
}

fn obby() -> Workspace {
    Workspace {
        name: "Obby Rush".into(),
        experiences: experiences(OBBY_LIVE, OBBY_TEST),
        rules: Rules::default(),
        places: vec![place("Main", 456789, Sync::Off, 0)],
        skills: vec![skill(
            "roblox-brain",
            "Roblox engine, Luau and Rojo basics every agent needs",
            SkillKind::General,
        )],
        agents: vec![],
        studio_tools: StudioTools::StudioMcp,
    }
}

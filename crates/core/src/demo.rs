//! Made-up workspaces the window shows until Hangar runs real agents and places.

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
    Skill { name: name.into(), summary: summary.into(), kind }
}

pub fn workspaces(now: SystemTime) -> Vec<Workspace> {
    vec![my_game(now), obby(now)]
}

fn my_game(now: SystemTime) -> Workspace {
    let live = Key {
        name: "MyGame live".into(),
        scope: "MyGame, live universe".into(),
        expires: Some(days(now, 12)),
        last_used: Some(mins(now, 11)),
        rules: vec![
            (Action::ReadData, Rule::Allow),
            (Action::WriteData, Rule::Ask),
            (Action::Publish, Rule::Ask),
            (Action::ExecuteLuau, Rule::Ask),
            (Action::Products, Rule::Deny),
        ],
    };
    let test = Key {
        name: "MyGame test".into(),
        scope: "MyGame, test universe".into(),
        expires: Some(days(now, 74)),
        last_used: Some(mins(now, 60 * 26)),
        rules: Action::ALL.iter().map(|&action| (action, Rule::Allow)).collect(),
    };

    let mut shop = Agent {
        client: "Codex".into(),
        title: "Shop purchase fix".into(),
        goal: "New players get ProductNotFound when buying the starter pack. Find why and fix it, then test \
               a purchase in a 2-player playtest."
            .into(),
        place: "Lobby".into(),
        lane: 1,
        studio_hidden: true,
        key: Some(live.name.clone()),
        skills: vec!["roblox-brain".into(), "UI".into(), "Data".into()],
        phase: Phase::Running,
        events: vec![
            Event { at: mins(now, 14), kind: EventKind::Started },
            Event { at: mins(now, 11), kind: EventKind::ReadData { store: "PlayerData".into() } },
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
    shop.request(&live, Action::Publish, "Lobby", Rule::Deny, now);

    let lobby_ui = Agent {
        client: "Claude Code".into(),
        title: "Lobby UI pass".into(),
        goal: "Tighten the lobby HUD spacing on phones and make the play button the clear first action.".into(),
        place: "Lobby".into(),
        lane: 2,
        studio_hidden: false,
        key: None,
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
        studio_hidden: true,
        key: Some(test.name.clone()),
        skills: vec!["roblox-brain".into(), "Data".into()],
        phase: Phase::Done,
        events: vec![
            Event { at: mins(now, 95), kind: EventKind::Started },
            Event { at: mins(now, 90), kind: EventKind::ReadData { store: "Inventory".into() } },
            Event {
                at: mins(now, 70),
                kind: EventKind::Playtest { players: 1, result: "migration kept all 214 items".into() },
            },
        ],
        session_allows: vec![],
        output: vec![],
    };

    Workspace {
        name: "MyGame".into(),
        places: vec![
            Place { name: "Lobby".into(), place_id: 123456, sync: Sync::Connected, lanes: 2 },
            Place { name: "Arena".into(), place_id: 234567, sync: Sync::Serving, lanes: 0 },
            Place { name: "Tutorial".into(), place_id: 345678, sync: Sync::Off, lanes: 0 },
        ],
        keys: vec![live, test],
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

fn obby(now: SystemTime) -> Workspace {
    Workspace {
        name: "Obby Rush".into(),
        places: vec![Place { name: "Main".into(), place_id: 456789, sync: Sync::Off, lanes: 0 }],
        keys: vec![Key {
            name: "Obby live".into(),
            scope: "Obby Rush, live universe".into(),
            expires: Some(days(now, 3)),
            last_used: None,
            rules: vec![(Action::ReadData, Rule::Allow), (Action::Publish, Rule::Ask)],
        }],
        skills: vec![skill(
            "roblox-brain",
            "Roblox engine, Luau and Rojo basics every agent needs",
            SkillKind::General,
        )],
        agents: vec![],
        studio_tools: StudioTools::External("Roblox Studio MCP".into()),
    }
}

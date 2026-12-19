//! A scripted [`Handler`] for tests: workspace MyGame, and every call recorded.

use std::sync::Mutex;

use serde::Serialize;
use serde_json::{Value, json};

use crate::ControlError;
use crate::protocol::*;

pub struct Fake {
    /// Calls as `[op, session, args]`, in order.
    pub calls: Mutex<Vec<Value>>,
    /// The host `register` says it is.
    pub host: HostKind,
    /// The file the `source` Studio tool says its script comes from.
    pub script_file: String,
    /// What `request` answers.
    pub request: ActionReply,
    /// What `approval` answers; None is still pending.
    pub decided: Mutex<Option<ActionReply>>,
    /// `register` says the session's folder is in no game, until it names MyGame; `studios` then
    /// lists two Studios.
    pub no_game: bool,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            calls: Mutex::default(),
            host: HostKind::App,
            script_file: "C:/MyGame/src/Main.server.luau".into(),
            request: ActionReply::Done { env: Env::Test, result: json!({"value": 1}) },
            decided: Mutex::default(),
            no_game: false,
        }
    }
}

impl Fake {
    fn record(&self, op: &str, session: Option<SessionId>, args: impl Serialize) {
        self.calls.lock().unwrap().push(json!([op, session, args]));
    }

    pub fn ops(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|call| call[0].as_str().unwrap().to_string()).collect()
    }
}

fn lobby() -> PlaceInfo {
    PlaceInfo {
        name: "Lobby".into(),
        ids: PlaceIds { live: Some(123456), test: None },
        folder: "C:/MyGame/places/Lobby".into(),
        mode: SyncMode::Hangar,
        sync: SyncState::Off,
        lanes: 0,
        published_lanes: false,
    }
}

fn skill() -> SkillSummary {
    SkillSummary { name: "style".into(), summary: "How code is written here".into() }
}

impl Handler for Fake {
    fn register(&self, call: Register) -> Result<Registered, ControlError> {
        self.record("register", None, &call);
        let rules = |rule| Action::ALL.iter().map(|&action| (action, rule)).collect();
        let sides = vec![
            Side { env: Env::Test, rules: rules(Rule::Allow), key: true, missing: vec![Action::Assets] },
            Side { env: Env::Live, rules: rules(Rule::Ask), key: false, missing: Action::ALL.to_vec() },
        ];
        if self.no_game && call.game.is_none() {
            return Ok(Registered {
                session: SessionId(1),
                workspace: String::new(),
                skills: Vec::new(),
                host: self.host,
                sides: Vec::new(),
                places: Vec::new(),
                guidance: Default::default(),
                no_game: true,
                folder: None,
                studio_tools: None,
                fullscreen_recordings: false,
            });
        }
        Ok(Registered {
            session: SessionId(1),
            workspace: "MyGame".into(),
            skills: vec![skill()],
            host: self.host,
            sides,
            places: vec![lobby()],
            guidance: Default::default(),
            no_game: false,
            folder: call.game.map(|_| "C:/MyGame".into()),
            studio_tools: None,
            fullscreen_recordings: false,
        })
    }

    fn approval(&self, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError> {
        self.record("approval", Some(session), approval);
        Ok(self.decided.lock().unwrap().clone().unwrap_or(ActionReply::Pending { approval }))
    }

    fn task(&self, session: SessionId, call: SetTask) -> Result<String, ControlError> {
        self.record("task", Some(session), &call);
        Ok(match (call.title, call.outcome) {
            (_, Some(outcome)) => format!("Marked {outcome:?}"),
            (Some(title), None) => format!("Task: {title}"),
            (None, None) => return Err(ControlError::bad("Pass title or outcome")),
        })
    }

    fn request(&self, session: SessionId, call: ActionRequest) -> Result<ActionReply, ControlError> {
        self.record("request", Some(session), &call);
        Ok(self.request.clone())
    }

    fn run_luau(&self, session: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        self.record("run_luau", Some(session), &call);
        Ok(LuauResult { ok: true, value: json!(2), output: Vec::new(), wrote: None, unverified: None })
    }

    fn studio(&self, session: SessionId, call: StudioCall) -> Result<StudioReply, ControlError> {
        self.record("studio", Some(session), &call);
        let result = match call.tool {
            StudioTool::Source => json!({"path": "ServerScriptService/Main", "class": "Script",
                "source": "print(1)\nprint(2)\n", "file": self.script_file}),
            StudioTool::Set => json!({"path": "Workspace/Door", "class": "Part", "changed": ["Anchored"]}),
            _ => json!({"roots": [{"name": "Workspace", "class": "Workspace", "children": [
                {"name": "Door", "class": "Part", "file": "C:/MyGame/src/Door.model.json"}], "more": 2}]}),
        };
        let wrote = (call.tool == StudioTool::Set)
            .then(|| StudioWrite { files: vec!["wrote src/Door.model.json".into()], skipped: Vec::new() });
        Ok(StudioReply { result, wrote, unverified: None })
    }

    fn playtest(&self, session: SessionId, call: Playtest) -> Result<PlaytestStatus, ControlError> {
        self.record("playtest", Some(session), &call);
        Ok(PlaytestStatus { running: matches!(call, Playtest::Start { .. }), players: 1, unverified: None })
    }

    fn output(&self, session: SessionId, call: ReadOutput) -> Result<Output, ControlError> {
        self.record("output", Some(session), &call);
        Ok(Output { lines: Vec::new() })
    }

    fn places(&self, session: SessionId, call: ListPlaces) -> Result<Vec<PlaceInfo>, ControlError> {
        self.record("places", Some(session), call);
        Ok(vec![lobby()])
    }

    fn open_place(&self, session: SessionId, call: OpenPlace) -> Result<String, ControlError> {
        self.record("open_place", Some(session), &call);
        Ok(format!("Opened {} in Studio, connected to Hangar.", call.place.unwrap_or_default()))
    }

    fn lane(&self, session: SessionId, call: LaneCall) -> Result<Option<Lane>, ControlError> {
        self.record("lane", Some(session), &call);
        Ok(match call {
            // An owner's call (see `owner`) gets a lane of its own.
            LaneCall::Open { place, .. } => Some(Lane {
                place: place.unwrap_or_default(),
                lane: if crate::owner().is_some() { 2 } else { 1 },
                folder: "C:/MyGame-lane-1".into(),
                studio: Studio::Hidden,
                syncs: true,
                instead: None,
                built: None,
                picked: false,
                preview: None,
                shared: 0,
                held: false,
                saved: None,
                errors: Vec::new(),
            }),
            LaneCall::Close { .. } => None,
        })
    }

    fn sync(&self, session: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
        self.record("sync", Some(session), &call);
        Ok(match call {
            SyncCall::Status => SyncReply::Status { targets: Vec::new(), studios: Vec::new() },
            SyncCall::Barrier => SyncReply::Synced { synced: 3, note: None },
            SyncCall::Rojo(_) => SyncReply::Rojo { rojo: RojoDone { message: "Done".into(), pulled: None } },
            SyncCall::Build { path, .. } => SyncReply::Built { built: path },
            SyncCall::Resolve { keys, .. } => SyncReply::Resolved { resolved: format!("Resolved {}", keys.len()) },
            SyncCall::Select { .. } => SyncReply::Selected { selected: vec!["Workspace/Door".into()] },
            SyncCall::Import { path, .. } => SyncReply::Imported { imported: path, files: 1, skipped: Vec::new() },
        })
    }

    fn render(&self, session: SessionId, call: Render) -> Result<Rendered, ControlError> {
        self.record("render", Some(session), &call);
        Ok(Rendered {
            images: vec![RenderedImage {
                path: "C:/Hangar/renders/Door.png".into(),
                width: 768,
                height: 432,
                label: None,
            }],
            files: None,
            storyboard: None,
            video: None,
            window: None,
        })
    }

    fn skills(&self, session: SessionId, call: ListSkills) -> Result<Vec<SkillSummary>, ControlError> {
        self.record("skills", Some(session), call);
        Ok(vec![skill()])
    }

    fn skill(&self, session: SessionId, call: GetSkill) -> Result<Skill, ControlError> {
        self.record("skill", Some(session), &call);
        let summary = skill();
        match call.name == summary.name {
            true => Ok(Skill {
                name: summary.name,
                summary: summary.summary,
                body: "Use tabs.".into(),
                source: None,
                update: None,
            }),
            false => Err(ControlError::new(format!("No skill named {}", call.name), 404)),
        }
    }

    fn end(&self, session: SessionId, call: EndSession) -> Result<(), ControlError> {
        self.record("end", Some(session), &call);
        Ok(())
    }

    fn studios(&self, session: SessionId, call: ListStudios) -> Result<Vec<StudioChoice>, ControlError> {
        self.record("studios", Some(session), call);
        let lobby = StudioChoice { studio: 3, place_id: 123456, name: "Lobby".into(), lane: None };
        let lane = Some("Arena lane 1".into());
        let arena = StudioChoice { studio: 7, place_id: 234567, name: "Arena".into(), lane };
        Ok(vec![lobby, arena])
    }

    fn games(&self, session: SessionId, call: ListGames) -> Result<Vec<GameInfo>, ControlError> {
        self.record("games", Some(session), call);
        Ok(vec![GameInfo { name: "MyGame".into(), places: vec!["Lobby".into()] }])
    }
}

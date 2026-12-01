//! A scripted [`Handler`] for tests: workspace MyGame, one queued task, and every call recorded.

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
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            calls: Mutex::default(),
            host: HostKind::App,
            script_file: "C:/MyGame/src/Main.server.luau".into(),
            request: ActionReply::Done { result: json!({"value": 1}) },
            decided: Mutex::default(),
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

fn skill() -> SkillSummary {
    SkillSummary { name: "style".into(), summary: "How code is written here".into(), role: None }
}

fn queued() -> QueuedTask {
    QueuedTask { id: TaskId(3), title: "Fix the shop".into(), goal: "Prices show".into(), place: None, role: None }
}

fn task(id: TaskId, title: String, goal: String) -> Task {
    Task { id, title, goal, place: None, role: Some("UI".into()), skills: vec![skill()] }
}

impl Handler for Fake {
    fn register(&self, call: Register) -> Result<Registered, ControlError> {
        self.record("register", None, &call);
        Ok(Registered {
            session: SessionId(1),
            workspace: "MyGame".into(),
            tasks: vec![queued()],
            skills: vec![skill()],
            host: self.host,
        })
    }

    fn approval(&self, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError> {
        self.record("approval", Some(session), approval);
        Ok(self.decided.lock().unwrap().clone().unwrap_or(ActionReply::Pending { approval }))
    }

    fn tasks(&self, session: SessionId, call: ListTasks) -> Result<Vec<QueuedTask>, ControlError> {
        self.record("tasks", Some(session), call);
        Ok(vec![queued()])
    }

    fn claim_task(&self, session: SessionId, call: ClaimTask) -> Result<Task, ControlError> {
        self.record("claim_task", Some(session), &call);
        let queued = queued();
        match call.task == queued.id {
            true => Ok(task(queued.id, queued.title, queued.goal)),
            false => Err(ControlError::new("No such task", 404)),
        }
    }

    fn start_task(&self, session: SessionId, call: StartTask) -> Result<Task, ControlError> {
        self.record("start_task", Some(session), &call);
        Ok(task(TaskId(4), call.title, call.goal))
    }

    fn request(&self, session: SessionId, call: ActionRequest) -> Result<ActionReply, ControlError> {
        self.record("request", Some(session), &call);
        Ok(self.request.clone())
    }

    fn run_luau(&self, session: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        self.record("run_luau", Some(session), &call);
        Ok(LuauResult { ok: true, value: json!(2), output: Vec::new(), wrote: None })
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
        Ok(StudioReply { result, wrote })
    }

    fn playtest(&self, session: SessionId, call: Playtest) -> Result<PlaytestStatus, ControlError> {
        self.record("playtest", Some(session), &call);
        Ok(PlaytestStatus { running: matches!(call, Playtest::Start { .. }), players: 1 })
    }

    fn output(&self, session: SessionId, call: ReadOutput) -> Result<Output, ControlError> {
        self.record("output", Some(session), &call);
        Ok(Output { lines: Vec::new() })
    }

    fn places(&self, session: SessionId, call: ListPlaces) -> Result<Vec<PlaceInfo>, ControlError> {
        self.record("places", Some(session), call);
        Ok(vec![PlaceInfo {
            name: "Lobby".into(),
            ids: PlaceIds { live: Some(123456), test: None },
            folder: "C:/MyGame".into(),
            mode: SyncMode::Hangar,
            sync: SyncState::Off,
            lanes: 0,
        }])
    }

    fn open_place(&self, session: SessionId, call: OpenPlace) -> Result<String, ControlError> {
        self.record("open_place", Some(session), &call);
        Ok(format!("Opening {} in Studio. Connect from its Hangar button.", call.place))
    }

    fn lane(&self, session: SessionId, call: LaneCall) -> Result<Option<Lane>, ControlError> {
        self.record("lane", Some(session), &call);
        Ok(match call {
            LaneCall::Open { place, .. } => {
                Some(Lane { place, lane: 1, folder: "C:/MyGame-lane-1".into(), studio: Studio::Hidden })
            }
            LaneCall::Close => None,
        })
    }

    fn sync(&self, session: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
        self.record("sync", Some(session), &call);
        Ok(match call {
            SyncCall::Status => SyncReply::Status { targets: Vec::new(), studios: Vec::new() },
            SyncCall::Barrier => SyncReply::Synced { synced: 3 },
            SyncCall::Build { path, .. } => SyncReply::Built { built: path },
            SyncCall::Resolve { keys, .. } => SyncReply::Resolved { resolved: format!("Resolved {}", keys.len()) },
            SyncCall::Select { .. } => SyncReply::Selected { selected: vec!["Workspace/Door".into()] },
            SyncCall::Import { path, .. } => SyncReply::Imported { imported: path, files: 1, skipped: Vec::new() },
        })
    }

    fn render(&self, session: SessionId, call: Render) -> Result<Rendered, ControlError> {
        self.record("render", Some(session), &call);
        Ok(Rendered { path: "C:/Hangar/renders/Door.png".into(), width: 768, height: 432 })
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
}

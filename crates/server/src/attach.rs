//! The control API for one target of a server (see docs/sync.md, Attach): what hangar-sync serve
//! answers on its control port, and what an agent tool that hosts the bridge itself, with a
//! Studio-only target, can answer in process. It offers `register`, `run_luau`, `playtest`,
//! `output`, `render` and `sync` (status, barrier, resolve, owner, select, selection, import,
//! build); tasks, Open Cloud, lanes and skills are the Hangar app's.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hangar_control::{
    ControlError, Handler, LuauContext, LuauResult, Output, Playtest as PlaytestCall, PlaytestStatus, ReadOutput,
    Register, Registered, Render, Rendered, RunLuau, SessionId, SyncCall, SyncMode, SyncReply, TargetSync,
};
use hangar_core::Level;
use serde_json::Value;

use crate::{Context, Playtest, SYNC_TIMEOUT, Server, Status, TargetId};

/// Answers the control API with one target of `server`; every session shares it.
pub struct Attach {
    server: Arc<Server>,
    target: TargetId,
    sessions: AtomicU64,
}

impl Attach {
    pub fn new(server: Arc<Server>, target: TargetId) -> Attach {
        Attach { server, target, sessions: AtomicU64::new(0) }
    }

    fn status(&self) -> Result<Status, ControlError> {
        self.server.status(&self.target).ok_or_else(|| ControlError::bad("The project is gone"))
    }

    /// `path`, relative to the target's folder or absolute.
    fn path(&self, path: &Path) -> Result<PathBuf, ControlError> {
        Ok(self.status()?.folder.join(path))
    }
}

/// What run_luau answers: the bridge's {"success", "returnValue", "output"}, or the error.
pub fn luau_result(result: Result<Value, String>) -> LuauResult {
    match result {
        Ok(reply) => {
            let printed = reply.get("output").and_then(Value::as_array).cloned().unwrap_or_default();
            let output = printed
                .iter()
                .enumerate()
                .map(|(seq, line)| hangar_control::OutputLine {
                    seq: seq as u64 + 1,
                    level: Level::Output,
                    text: line.as_str().map_or_else(|| line.to_string(), str::to_string),
                })
                .collect();
            let ok = reply.get("success").and_then(Value::as_bool).unwrap_or(true);
            LuauResult { ok, value: reply.get("returnValue").cloned().unwrap_or(Value::Null), output }
        }
        Err(error) => LuauResult { ok: false, value: Value::String(error), output: Vec::new() },
    }
}

impl Handler for Attach {
    fn register(&self, _: Register) -> Result<Registered, ControlError> {
        let session = SessionId(self.sessions.fetch_add(1, Ordering::Relaxed) + 1);
        let workspace = self.server.host().label(&self.target);
        Ok(Registered { session, workspace, tasks: Vec::new(), skills: Vec::new(), studio_mcp: None })
    }

    fn run_luau(&self, _: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        let context = match call.context {
            LuauContext::Edit => Context::Edit,
            LuauContext::Server => Context::Server,
        };
        Ok(luau_result(self.server.run_luau(&self.target, &call.code, context)))
    }

    fn playtest(&self, _: SessionId, call: PlaytestCall) -> Result<PlaytestStatus, ControlError> {
        match call {
            PlaytestCall::Start { players } => {
                let mode = match players {
                    1 => Playtest::Play,
                    2..=8 => Playtest::Multiplayer(players),
                    _ => return Err(ControlError::bad("players takes 1 to 8.")),
                };
                self.server.start_playtest(&self.target, mode).map_err(ControlError::bad)?;
                Ok(PlaytestStatus { running: true, players })
            }
            PlaytestCall::Stop => {
                let players = match self.status()?.playtest {
                    Some(Playtest::Multiplayer(players)) => players,
                    Some(Playtest::Run) => 0,
                    _ => 1,
                };
                self.server.stop_playtest(&self.target).map_err(ControlError::bad)?;
                Ok(PlaytestStatus { running: false, players })
            }
        }
    }

    fn output(&self, _: SessionId, call: ReadOutput) -> Result<Output, ControlError> {
        let limit = call.limit.unwrap_or(200).clamp(1, 500) as usize;
        let after = call.after.unwrap_or(0);
        let page = self.server.output(&self.target, after, Level::Output, limit).map_err(ControlError::bad)?;
        let lines = page
            .lines
            .into_iter()
            .map(|line| hangar_control::OutputLine { seq: line.seq, level: line.level, text: line.text })
            .collect();
        Ok(Output { lines })
    }

    fn render(&self, _: SessionId, call: Render) -> Result<Rendered, ControlError> {
        let rendered =
            self.server.render(&self.target, call.instance.as_deref(), call.width).map_err(ControlError::bad)?;
        Ok(Rendered { path: rendered.path, width: rendered.width, height: rendered.height })
    }

    fn sync(&self, _: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
        let server = &self.server;
        let target = &self.target;
        match call {
            SyncCall::Status => {
                let label = server.host().label(target);
                Ok(SyncReply::Status { targets: vec![target_sync(label, self.status()?)], studios: server.studios() })
            }
            SyncCall::Barrier => {
                let synced = server.sync_barrier(target, SYNC_TIMEOUT).map_err(ControlError::bad)?;
                Ok(SyncReply::Synced { synced })
            }
            SyncCall::Resolve { keys, keep } => {
                Ok(SyncReply::Resolved { resolved: server.resolve(target, &keys, keep).map_err(ControlError::bad)? })
            }
            SyncCall::Owner { id } => {
                Ok(SyncReply::Owner { file: server.owner(target, &id).map_err(ControlError::bad)? })
            }
            SyncCall::Select { path } => {
                let selected = server.select(target, &self.path(&path)?).map_err(ControlError::bad)?;
                Ok(SyncReply::Selected { selected })
            }
            SyncCall::Selection => Ok(SyncReply::Selection { selection: self.status()?.sync.selection }),
            SyncCall::Import { studio, path, name } => {
                let folder = self.path(&path)?;
                let name = name
                    .or_else(|| folder.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "Imported".into());
                let imported = server.import(studio, &folder, &name).map_err(ControlError::bad)?;
                Ok(SyncReply::Imported {
                    imported: folder,
                    files: imported.files.len(),
                    skipped: imported.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect(),
                })
            }
            SyncCall::Build { path, .. } => {
                let out = self.path(&path)?;
                let place = crate::place_file(&self.status()?.folder).map_err(ControlError::bad)?;
                std::fs::write(&out, place)
                    .map_err(|e| ControlError::bad(format!("Could not write {}: {e}", out.display())))?;
                Ok(SyncReply::Built { built: out })
            }
        }
    }
}

/// The target's sync as an agent reads it.
fn target_sync(target: String, status: Status) -> TargetSync {
    let studios = status
        .sync
        .studios
        .into_iter()
        .map(|s| hangar_control::StudioSync { applied: s.applied, problem: s.problem })
        .collect();
    let hangar = status.sync.state != hangar_core::SyncState::Off;
    TargetSync {
        target,
        mode: if hangar { SyncMode::Hangar } else { SyncMode::None },
        state: status.sync.state,
        port: None,
        revision: status.sync.revision,
        studios,
        errors: status.sync.errors,
        log: status.sync.log,
        writeback: hangar && status.writeback,
        protected: status.protected,
        playtest_sync: hangar && status.playtest_sync,
        one_way: status.sync.one_way,
        diverged: status.sync.diverged,
        journal: status.sync.journal,
        locked_by: status.sync.locked_by,
    }
}

//! The control API for one target of a server (see docs/sync.md, Attach): what hangar-sync serve
//! answers on its control port, and what Hangar MCP answers when it hosts the bridge itself, with a
//! Studio-only target. It offers `register`, `run_luau`, `studio`, `playtest`, `output`, `render`
//! and `sync` (status, barrier, resolve, select, import, build); tasks, Open Cloud, lanes and
//! skills are the Hangar app's.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use hangar_control::{
    ControlError, Handler, HostKind, LuauContext, LuauResult, Output, Playtest as PlaytestCall, PlaytestStatus,
    ReadOutput, Register, Registered, Render, Rendered, RunLuau, SessionId, StudioCall, StudioReply, SyncCall,
    SyncMode, SyncReply, TargetSync,
};
use hangar_core::{Level, StudioWrite, SyncState};
use serde_json::Value;

use crate::{Context, Playtest, SYNC_TIMEOUT, Server, Status, TargetId};

/// Answers the control API with one target of `server`; every session shares it.
pub struct Attach {
    server: Arc<Server>,
    target: TargetId,
    /// Each session's working directory, by its id (numbered from 1).
    sessions: Mutex<Vec<PathBuf>>,
}

impl Attach {
    pub fn new(server: Arc<Server>, target: TargetId) -> Attach {
        Attach { server, target, sessions: Mutex::default() }
    }

    fn status(&self) -> Result<Status, ControlError> {
        self.server.status(&self.target).ok_or_else(|| ControlError::bad("The project is gone"))
    }

    /// `path`, relative to the session's working directory or absolute, when it is inside that
    /// directory; else the error, which says what `what` must be.
    fn path(&self, session: SessionId, path: &Path, what: &str) -> Result<PathBuf, ControlError> {
        let cwd = {
            let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            let index = usize::try_from(session.0).ok().and_then(|id| id.checked_sub(1));
            index.and_then(|index| sessions.get(index).cloned())
        };
        let cwd = cwd.ok_or_else(|| ControlError::new("This session is gone.", ControlError::UNKNOWN_SESSION))?;
        hangar_sync::inside(&cwd, path).ok_or_else(|| ControlError::bad(format!("path must be {what}.")))
    }
}

/// What run_luau answers: the bridge's {"success", "returnValue", "output"} and the server's
/// `wrote`, or the error.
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
            let wrote = reply.get("wrote").and_then(|wrote| serde_json::from_value::<StudioWrite>(wrote.clone()).ok());
            let value = reply.get("returnValue").cloned().unwrap_or(Value::Null);
            // Why Studio may lack the latest file edits, when it ran anyway (see `Server::run_luau`).
            let unverified = reply.get("unsynced").and_then(Value::as_str).map(str::to_string);
            LuauResult { ok, value, output, wrote, unverified }
        }
        Err(error) => {
            LuauResult { ok: false, value: Value::String(error), output: Vec::new(), wrote: None, unverified: None }
        }
    }
}

impl Handler for Attach {
    fn register(&self, register: Register) -> Result<Registered, ControlError> {
        let session = {
            let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            sessions.push(register.cwd);
            SessionId(sessions.len() as u64)
        };
        let workspace = self.server.host().label(&self.target);
        let host = match self.status()?.sync.state {
            SyncState::Off => HostKind::Studio,
            _ => HostKind::Sync,
        };
        Ok(Registered {
            session,
            workspace,
            skills: Vec::new(),
            host,
            sides: Vec::new(),
            places: Vec::new(),
            guidance: Default::default(),
            no_game: false,
        })
    }

    fn run_luau(&self, _: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        Ok(luau_result(self.server.run_luau(&self.target, &call)))
    }

    fn studio(&self, _: SessionId, call: StudioCall) -> Result<StudioReply, ControlError> {
        let (result, wrote) = self
            .server
            .studio(&self.target, call.tool.name(), call.args, context(call.context))
            .map_err(ControlError::bad)?;
        Ok(StudioReply { result, wrote, unverified: None })
    }

    fn playtest(&self, _: SessionId, call: PlaytestCall) -> Result<PlaytestStatus, ControlError> {
        match call {
            PlaytestCall::Start { players } => {
                let mode = Playtest::with_players(players).map_err(ControlError::bad)?;
                self.server.start_playtest(&self.target, mode).map_err(ControlError::bad)?;
                Ok(PlaytestStatus { running: true, players, unverified: None })
            }
            PlaytestCall::Stop => {
                let players = self.status()?.playtest.map_or(1, Playtest::players);
                self.server.stop_playtest(&self.target).map_err(ControlError::bad)?;
                Ok(PlaytestStatus { running: false, players, unverified: None })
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
        self.server.render(&self.target, &call).map_err(ControlError::bad)
    }

    fn sync(&self, session: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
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
            SyncCall::Rojo(_) => Err(ControlError::bad("Only the Hangar app runs Rojo")),
            SyncCall::Resolve { keys, keep } => {
                Ok(SyncReply::Resolved { resolved: server.resolve(target, &keys, keep).map_err(ControlError::bad)? })
            }
            SyncCall::Select { path } => {
                let file = self.path(session, &path, "a file or folder inside your working directory")?;
                let selected = server.select(target, &file).map_err(ControlError::bad)?;
                Ok(SyncReply::Selected { selected })
            }
            SyncCall::Import { studio, path, name } => {
                let folder = self.path(session, &path, "a folder inside your working directory")?;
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
                let rbxl = "an .rbxl file inside your working directory";
                let out = self.path(session, &path, rbxl)?;
                if !out.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rbxl")) {
                    return Err(ControlError::bad(format!("path must be {rbxl}.")));
                }
                let place = crate::place_file(&self.status()?.folder).map_err(ControlError::bad)?;
                std::fs::write(&out, place)
                    .map_err(|e| ControlError::bad(format!("Could not write {}: {e}", out.display())))?;
                Ok(SyncReply::Built { built: out })
            }
        }
    }
}

/// Where Luau and Studio tools run.
pub fn context(context: LuauContext) -> Context {
    match context {
        LuauContext::Edit => Context::Edit,
        LuauContext::Server => Context::Server,
        LuauContext::Client => Context::Client,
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
        folder: status.folder,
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
        warning: status.sync.warning,
        rojo: status.sync.rojo,
    }
}

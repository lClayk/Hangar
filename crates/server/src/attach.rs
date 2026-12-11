//! The control API for one target of a server (see docs/sync.md, Attach): what hangar-sync serve
//! answers on its control port, and what Hangar MCP answers when it hosts the bridge itself, with a
//! Studio-only target. It offers `register`, `run_luau`, `studio`, `playtest`, `output`, `render`
//! and `sync` (status, barrier, resolve, select, import, build); tasks, Open Cloud, lanes and
//! skills are the Hangar app's.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use hangar_control::{
    ControlError, Handler, HostKind, LuauContext, LuauResult, Output, Playtest as PlaytestCall, PlaytestStatus,
    ReadOutput, Register, Registered, Render, Rendered, RunLuau, SessionId, StudioCall, StudioReply, SyncCall,
    SyncMode, SyncReply, TargetSync,
};
use hangar_core::{Level, StudioWrite, SyncState};
use serde_json::Value;

use crate::{Context, OutputLine, Playtest, SYNC_TIMEOUT, Server, Status, TargetId};

/// Answers the control API with one target of `server`; every session shares it.
pub struct Attach {
    server: Arc<Server>,
    target: TargetId,
    /// Each session's working directory, by its number (from 1, the low 32 bits of its id).
    sessions: Mutex<Vec<PathBuf>>,
    /// Random for each Attach, the high bits of every session id it gives: an id another host gave
    /// (the one whose port this host took over, or this one before it restarted) is refused as
    /// unknown, so its caller registers again, rather than taken for another session's.
    nonce: u64,
}

impl Attach {
    pub fn new(server: Arc<Server>, target: TargetId) -> Attach {
        // Twenty bits keep a session id below 2^53, exact as a JSON number anywhere.
        let nonce = RandomState::new().hash_one(std::process::id()) % ((1 << 20) - 1) + 1;
        Attach { server, target, sessions: Mutex::default(), nonce }
    }

    fn status(&self) -> Result<Status, ControlError> {
        self.server.status(&self.target).ok_or_else(|| ControlError::bad("The project is gone"))
    }

    /// The working directory of `session`, when this Attach gave it; every call checks it.
    fn cwd(&self, session: SessionId) -> Result<PathBuf, ControlError> {
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let number = (session.0 >> 32 == self.nonce).then(|| session.0 & u64::from(u32::MAX));
        let index = number.and_then(|number| usize::try_from(number).ok()?.checked_sub(1));
        let cwd = index.and_then(|index| sessions.get(index).cloned());
        cwd.ok_or_else(|| ControlError::new("This session is gone.", ControlError::UNKNOWN_SESSION))
    }

    /// `path`, relative to the session's working directory or absolute, when it is inside that
    /// directory; else the error, which says what `what` must be.
    fn path(&self, session: SessionId, path: &Path, what: &str) -> Result<PathBuf, ControlError> {
        let cwd = self.cwd(session)?;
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
                    context: LuauContext::Edit,
                    text: line.as_str().map_or_else(|| line.to_string(), str::to_string),
                    plugin: false,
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
            SessionId((self.nonce << 32) | sessions.len() as u64)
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
            folder: None,
        })
    }

    fn run_luau(&self, session: SessionId, call: RunLuau) -> Result<LuauResult, ControlError> {
        self.cwd(session)?;
        Ok(luau_result(self.server.run_luau(&self.target, &call)))
    }

    fn studio(&self, session: SessionId, call: StudioCall) -> Result<StudioReply, ControlError> {
        self.cwd(session)?;
        let (result, wrote) = self
            .server
            .studio(&self.target, call.tool.name(), call.args, context(call.context))
            .map_err(ControlError::bad)?;
        Ok(StudioReply { result, wrote, unverified: None })
    }

    fn playtest(&self, session: SessionId, call: PlaytestCall) -> Result<PlaytestStatus, ControlError> {
        self.cwd(session)?;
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

    fn output(&self, session: SessionId, call: ReadOutput) -> Result<Output, ControlError> {
        self.cwd(session)?;
        let page = self.server.output(&self.target, &call).map_err(ControlError::bad)?;
        Ok(Output { lines: page.lines.into_iter().map(OutputLine::into_control).collect() })
    }

    fn render(&self, session: SessionId, call: Render) -> Result<Rendered, ControlError> {
        self.cwd(session)?;
        self.server.render(&self.target, &call).map_err(ControlError::bad)
    }

    fn sync(&self, session: SessionId, call: SyncCall) -> Result<SyncReply, ControlError> {
        self.cwd(session)?;
        let server = &self.server;
        let target = &self.target;
        match call {
            SyncCall::Status => {
                let label = server.host().label(target);
                Ok(SyncReply::Status { targets: vec![target_sync(label, self.status()?)], studios: server.studios() })
            }
            SyncCall::Barrier => {
                let synced = server.sync_barrier(target, SYNC_TIMEOUT).map_err(ControlError::bad)?;
                Ok(SyncReply::Synced { synced, note: server.kept_once(target) })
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
                let place = crate::place_file(&self.status()?.folder, &SyncMode::Hangar).map_err(ControlError::bad)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Connection, Event, Host, OutputBatch, Poll, Route};
    use hangar_control::ClientInfo;

    struct Nobody;

    impl Host for Nobody {
        fn name(&self) -> String {
            "test".into()
        }
        fn emit(&self, _: Event) {}
        fn route(&self, _: u64, _: &Poll, _: Option<Connection>) -> Route {
            Route::default()
        }
        fn route_output(&self, _: &OutputBatch, _: Option<Connection>) -> Route {
            Route::default()
        }
    }

    #[test]
    fn a_host_refuses_session_ids_another_gave() {
        let dir = tempfile::tempdir().unwrap();
        let host = || {
            let server = Server::new(dir.path().join("data"), Nobody);
            let target = TargetId::place("Lobby");
            server.add_target(&target, dir.path(), None);
            Attach::new(server, target)
        };
        let register = |attach: &Attach, folder: &str| {
            let client = ClientInfo { name: "codex".into(), version: "1".into() };
            let register = Register { client, cwd: dir.path().join(folder), pid: 1, resume: None, game: None };
            attach.register(register).unwrap().session
        };
        // The host that took over the port numbers its sessions from 1 too, so the old host's first
        // id would name its own first session's folder.
        let (old, new) = (host(), host());
        let stale = register(&old, "a");
        let own = register(&new, "b");
        let select = || SyncCall::Select { path: dir.path().join("b/x.luau") };
        let refused = new.sync(stale, select()).unwrap_err();
        assert_eq!(refused.status, ControlError::UNKNOWN_SESSION, "{}", refused.message);
        let output = ReadOutput { after: None, limit: None, level: None, oldest: false };
        assert_eq!(new.output(stale, output).unwrap_err().status, ControlError::UNKNOWN_SESSION);
        // Its own passes the check, and fails only because nothing syncs here.
        assert_ne!(new.sync(own, select()).unwrap_err().status, ControlError::UNKNOWN_SESSION);
    }
}

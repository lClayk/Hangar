//! The `app` tool: agents change Hangar itself through the window's own commands. What a call comes
//! to and what asks the user first is `hangar_core::app_tool`; this finds the agent's files, records
//! the change like any approval, and runs it.

use hangar_core::app_tool::{self, Gate};

use super::*;
use crate::{backdrop, startup};

impl Hub {
    /// The settings as they are, for the window after an agent changed them.
    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    pub(super) fn change_app(&self, session: SessionId, call: AppCall) -> Result<ActionReply, ControlError> {
        let mut state = self.lock();
        let (workspace, agent) = self.working(&mut state, session)?;
        let (w, a) = find(&state.account, workspace, agent).ok_or_else(|| ControlError::bad("The agent is gone"))?;
        let done = |said: String| Ok(ActionReply::Done { env: Env::Live, result: Value::String(said) });
        if call == AppCall::Show {
            let mut shown = app_tool::show(&state.account, &state.settings, workspace);
            drop(state);
            shown["startup"] = json!(startup::enabled());
            return done(shown.to_string());
        }
        let s = &state.sessions[&session];
        let (cwd, copy) = (s.folder().to_path_buf(), s.copy.clone());
        let call = found(call, &state.account.workspaces[w], &cwd, &copy).map_err(ControlError::bad)?;
        let plan = call.plan(&state.account, &state.settings, workspace).map_err(ControlError::bad)?;
        if plan.says.is_empty() {
            return done("Nothing to change: it is that way already.".into());
        }
        let approve = match plan.gate(&state.account, &state.settings) {
            Gate::Free => false,
            Gate::Ask => true,
            Gate::User(why) => return Err(ControlError::bad(why)),
        };
        let env = if let AppCall::Rules { env, .. } = &call { *env } else { Env::Live };
        let action = hangar_core::Action::App;
        let change = hangar_core::Change { action, env, target: plan.says, detail: plan.detail, approve };
        Ok(self.ask_change(state, session, (w, a), copy, change, Job::App(call)))
    }

    /// Makes a change that is free or was approved, planned again on what is there now, and answers
    /// what it did. Blocks: a picture is read and scaled.
    pub(super) fn run_app(&self, workspace: WorkspaceId, call: &AppCall) -> Result<Value, ControlError> {
        let call = imported(call.clone()).map_err(ControlError::bad)?;
        let (plan, icon) = {
            let state = self.lock();
            let plan = call.plan(&state.account, &state.settings, workspace).map_err(ControlError::bad)?;
            (plan, game(&state, workspace)?.icon.clone())
        };
        for command in plan.commands {
            let replaced = matches!(command, Command::SetIcon { .. });
            let settled = matches!(command, Command::Settings(_));
            // The window saves its own changes; this one is saved here.
            if let Command::Settings(settings) = &command {
                settings.save().map_err(|error| ControlError::bad(format!("Could not save the settings: {error}")))?;
            }
            self.command(command);
            if settled {
                (self.resettled)();
            }
            if replaced && let Some(path) = icon.as_deref().and_then(hangar_core::custom_background) {
                let _ = std::fs::remove_file(path);
            }
        }
        if let AppCall::Settings { startup: Some(on), .. } = call {
            let set = startup::set(on);
            set.map_err(|error| ControlError::bad(format!("Could not change {}: {error}", startup::LABEL)))?;
            (self.resettled)();
        }
        Ok(Value::String(format!("Changed Hangar: {}.", plan.says)))
    }
}

/// `call` with the files and folders it names made absolute from `cwd`, or which is not there. A
/// folder in the agent's working copy (`copy`) is the same folder in the game's.
fn found(call: AppCall, game: &Workspace, cwd: &Path, copy: &Path) -> Result<AppCall, String> {
    let absolute = |path: &Path| normalize(&normalize(cwd).join(path));
    let picture = |path: &Path| {
        let path = absolute(path);
        if path.is_file() { Ok(path) } else { Err(format!("No picture at {}.", path.display())) }
    };
    let folder = |path: &Path| {
        let path = absolute(path);
        if !path.is_dir() {
            return Err(format!("No folder at {}.", path.display()));
        }
        Ok(match (&game.folder, relative(copy, &path)) {
            (Some(root), Some(rest)) if rest.as_os_str().is_empty() => root.clone(),
            (Some(root), Some(rest)) => root.join(rest),
            _ => path,
        })
    };
    Ok(match call {
        AppCall::Settings { mut settings, startup } => {
            if let Some(Value::String(file)) = settings.get_mut("background") {
                *file = picture(Path::new(file.as_str()))?.to_string_lossy().into_owned();
            }
            AppCall::Settings { settings, startup }
        }
        AppCall::Game(mut edit) => {
            // Blank goes back to the letter.
            if let Some(icon) = edit.icon.as_mut().filter(|icon| !icon.as_os_str().is_empty()) {
                *icon = picture(icon)?;
            }
            edit.folder = edit.folder.map(|path| folder(&path)).transpose()?;
            AppCall::Game(edit)
        }
        AppCall::Place(mut edit) => {
            edit.folder = edit.folder.map(|path| folder(&path)).transpose()?;
            AppCall::Place(edit)
        }
        call => call,
    })
}

/// `call` with Hangar's own copies of the pictures it names.
fn imported(mut call: AppCall) -> Result<AppCall, String> {
    match &mut call {
        AppCall::Settings { settings, .. } => {
            if let Some(Value::String(file)) = settings.get_mut("background") {
                *file = backdrop::import(Path::new(file.as_str()))?;
            }
        }
        AppCall::Game(edit) => {
            if let Some(icon) = edit.icon.as_mut().filter(|icon| !icon.as_os_str().is_empty()) {
                *icon = backdrop::import_icon(icon)?.into();
            }
        }
        _ => {}
    }
    Ok(call)
}

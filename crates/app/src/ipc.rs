//! The window process talks to the host over its own stdin and stdout, one JSON message per line,
//! as Rojo Manager's does: the pipes are the child's, so no name can collide with another app's,
//! and the window exits when the host goes away. The host sends the state to draw whenever it
//! changes; the window sends one `Command` per change the user makes.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use hangar_core::{AgentId, Command, Keep, RojoAction, RojoDone, Settings, WorkspaceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hub::KeyCheck;

/// The page a shown window opens on: a game's Inbox, an agent's page, or Keys, as what a clicked
/// notification was about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Open {
    Inbox(WorkspaceId),
    Agent(AgentId),
    Keys,
}
use crate::sources::{Offered, SourceCheck};
use crate::updates::UpdateState;
use hangar_core::skills::Remote;

/// Window to host.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum ToHost {
    Command {
        command: Command,
    },
    /// The memory each open lane Studio uses; the answer is `LaneMemory`, carrying `id`.
    LaneMemory {
        id: u64,
    },
    /// Ask Roblox about a pasted secret; the answer carries the same `id`.
    CheckKey {
        id: u64,
        secret: String,
    },
    /// The working copy's diff of `file`, which the agent changed; the answer carries `id`.
    Diff {
        id: u64,
        workspace: WorkspaceId,
        agent: AgentId,
        file: String,
    },
    /// Revert the agent's Studio changes `changes` (their ids); the answer is `reverted`.
    Revert {
        workspace: WorkspaceId,
        agent: AgentId,
        changes: Vec<String>,
    },
    /// The whole sync log of place `place` (`lane` 0) or its lane; the answer carries `id`.
    SyncLog {
        id: u64,
        workspace: WorkspaceId,
        place: String,
        lane: u8,
    },
    /// Settle where place `place`'s Studio (`lane` None) or its lane's and the files disagree, by
    /// `Divergence::key` (none: all of them), keeping `keep`'s side; the answer carries `id`.
    Resolve {
        id: u64,
        workspace: WorkspaceId,
        place: String,
        lane: Option<u8>,
        keys: Vec<String>,
        keep: Keep,
    },
    /// Do `action` with Rojo for place `place` (`lane` 0) or its lane; the answer carries `id`.
    Rojo {
        id: u64,
        workspace: WorkspaceId,
        place: String,
        lane: u8,
        action: RojoAction,
    },
    /// Ask Roblox again about the secret stored for key `key` (its id); the host reads the secret
    /// itself, so it never reaches the window.
    RecheckKey {
        key: String,
    },
    /// Check workspace `workspace`'s linked skills against GitHub: those not checked within the
    /// hour, or all with `force`. The answer is `skill_checks`.
    CheckSkills {
        workspace: WorkspaceId,
        force: bool,
    },
    /// The skill files a pasted GitHub link offers; the answer carries `id`.
    GithubOffered {
        id: u64,
        url: String,
    },
    /// Fetch these GitHub files to import as skills; the answer carries `id`.
    GithubFetch {
        id: u64,
        urls: Vec<String>,
    },
    /// Check for an app update now.
    CheckUpdates,
    /// Install the newest app update and restart; unless `anyway`, only while no agent is using
    /// Hangar (`Hub::agents_using`), else the host answers `AgentsWorking`.
    InstallUpdate {
        anyway: bool,
    },
    /// Quit cleanly and start again (Settings > About).
    Restart,
    /// A usage event for telemetry; the host drops it unless the user shares usage data.
    Track {
        event: crate::telemetry::Usage,
    },
    /// A state could not be read or merged (`Snapshot::merge`): send every agent's events again.
    Resync,
    /// The window is closing: a show request from now on opens a new window instead of reaching
    /// this one while its process winds down.
    Closing,
}

/// Host to window.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum ToWindow {
    /// The state to draw: a `hangar_core::Snapshot`.
    State {
        snapshot: Value,
    },
    LaneMemory {
        id: u64,
        memory: Vec<LaneMemory>,
    },
    KeyChecked {
        id: u64,
        result: Result<KeyCheck, String>,
    },
    KeyRechecked {
        key: String,
        result: Result<KeyCheck, String>,
    },
    /// Come to the front, on the page `open` names, if any.
    Show {
        open: Option<Open>,
    },
    Diff {
        id: u64,
        /// The diff, None when the folder has no git history, or why it could not be read.
        result: Result<Option<String>, String>,
        /// The file itself, for Open in editor.
        path: Option<PathBuf>,
    },
    SyncLog {
        id: u64,
        lines: Vec<String>,
    },
    Rojo {
        id: u64,
        result: Result<RojoDone, String>,
    },
    /// How a `Resolve` went: what was kept, or why nothing was.
    Resolved {
        id: u64,
        result: Result<String, String>,
    },
    /// How a revert went: what to tell the user, or why nothing was reverted.
    Reverted {
        result: Result<String, String>,
    },
    /// What checking linked skills against GitHub found, one per source.
    SkillChecks {
        checks: Vec<SourceCheck>,
    },
    GithubOffered {
        id: u64,
        result: Result<Vec<Offered>, String>,
    },
    GithubFetched {
        id: u64,
        result: Result<Vec<Remote>, String>,
    },
    /// An agent changed the settings, which the host saved: these replace the window's.
    Settings {
        settings: Box<Settings>,
    },
    /// Where app updates stand, when the window opens and whenever it changes.
    Updates {
        state: UpdateState,
    },
    /// The last run or window ended without a clean exit; sent once, to the next window.
    Unclean {
        what: Unclean,
    },
    /// An update waits: these agents are using Hangar, so the window asks before it restarts.
    AgentsWorking {
        names: Vec<String>,
    },
}

/// The memory one lane Studio uses, with its playtest Studios, for the Studio list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneMemory {
    pub workspace: WorkspaceId,
    pub place: String,
    pub lane: u8,
    pub bytes: u64,
}

/// What ended without a clean exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unclean {
    /// The host's last run.
    Host,
    /// The window process, while the host kept running.
    Window,
}

pub fn line(message: &impl Serialize) -> String {
    serde_json::to_string(message).expect("messages serialize")
}

/// `ToWindow::State`'s line around a snapshot already encoded (`Snapshot::encode`), so the host
/// never builds it as a `Value` first.
pub fn state_line(snapshot: &str) -> String {
    format!(r#"{{"message":"state","snapshot":{snapshot}}}"#)
}

/// The window's way to the host: its stdout.
pub struct Link {
    out: Mutex<std::io::Stdout>,
    /// Something was sent since `take_sent` last asked.
    sent: AtomicBool,
}

impl Link {
    pub fn new() -> Link {
        Link { out: Mutex::new(std::io::stdout()), sent: AtomicBool::new(false) }
    }

    pub fn send(&self, message: &ToHost) {
        self.sent.store(true, Ordering::SeqCst);
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        // A host that is gone ends this process through stdin; nothing to do here.
        let _ = writeln!(out, "{}", line(message)).and_then(|()| out.flush());
    }

    /// Whether the window sent anything since the last call. The window applies its commands to
    /// its own copy first, so a state from the host after one is taken even when it is the same
    /// as the last: it may undo a command the host refused.
    pub fn take_sent(&self) -> bool {
        self.sent.swap(false, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_line_reads_as_the_state_message() {
        let line = state_line(r#"{"notice":"Rojo is not installed"}"#);
        let Ok(ToWindow::State { snapshot }) = serde_json::from_str(&line) else { panic!("not a state message") };
        assert_eq!(snapshot, serde_json::json!({ "notice": "Rojo is not installed" }));
    }
}

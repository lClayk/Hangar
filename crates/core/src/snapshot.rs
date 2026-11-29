//! What the window draws, sent by the host after every change: the account with the runtime state
//! account.json leaves out (each agent's events and Studio Output, each place's sync state), the
//! lane Studios the places engine runs, and the last problem to show. Skills are not in it: they
//! are files in each game's repo, which the window reads itself.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Account, Agent, Event, OutputLine, Studio, SyncState, WorkspaceId};

pub struct Snapshot {
    pub account: Account,
    pub studios: Vec<LaneStudio>,
    /// The last thing that went wrong in the host, such as a server that would not start.
    pub notice: Option<String>,
    pub bridge: BridgeStatus,
}

/// Hangar's Studio bridge plugin, as Settings shows it. The host reads it when it starts a window
/// and after each install.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct BridgeStatus {
    /// The plugin file is in Studio's Plugins folder.
    pub installed: bool,
    /// The installed bridge's version and the Rojo version it was built from, when Hangar recorded
    /// them.
    pub version: Option<u32>,
    pub rojo: Option<String>,
    /// The bridge version this Hangar carries.
    pub bundled: u32,
    /// What the install needs and cannot find ("Rojo", "Lune").
    pub missing: Vec<String>,
    pub installing: bool,
    /// How the last install went: what it did, or why it failed.
    pub last: Option<Result<String, String>>,
}

impl BridgeStatus {
    /// Installed, and known to be the version this Hangar carries.
    pub fn current(&self) -> bool {
        self.installed && self.version == Some(self.bundled)
    }
}

/// A Studio the engine runs for a lane: the agents working in `folder` on `place`, numbered
/// `lane` within the place (see `Agent::lane`).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LaneStudio {
    pub workspace: WorkspaceId,
    pub place: String,
    pub lane: u8,
    pub folder: PathBuf,
    pub studio: Studio,
    /// The lane's own Rojo server.
    pub sync: SyncState,
}

#[derive(Serialize)]
struct Out<'a> {
    account: &'a Account,
    live: Vec<LiveOut<'a>>,
    studios: &'a [LaneStudio],
    notice: Option<&'a str>,
    bridge: &'a BridgeStatus,
}

#[derive(Serialize)]
struct LiveOut<'a> {
    agents: Vec<AgentOut<'a>>,
    sync: Vec<SyncState>,
}

#[derive(Serialize)]
struct AgentOut<'a> {
    #[serde(flatten)]
    agent: &'a Agent,
    events: &'a [Event],
    output: &'a [OutputLine],
}

#[derive(Deserialize)]
struct In {
    account: Account,
    live: Vec<LiveIn>,
    studios: Vec<LaneStudio>,
    notice: Option<String>,
    bridge: BridgeStatus,
}

#[derive(Deserialize)]
struct LiveIn {
    agents: Vec<AgentIn>,
    sync: Vec<SyncState>,
}

#[derive(Deserialize)]
struct AgentIn {
    #[serde(flatten)]
    agent: Agent,
    events: Vec<Event>,
    output: Vec<OutputLine>,
}

impl Snapshot {
    /// The snapshot as JSON, for the pipe.
    pub fn encode(
        account: &Account,
        studios: &[LaneStudio],
        notice: Option<&str>,
        bridge: &BridgeStatus,
    ) -> serde_json::Value {
        let live = account
            .workspaces
            .iter()
            .map(|w| LiveOut {
                agents: w
                    .agents
                    .iter()
                    .map(|agent| AgentOut { agent, events: &agent.events, output: &agent.output })
                    .collect(),
                sync: w.places.iter().map(|p| p.sync).collect(),
            })
            .collect();
        serde_json::to_value(Out { account, live, studios, notice, bridge }).expect("snapshots serialize")
    }

    pub fn decode(value: serde_json::Value) -> serde_json::Result<Snapshot> {
        let In { mut account, live, studios, notice, bridge } = serde_json::from_value(value)?;
        for (workspace, live) in account.workspaces.iter_mut().zip(live) {
            workspace.agents = live
                .agents
                .into_iter()
                .map(|AgentIn { mut agent, events, output }| {
                    agent.events = events;
                    agent.output = output;
                    agent
                })
                .collect();
            for (place, sync) in workspace.places.iter_mut().zip(live.sync) {
                place.sync = sync;
            }
        }
        Ok(Snapshot { account, studios, notice, bridge })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    #[test]
    fn snapshots_carry_what_account_json_leaves_out() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = crate::demo::account(now, &std::env::temp_dir().join("HangarSnapshotTest"));
        account.workspaces[0].places[0].sync = SyncState::Connected;
        let studio = LaneStudio {
            workspace: account.workspaces[0].id,
            place: "Lobby".into(),
            lane: 1,
            folder: "C:/MyGame/Lobby".into(),
            studio: Studio::Hidden,
            sync: SyncState::Connected,
        };
        let bridge = BridgeStatus { installed: true, version: Some(2), bundled: 3, ..BridgeStatus::default() };
        let value = Snapshot::encode(&account, std::slice::from_ref(&studio), Some("Rojo is not installed"), &bridge);
        // Through text, as the pipe carries it.
        let back = Snapshot::decode(serde_json::from_str(&value.to_string()).unwrap()).unwrap();
        let (sent, got) = (&account.workspaces[0], &back.account.workspaces[0]);
        assert_eq!(got.places[0].sync, SyncState::Connected);
        assert_eq!(got.agents.len(), sent.agents.len());
        assert_eq!(got.agents[0].events.len(), sent.agents[0].events.len());
        assert_eq!(got.agents[0].output.len(), sent.agents[0].output.len());
        assert_eq!(got.pending().count(), 1, "the demo's approval still waits");
        assert_eq!((back.studios, back.notice.as_deref()), (vec![studio], Some("Rojo is not installed")));
        assert_eq!(back.bridge, bridge);
    }
}

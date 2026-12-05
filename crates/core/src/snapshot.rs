//! What the window draws, sent by the host after every change: the account with the runtime state
//! account.json leaves out (each agent's events and Studio Output, each place's sync state), the
//! lane Studios the places engine runs, and the last problem to show. Skills are not in it: they
//! are files in each game's repo, which the window reads itself.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Account, Agent, Event, OutputLine, Studio, SyncStatus, WorkspaceId};

pub struct Snapshot {
    pub account: Account,
    pub studios: Vec<LaneStudio>,
    /// The last thing that went wrong in the host, such as a server that would not start.
    pub notice: Option<String>,
    pub bridge: BridgeStatus,
    /// Studios whose Hangar bridge is active, in Edit mode: what Import place can read from.
    pub open: Vec<OpenStudio>,
    /// The Studios in `open` that sync a game's place themselves (lane 0).
    pub places: Vec<PlaceStudio>,
}

/// A Studio in `Snapshot::open`, by its bridge, that syncs a game's place itself (lane 0). The
/// Studios list hides and closes it only when Hangar opened it, so it is never lost hidden.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlaceStudio {
    pub bridge: u64,
    pub workspace: WorkspaceId,
    pub place: String,
    pub studio: Studio,
    /// Hangar opened it, so it may hide and close it.
    pub opened: bool,
}

/// A Studio with an active Hangar bridge, in Edit mode.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct OpenStudio {
    /// The bridge's id, which Import place names it by.
    pub bridge: u64,
    /// Its PlaceId and GameId; 0 for a place file.
    pub place_id: u64,
    pub universe_id: u64,
    /// The place's name in Studio (a place file's name for an unpublished place).
    pub name: String,
    /// The place or lane it syncs, as "Lobby" or "Lobby lane 2"; none when it is no target's.
    pub syncs: Option<String>,
}

/// Hangar's Studio bridge plugin, as Settings shows it. The host reads it when it starts a window
/// and after each install.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct BridgeStatus {
    /// The plugin file is in Studio's Plugins folder.
    pub installed: bool,
    /// The installed bridge's version, when Hangar recorded it.
    pub version: Option<u32>,
    /// The bridge version this Hangar carries.
    pub bundled: u32,
    pub installing: bool,
    /// How the last install went: what it did, or why it failed.
    pub last: Option<Result<String, String>>,
    #[serde(default)]
    pub rojo: RojoPlugin,
}

/// The Rojo plugin Hangar connects by itself, as Settings shows it.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct RojoPlugin {
    pub state: RojoPluginState,
    pub installing: bool,
    /// How the last install went: what it did, or why it failed.
    pub last: Option<Result<String, String>>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum RojoPluginState {
    #[default]
    Missing,
    /// Built from Rojo `rojo`'s plugin, with the module this Hangar carries when `current`.
    Installed { rojo: String, current: bool },
    /// Rojo Manager's Rojo plugin is there instead; Hangar leaves it alone until the user replaces it.
    RojoManager,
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
    /// The lane's own sync.
    pub sync: SyncStatus,
    /// The players of a playtest running in its Studio (0 for a server-only Run).
    #[serde(default)]
    pub playtest: Option<u8>,
}

#[derive(Serialize)]
struct Out<'a> {
    account: &'a Account,
    live: Vec<LiveOut<'a>>,
    studios: &'a [LaneStudio],
    notice: Option<&'a str>,
    bridge: &'a BridgeStatus,
    open: &'a [OpenStudio],
    places: &'a [PlaceStudio],
}

#[derive(Serialize)]
struct LiveOut<'a> {
    agents: Vec<AgentOut<'a>>,
    sync: Vec<&'a SyncStatus>,
}

#[derive(Serialize)]
struct AgentOut<'a> {
    #[serde(flatten)]
    agent: &'a Agent,
    events: &'a [Event],
    output: &'a [OutputLine],
    connected: bool,
}

#[derive(Deserialize)]
struct In {
    account: Account,
    live: Vec<LiveIn>,
    studios: Vec<LaneStudio>,
    notice: Option<String>,
    bridge: BridgeStatus,
    #[serde(default)]
    open: Vec<OpenStudio>,
    #[serde(default)]
    places: Vec<PlaceStudio>,
}

#[derive(Deserialize)]
struct LiveIn {
    agents: Vec<AgentIn>,
    sync: Vec<SyncStatus>,
}

#[derive(Deserialize)]
struct AgentIn {
    #[serde(flatten)]
    agent: Agent,
    events: Vec<Event>,
    output: Vec<OutputLine>,
    #[serde(default)]
    connected: bool,
}

impl Snapshot {
    /// The snapshot as JSON, for the pipe.
    pub fn encode(
        account: &Account,
        studios: &[LaneStudio],
        notice: Option<&str>,
        bridge: &BridgeStatus,
        open: &[OpenStudio],
        places: &[PlaceStudio],
    ) -> serde_json::Value {
        let live = account
            .workspaces
            .iter()
            .map(|w| LiveOut {
                // Entries no agent started yet stay with the host (`Agent::started`).
                agents: w
                    .agents
                    .iter()
                    .filter(|agent| agent.started)
                    .map(|agent| AgentOut {
                        agent,
                        events: &agent.events,
                        output: &agent.output,
                        connected: agent.connected,
                    })
                    .collect(),
                sync: w.places.iter().map(|p| &p.sync).collect(),
            })
            .collect();
        serde_json::to_value(Out { account, live, studios, notice, bridge, open, places }).expect("snapshots serialize")
    }

    pub fn decode(value: serde_json::Value) -> serde_json::Result<Snapshot> {
        let In { mut account, live, studios, notice, bridge, open, places } = serde_json::from_value(value)?;
        for (workspace, live) in account.workspaces.iter_mut().zip(live) {
            workspace.agents = live
                .agents
                .into_iter()
                .map(|AgentIn { mut agent, events, output, connected }| {
                    (agent.events, agent.output, agent.connected) = (events, output, connected);
                    agent
                })
                .collect();
            for (place, sync) in workspace.places.iter_mut().zip(live.sync) {
                place.sync = sync;
            }
        }
        Ok(Snapshot { account, studios, notice, bridge, open, places })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    fn connected() -> SyncStatus {
        SyncStatus { state: crate::SyncState::Connected, ..SyncStatus::default() }
    }

    #[test]
    fn snapshots_carry_what_account_json_leaves_out() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = crate::demo::account(now, &std::env::temp_dir().join("HangarSnapshotTest"));
        account.workspaces[0].places[0].sync = SyncStatus { revision: 7, ..connected() };
        let studio = LaneStudio {
            workspace: account.workspaces[0].id,
            place: "Lobby".into(),
            lane: 1,
            folder: "C:/MyGame/Lobby".into(),
            studio: Studio::Hidden,
            sync: connected(),
            playtest: Some(2),
        };
        let bridge = BridgeStatus { installed: true, version: Some(2), bundled: 3, ..BridgeStatus::default() };
        let open = OpenStudio { bridge: 7, place_id: 0, universe_id: 0, name: "Lobby.rbxl".into(), syncs: None };
        let place = PlaceStudio {
            bridge: 7,
            workspace: account.workspaces[0].id,
            place: "Lobby".into(),
            studio: Studio::Hidden,
            opened: true,
        };
        let value = Snapshot::encode(
            &account,
            std::slice::from_ref(&studio),
            Some("Rojo is not installed"),
            &bridge,
            std::slice::from_ref(&open),
            std::slice::from_ref(&place),
        );
        // Through text, as the pipe carries it.
        let back = Snapshot::decode(serde_json::from_str(&value.to_string()).unwrap()).unwrap();
        let (sent, got) = (&account.workspaces[0], &back.account.workspaces[0]);
        assert_eq!(got.places[0].sync, SyncStatus { revision: 7, ..connected() });
        assert_eq!(got.agents.len(), sent.agents.len());
        assert_eq!(got.agents[0].events.len(), sent.agents[0].events.len());
        assert_eq!(got.agents[0].output.len(), sent.agents[0].output.len());
        assert_eq!(got.agents[0].connected, sent.agents[0].connected);
        assert_eq!(got.pending().count(), 1, "the demo's approval still waits");
        assert_eq!((back.studios, back.notice.as_deref()), (vec![studio], Some("Rojo is not installed")));
        assert_eq!((back.bridge, back.open, back.places), (bridge, vec![open], vec![place]));
    }
}

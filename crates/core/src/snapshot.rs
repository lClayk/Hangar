//! What the window draws, sent by the host after every change: the account with the runtime state
//! account.json leaves out (each agent's events and Studio Output, each place's sync state), the
//! lane Studios the places engine runs, and the last problem to show. Skills are not in it: they
//! are files in each game's repo, which the window reads itself.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::{Account, Agent, AgentId, Event, OutputLine, Studio, SyncStatus, WorkspaceId};

/// An agent's append-only history, with occasional corrections (an approval, a revert or a diff).
/// Each window needs only a cursor, even for an agent with years of events. All mutable access
/// records the first event it could change. Appending needs no record, just the new length.
pub struct Events {
    items: Vec<Event>,
    /// A replacement history can have the same agent id, length and edit count.
    id: u64,
    /// (revision, index) in increasing order. An earlier correction supersedes later indexes:
    /// a window receiving that suffix gets them too. At most one entry per edited event.
    edits: Vec<(usize, usize)>,
}

impl From<Vec<Event>> for Events {
    fn from(items: Vec<Event>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { items, id: NEXT.fetch_add(1, Ordering::Relaxed), edits: Vec::new() }
    }
}

impl Default for Events {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl std::ops::Deref for Events {
    type Target = [Event];

    fn deref(&self) -> &[Event] {
        &self.items
    }
}

impl Events {
    pub fn push(&mut self, event: Event) {
        self.items.push(event);
    }

    fn revision(&self) -> usize {
        self.edits.last().map_or(0, |&(rev, _)| rev)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut Event> {
        let next = self.revision() + 1;
        let event = self.items.get_mut(index)?;
        while self.edits.last().is_some_and(|&(_, at)| at >= index) {
            self.edits.pop();
        }
        self.edits.push((next, index));
        Some(event)
    }

    /// The common prefix of this history and what this particular window has.
    fn advance(&self, had: &mut Had) -> usize {
        if self.id != had.history {
            *had = Had { history: self.id, ..Had::default() };
        }
        let mut from = had.len;
        if had.revision != self.revision() {
            let first = self.edits.partition_point(|&(rev, _)| rev <= had.revision);
            from = from.min(self.edits[first].1);
        }
        had.revision = self.revision();
        had.len = self.len();
        from
    }
}

/// What the window already has of each agent, as the snapshots sent so far left it. Each snapshot
/// sends an agent's events only from the first one that differs, and only the Output lines printed
/// since the last one, so weeks of history and a busy Studio's Output cross the pipe once. The
/// host keeps one per window; a new window, or one that lost track (`Snapshot::merge`), starts
/// from an empty one.
#[derive(Default)]
pub struct Sent(HashMap<AgentId, Had>);

/// What the window has of one agent.
#[derive(Default)]
struct Had {
    history: u64,
    revision: usize,
    len: usize,
    /// `Agent::printed` as the window last heard it; None before its Output was sent.
    printed: Option<u64>,
}

pub struct Snapshot {
    /// The account, with each agent's events from the index `from` holds for it (all of them when
    /// it holds none), and only its Output lines printed since the last snapshot when `kept` holds
    /// how many of the window's newest it keeps, until `merge` puts back the ones left out.
    pub account: Account,
    from: HashMap<AgentId, usize>,
    kept: HashMap<AgentId, usize>,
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
/// Studios list hides it only when Hangar opened it, so it is never lost hidden.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlaceStudio {
    pub bridge: u64,
    pub workspace: WorkspaceId,
    pub place: String,
    pub studio: Studio,
    /// Hangar opened it, so it may hide it, and closes it itself.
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
    /// The installed bridge's version, when Hangar recorded it; another build of `bundled` than
    /// this Hangar's counts as the version before it.
    pub version: Option<u32>,
    /// That bridge is another build of `bundled`, which `version` counts as one older: shown as an
    /// older build of this version, never as the version before it.
    #[serde(default)]
    pub older_build: bool,
    /// The bridge version this Hangar carries.
    pub bundled: u32,
    pub installing: bool,
    /// How the last install went: what it did, or why it failed.
    pub last: Option<Result<String, String>>,
    #[serde(default)]
    pub rojo: RojoPlugin,
    /// An update of the older bridge Hangar installed waits for every Studio to close.
    #[serde(default)]
    pub update_waits: bool,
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
    pub playtest: Option<u8>,
    /// It runs on Hangar's own desktop, so showing it opens it again, which ends its playtest.
    #[serde(default)]
    pub reopens: bool,
    /// The user closed it, and Hangar could not save what lives only there: closing it again ends it
    /// anyway, once they agree.
    #[serde(default)]
    pub stuck: bool,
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
    /// Where `events` starts in the agent's events; the window has the ones before.
    #[serde(skip_serializing_if = "is_zero")]
    events_from: usize,
    events: &'a [Event],
    /// How many of the window's newest Output lines stay before `output`; none replaces them all.
    #[serde(skip_serializing_if = "is_zero")]
    output_kept: usize,
    output: OutputSince<'a>,
    connected: bool,
}

/// A suffix of the ring buffer, including when it wraps, in the same JSON array as before.
struct OutputSince<'a>(&'a VecDeque<OutputLine>, usize);

impl Serialize for OutputSince<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.range(self.1..))
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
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
    #[serde(default)]
    events_from: usize,
    events: Vec<Event>,
    #[serde(default)]
    output_kept: usize,
    output: VecDeque<OutputLine>,
    #[serde(default)]
    connected: bool,
}

impl Snapshot {
    /// The snapshot as JSON text, for the pipe, with each agent's events from the first one `sent`
    /// does not have as it is now, and its Output lines printed since; `sent` then has them all.
    pub fn encode(
        account: &Account,
        studios: &[LaneStudio],
        notice: Option<&str>,
        bridge: &BridgeStatus,
        open: &[OpenStudio],
        places: &[PlaceStudio],
        sent: &mut Sent,
    ) -> String {
        let mut live = Vec::new();
        let mut agents_in = HashSet::new();
        for w in &account.workspaces {
            let mut agents = Vec::new();
            // Entries no agent started yet stay with the host (`Agent::started`).
            for agent in w.agents.iter().filter(|agent| agent.started) {
                agents_in.insert(agent.id);
                let had = sent.0.entry(agent.id).or_default();
                let from = agent.events.advance(had);
                // The lines printed since, when the window still has the ones before them.
                let printed = had.printed.and_then(|printed| agent.printed.checked_sub(printed));
                let new = printed.and_then(|new| usize::try_from(new).ok()).filter(|new| *new <= agent.output.len());
                let output_kept = new.map_or(0, |new| agent.output.len() - new);
                had.printed = Some(agent.printed);
                agents.push(AgentOut {
                    agent,
                    events_from: from,
                    events: &agent.events[from..],
                    output_kept,
                    output: OutputSince(&agent.output, output_kept),
                    connected: agent.connected,
                });
            }
            live.push(LiveOut { agents, sync: w.places.iter().map(|p| &p.sync).collect() });
        }
        sent.0.retain(|id, _| agents_in.contains(id));
        let out = Out { account, live, studios, notice, bridge, open, places };
        serde_json::to_string(&out).expect("snapshots serialize")
    }

    /// A snapshot from the pipe. Agents whose events start later than their first, or whose Output
    /// keeps lines the window has, wait for `merge`.
    pub fn decode(value: serde_json::Value) -> serde_json::Result<Snapshot> {
        let In { mut account, live, studios, notice, bridge, open, places } = serde_json::from_value(value)?;
        let (mut from, mut kept) = (HashMap::new(), HashMap::new());
        for (workspace, live) in account.workspaces.iter_mut().zip(live) {
            workspace.agents = live
                .agents
                .into_iter()
                .map(|AgentIn { mut agent, events_from, events, output_kept, output, connected }| {
                    if events_from > 0 {
                        from.insert(agent.id, events_from);
                    }
                    if output_kept > 0 {
                        kept.insert(agent.id, output_kept);
                    }
                    (agent.events, agent.output, agent.connected) = (events.into(), output, connected);
                    agent
                })
                .collect();
            for (place, sync) in workspace.places.iter_mut().zip(live.sync) {
                place.sync = sync;
            }
        }
        Ok(Snapshot { account, from, kept, studios, notice, bridge, open, places })
    }

    /// Moves the events and Output lines each agent's entry left out from `had`, the window's copy
    /// as the last snapshot left it. False, with `had` untouched, when it lacks some (a snapshot
    /// was lost): the host must send them all again.
    pub fn merge(&mut self, had: &mut Account) -> bool {
        if self.from.is_empty() && self.kept.is_empty() {
            return true;
        }
        let mut old: HashMap<AgentId, &mut Agent> =
            had.workspaces.iter_mut().flat_map(|w| &mut w.agents).map(|a| (a.id, a)).collect();
        let has = |id: &AgentId, from: &usize| old.get(id).is_some_and(|old| old.events.len() >= *from);
        let keeps = |id: &AgentId, kept: &usize| old.get(id).is_some_and(|old| old.output.len() >= *kept);
        if !self.from.iter().all(|(id, from)| has(id, from)) || !self.kept.iter().all(|(id, kept)| keeps(id, kept)) {
            return false;
        }
        for agent in self.account.workspaces.iter_mut().flat_map(|w| &mut w.agents) {
            let Some(old) = old.get_mut(&agent.id) else { continue };
            if let Some(&from) = self.from.get(&agent.id) {
                let mut events = std::mem::take(&mut old.events.items);
                events.truncate(from);
                events.append(&mut agent.events.items);
                agent.events.items = events;
            }
            if let Some(&kept) = self.kept.get(&agent.id) {
                let mut output = std::mem::take(&mut old.output);
                output.drain(..output.len() - kept);
                output.append(&mut agent.output);
                agent.output = output;
            }
        }
        self.from.clear();
        self.kept.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::EventKind;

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
            reopens: true,
            stuck: true,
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
        let mut sent = Sent::default();
        let value = Snapshot::encode(
            &account,
            std::slice::from_ref(&studio),
            Some("Rojo is not installed"),
            &bridge,
            std::slice::from_ref(&open),
            std::slice::from_ref(&place),
            &mut sent,
        );
        // Through text, as the pipe carries it.
        let mut back = Snapshot::decode(serde_json::from_str(&value.to_string()).unwrap()).unwrap();
        assert!(back.merge(&mut Account::default()), "a first snapshot carries every event");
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

    /// Through the pipe as the window takes it: decoded, then merged into its copy.
    fn send(account: &Account, sent: &mut Sent, had: &mut Account) -> (serde_json::Value, bool) {
        let text = Snapshot::encode(account, &[], None, &BridgeStatus::default(), &[], &[], sent);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut back = Snapshot::decode(value.clone()).unwrap();
        let merged = back.merge(had);
        if merged {
            *had = back.account;
        }
        (value, merged)
    }

    #[test]
    fn cursors_follow_corrections_independently_and_reset_on_replacement() {
        let event = Event { at: SystemTime::UNIX_EPOCH, kind: EventKind::Started };
        let mut history = Events::from(vec![event.clone(); 10]);
        let (mut a, mut b) = (Had::default(), Had::default());
        assert_eq!(history.advance(&mut a), 0);
        assert_eq!(history.advance(&mut b), 0);
        history.get_mut(7).unwrap().kind = EventKind::Ended;
        history.get_mut(3).unwrap().kind = EventKind::Reconnected;
        assert_eq!(history.advance(&mut a), 3);
        history.get_mut(6).unwrap().kind = EventKind::Ended;
        history.push(event.clone());
        assert_eq!(history.advance(&mut a), 6);
        assert_eq!(history.advance(&mut b), 3);
        for _ in 0..100 {
            history.get_mut(6).unwrap().kind = EventKind::Reconnected;
        }
        assert_eq!(history.edits.len(), 2);
        assert_eq!(history.advance(&mut a), 6);
        history.push(event.clone());
        assert_eq!(history.advance(&mut a), 11);
        assert_eq!(Events::from(vec![event; 12]).advance(&mut a), 0);
    }

    #[test]
    fn events_and_output_cross_once_and_changed_events_again() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = crate::demo::account(now, &std::env::temp_dir().join("HangarSnapshotTest"));
        let (mut sent, mut had) = (Sent::default(), Account::default());
        send(&account, &mut sent, &mut had);
        let events = |account: &Account| account.workspaces[0].agents[0].events.to_vec();
        let sent_events = |value: &serde_json::Value| value["live"][0]["agents"][0]["events"].as_array().unwrap().len();

        let (value, merged) = send(&account, &mut sent, &mut had);
        assert!(merged);
        assert_eq!(sent_events(&value), 0, "nothing new, nothing sent");
        assert_eq!(events(&had), events(&account));

        // The approval waiting is answered: it and what follows go again, the rest stays.
        let (_, waiting) = account.workspaces[0].pending().next().unwrap();
        let agent = &mut account.workspaces[0].agents[0];
        agent.decide(waiting, crate::Decision::Allow);
        agent.events.push(Event { at: now, kind: EventKind::Ended });
        let (value, merged) = send(&account, &mut sent, &mut had);
        assert!(merged);
        assert_eq!(value["live"][0]["agents"][0]["events_from"], waiting);
        assert_eq!(sent_events(&value), account.workspaces[0].agents[0].events.len() - waiting);
        assert_eq!(events(&had), events(&account));

        // Only the Output lines printed since cross, and the window keeps its newest beside them;
        // more than the host keeps replace them all.
        let line = |text: &str| OutputLine { at: now, level: crate::Level::Output, text: text.into(), refs: vec![] };
        let output = |account: &Account| -> Vec<String> {
            account.workspaces[0].agents[0].output.iter().map(|line| line.text.clone()).collect()
        };
        let sent_output = |value: &serde_json::Value| value["live"][0]["agents"][0]["output"].as_array().unwrap().len();
        for (printed, crossed) in [(&["one"][..], 1), (&["two", "three", "four", "five"][..], 3), (&["six"][..], 1)] {
            for &text in printed {
                account.workspaces[0].agents[0].print(line(text), 3);
            }
            let (value, merged) = send(&account, &mut sent, &mut had);
            assert!(merged);
            assert_eq!(sent_output(&value), crossed);
            assert_eq!(output(&had), output(&account));
        }
        assert_eq!(output(&had), ["four", "five", "six"]);

        // A window that lost a snapshot keeps what it has and asks for everything again.
        account.workspaces[0].agents[0].events.push(Event { at: now, kind: EventKind::Reconnected });
        let mut lost = Account::default();
        assert!(!send(&account, &mut sent, &mut lost).1);
    }
}

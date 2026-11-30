//! What just changed, so the window plays its one-shot motion for changes agents and the host
//! make, not only the user's. `diff` compares the window's copy with each new snapshot; `Motion`
//! remembers each change under a sequence number until the user navigates, so an animation keyed
//! by it plays once and never again on a page switch.

use std::collections::HashMap;

use hangar_core::{Account, AgentId, ApprovalState, EventKind, LaneStudio, SyncState, WorkspaceId};

/// A sync: (game, place, lane), lane 0 for the place's own.
pub type SyncKey = (WorkspaceId, String, u8);

/// The changes between two states of the account.
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    /// Agents whose status changed, or that are new.
    pub statuses: Vec<AgentId>,
    /// New events, as (agent, event).
    pub events: Vec<(AgentId, usize)>,
    /// Approvals that were waiting and no longer are, as (agent, event).
    pub decided: Vec<(AgentId, usize)>,
    /// Syncs whose state changed.
    pub syncs: Vec<SyncKey>,
    /// Games with more approvals waiting than before.
    pub inbox: Vec<WorkspaceId>,
}

/// What changed from `old` (with its lane Studios) to `new`.
pub fn diff(old: &Account, old_lanes: &[LaneStudio], new: &Account, new_lanes: &[LaneStudio]) -> Changes {
    let mut changes = Changes::default();
    for workspace in &new.workspaces {
        let before = old.workspaces.iter().find(|w| w.id == workspace.id);
        if workspace.pending().count() > before.map_or(0, |w| w.pending().count()) {
            changes.inbox.push(workspace.id);
        }
        for agent in &workspace.agents {
            let was = before.and_then(|w| w.agents.iter().find(|a| a.id == agent.id));
            if was.is_none_or(|was| was.status() != agent.status()) {
                changes.statuses.push(agent.id);
            }
            let seen = was.map_or(0, |was| was.events.len());
            changes.events.extend((seen..agent.events.len()).map(|event| (agent.id, event)));
            for event in was.into_iter().flat_map(|was| was.pending()) {
                let still = matches!(
                    agent.events.get(event).map(|e| &e.kind),
                    Some(EventKind::Approval(approval)) if approval.state == ApprovalState::Pending
                );
                if !still {
                    changes.decided.push((agent.id, event));
                }
            }
        }
        for place in &workspace.places {
            let was = before.and_then(|w| w.places.iter().find(|p| p.name == place.name));
            if was.map_or(SyncState::Off, |p| p.sync.state) != place.sync.state {
                changes.syncs.push((workspace.id, place.name.clone(), 0));
            }
        }
    }
    for lane in new_lanes {
        let was =
            old_lanes.iter().find(|l| l.workspace == lane.workspace && l.place == lane.place && l.lane == lane.lane);
        if was.map_or(SyncState::Off, |l| l.sync.state) != lane.sync.state {
            changes.syncs.push((lane.workspace, lane.place.clone(), lane.lane));
        }
    }
    changes
}

/// The changes still settling in, each under the sequence number its animation is keyed by.
/// Cleared when the user navigates.
#[derive(Default)]
pub struct Motion {
    seq: usize,
    statuses: HashMap<AgentId, usize>,
    events: HashMap<(AgentId, usize), usize>,
    syncs: HashMap<SyncKey, usize>,
    inbox: HashMap<WorkspaceId, usize>,
    /// Approvals decided since the last navigation; Overview and Inbox keep each as a one-line
    /// result where its card was.
    pub decided: Vec<(AgentId, usize)>,
}

impl Motion {
    /// Takes in a snapshot's changes.
    pub fn add(&mut self, changes: Changes) {
        self.seq += 1;
        let seq = self.seq;
        self.statuses.extend(changes.statuses.into_iter().map(|agent| (agent, seq)));
        self.events.extend(changes.events.into_iter().map(|event| (event, seq)));
        self.syncs.extend(changes.syncs.into_iter().map(|sync| (sync, seq)));
        self.inbox.extend(changes.inbox.into_iter().map(|workspace| (workspace, seq)));
        for decided in changes.decided {
            self.events.insert(decided, seq);
            if !self.decided.contains(&decided) {
                self.decided.push(decided);
            }
        }
    }

    /// Marks a change the user just made to event `event` of `agent`, which changed its status.
    pub fn mark(&mut self, agent: AgentId, event: usize) {
        self.add(Changes { statuses: vec![agent], events: vec![(agent, event)], ..Changes::default() });
    }

    /// Marks an approval the user just decided.
    pub fn decide(&mut self, agent: AgentId, event: usize) {
        self.add(Changes { statuses: vec![agent], decided: vec![(agent, event)], ..Changes::default() });
    }

    pub fn clear(&mut self) {
        let seq = self.seq;
        *self = Motion { seq, ..Motion::default() };
    }

    pub fn status(&self, agent: AgentId) -> Option<usize> {
        self.statuses.get(&agent).copied()
    }

    pub fn event(&self, agent: AgentId, event: usize) -> Option<usize> {
        self.events.get(&(agent, event)).copied()
    }

    pub fn sync(&self, key: &SyncKey) -> Option<usize> {
        self.syncs.get(key).copied()
    }

    pub fn inbox(&self, workspace: WorkspaceId) -> Option<usize> {
        self.inbox.get(&workspace).copied()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::SystemTime;

    use hangar_core::{Action, Approval, Decision, Env, Event, demo};

    use super::*;

    /// The demo account at `now` after its first agent asked for an approval and its first place
    /// started syncing, with that approval's (agent, event).
    fn asked(now: SystemTime) -> (Account, (AgentId, usize)) {
        let mut account = demo::account(now, Path::new("games"));
        let workspace = &mut account.workspaces[0];
        let agent = &mut workspace.agents[0];
        let approval = Approval {
            action: Action::ALL[0],
            env: Env::Live,
            target: "Main".into(),
            detail: None,
            key: "Main key".into(),
            state: ApprovalState::Pending,
        };
        agent.events.push(Event { at: now, kind: EventKind::Approval(approval) });
        let asked = (agent.id, agent.events.len() - 1);
        workspace.places[0].sync.state = SyncState::Starting;
        (account, asked)
    }

    #[test]
    fn agent_and_host_changes_show_up_once_each() {
        let now = SystemTime::now();
        let before = demo::account(now, Path::new("games"));
        let (after, (agent, event)) = asked(now);
        let game = after.workspaces[0].id;

        let changes = diff(&before, &[], &after, &[]);
        assert_eq!(changes.events, vec![(agent, event)], "only the new event");
        assert_eq!(changes.inbox, vec![game], "one more approval waits");
        assert_eq!(changes.syncs, vec![(game, after.workspaces[0].places[0].name.clone(), 0)]);
        assert!(changes.decided.is_empty());
        assert_eq!(diff(&after, &[], &asked(now).0, &[]), Changes::default(), "nothing changed, nothing moves");

        // The host denies it (the agent ended, or nobody answered): decided, though not by the user.
        let (mut denied, _) = asked(now);
        denied.workspaces[0].agents[0].decide(event, Decision::Deny);
        let changes = diff(&after, &[], &denied, &[]);
        assert_eq!(changes.decided, vec![(agent, event)]);
        assert!(changes.inbox.is_empty() && changes.events.is_empty());
    }
}

//! What just changed, so the window plays its one-shot motion for changes agents and the host
//! make, not only the user's. `diff` compares the window's copy with each new snapshot; `Motion`
//! remembers each change under a sequence number until the user navigates, so an animation keyed
//! by it plays once and never again on a page switch.

use std::collections::HashMap;

use hangar_core::{Account, AgentId, ApprovalState, EventKind, LaneStudio, Status, SyncState, WorkspaceId};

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

/// The window's copy before a snapshot, as much of it as `diff` compares, so the copy's events can
/// move into the new state instead of being cloned for the comparison.
#[derive(Default)]
pub struct Before {
    /// Each game's count of approvals waiting.
    waiting: HashMap<WorkspaceId, usize>,
    /// Each agent's status, event count and approvals waiting.
    agents: HashMap<AgentId, (Status, usize, Vec<usize>)>,
    /// Each place's sync state (lane 0) and each lane's.
    syncs: HashMap<SyncKey, SyncState>,
}

impl Before {
    pub fn of(account: &Account, lanes: &[LaneStudio]) -> Before {
        let mut before = Before::default();
        for workspace in &account.workspaces {
            before.waiting.insert(workspace.id, workspace.pending().count());
            for agent in &workspace.agents {
                before.agents.insert(agent.id, (agent.status(), agent.events.len(), agent.pending().collect()));
            }
            for place in &workspace.places {
                before.syncs.insert((workspace.id, place.name.clone(), 0), place.sync.state);
            }
        }
        for lane in lanes {
            before.syncs.insert((lane.workspace, lane.place.clone(), lane.lane), lane.sync.state);
        }
        before
    }
}

/// What changed from `old` to `new` (with its lane Studios).
pub fn diff(old: &Before, new: &Account, new_lanes: &[LaneStudio]) -> Changes {
    let mut changes = Changes::default();
    let sync = |key: &SyncKey| old.syncs.get(key).copied().unwrap_or(SyncState::Off);
    for workspace in &new.workspaces {
        if workspace.pending().count() > old.waiting.get(&workspace.id).copied().unwrap_or(0) {
            changes.inbox.push(workspace.id);
        }
        for agent in &workspace.agents {
            let was = old.agents.get(&agent.id);
            if was.is_none_or(|(status, ..)| *status != agent.status()) {
                changes.statuses.push(agent.id);
            }
            let seen = was.map_or(0, |(_, seen, _)| *seen);
            changes.events.extend((seen..agent.events.len()).map(|event| (agent.id, event)));
            for &event in was.into_iter().flat_map(|(.., pending)| pending) {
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
            let key = (workspace.id, place.name.clone(), 0);
            if sync(&key) != place.sync.state {
                changes.syncs.push(key);
            }
        }
    }
    for lane in new_lanes {
        let key = (lane.workspace, lane.place.clone(), lane.lane);
        if sync(&key) != lane.sync.state {
            changes.syncs.push(key);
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
    /// Takes in a snapshot's changes. Without `animate` nothing moves: only the approvals decided
    /// are kept, as the results that stand in for their cards.
    pub fn add(&mut self, changes: Changes, animate: bool) {
        self.seq += 1;
        let seq = self.seq;
        if animate {
            self.statuses.extend(changes.statuses.into_iter().map(|agent| (agent, seq)));
            self.events.extend(changes.events.into_iter().map(|event| (event, seq)));
            self.syncs.extend(changes.syncs.into_iter().map(|sync| (sync, seq)));
            self.inbox.extend(changes.inbox.into_iter().map(|workspace| (workspace, seq)));
        }
        for decided in changes.decided {
            if animate {
                self.events.insert(decided, seq);
            }
            if !self.decided.contains(&decided) {
                self.decided.push(decided);
            }
        }
    }

    /// Marks a change the user just made to event `event` of `agent`, which changed its status.
    pub fn mark(&mut self, agent: AgentId, event: usize) {
        self.add(Changes { statuses: vec![agent], events: vec![(agent, event)], ..Changes::default() }, true);
    }

    /// Marks an approval the user just decided.
    pub fn decide(&mut self, agent: AgentId, event: usize) {
        self.add(Changes { statuses: vec![agent], decided: vec![(agent, event)], ..Changes::default() }, true);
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
            upload: None,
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

        let changes = diff(&Before::of(&before, &[]), &after, &[]);
        assert_eq!(changes.events, vec![(agent, event)], "only the new event");
        assert_eq!(changes.inbox, vec![game], "one more approval waits");
        assert_eq!(changes.syncs, vec![(game, after.workspaces[0].places[0].name.clone(), 0)]);
        assert!(changes.decided.is_empty());
        let unchanged = diff(&Before::of(&after, &[]), &asked(now).0, &[]);
        assert_eq!(unchanged, Changes::default(), "nothing changed, nothing moves");

        // The host denies it (the agent ended, or nobody answered): decided, though not by the user.
        let (mut denied, _) = asked(now);
        denied.workspaces[0].agents[0].decide(event, Decision::Deny);
        let changes = diff(&Before::of(&after, &[]), &denied, &[]);
        assert_eq!(changes.decided, vec![(agent, event)]);
        assert!(changes.inbox.is_empty() && changes.events.is_empty());

        // With the window inactive nothing moves, but the decided approval keeps its result line.
        let mut motion = Motion::default();
        motion.add(changes, false);
        assert_eq!((motion.status(agent), motion.event(agent, event)), (None, None));
        assert_eq!(motion.decided, vec![(agent, event)]);
    }
}

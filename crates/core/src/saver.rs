//! Saving on a thread of its own, so a change to an agent never waits on the disk. Opening a file to
//! add one line takes 10 ms and more where a virus scanner looks at it first, and replacing one
//! flushes it to disk: with the host's lock held, every agent waited for each.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::store::{encode_agent, encode_event};
use crate::{Account, Agent, AgentId, Event, Store, WorkspaceId};

/// How long `flush` waits for a disk that does not answer.
const FLUSH: Duration = Duration::from_secs(10);

/// Writes what it is given to its store, right away and in order. Changes to a file that is still
/// waiting join into one write, so an agent that changes faster than the disk writes costs one write
/// per turn. A crash loses the few milliseconds of changes that wait.
pub struct Saver {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct Shared {
    waiting: Mutex<Waiting>,
    /// Something waits to be written, or a write ended.
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    /// account.json. It goes before any agent, whose game and id it has to know.
    account: Option<Vec<u8>>,
    /// Agents' files, each once.
    agents: VecDeque<(AgentId, Write)>,
    writing: bool,
    /// The saver is dropped: its thread ends once nothing waits.
    ended: bool,
}

/// What happens to an agent's file.
enum Write {
    Whole(Vec<u8>),
    Append(Vec<u8>),
    Remove,
}

impl Saver {
    /// Saves in `store`. `failed` hears of each file that could not be written: an agent's, or with
    /// None account.json. It runs on the saver's thread, so it may take the lock the callers hold.
    pub fn new(store: Store, failed: impl Fn(Option<AgentId>, io::Error) + Send + 'static) -> Saver {
        let shared = Arc::<Shared>::default();
        let writer = Arc::clone(&shared);
        Saver { shared, thread: std::thread::spawn(move || writer.write(&store, failed)) }
    }

    /// See `Store::save`.
    pub fn save(&self, account: &Account) -> io::Result<()> {
        let account = serde_json::to_vec_pretty(account)?;
        self.shared.lock().account = Some(account);
        self.shared.changed.notify_all();
        Ok(())
    }

    /// See `Store::save_agent`.
    pub fn save_agent(&self, workspace: WorkspaceId, agent: &Agent) -> io::Result<()> {
        self.push(agent.id, Write::Whole(encode_agent(workspace, agent)?));
        Ok(())
    }

    /// See `Store::append_event`.
    pub fn append_event(&self, agent: AgentId, event: &Event) -> io::Result<()> {
        self.push(agent, Write::Append(encode_event(event)?));
        Ok(())
    }

    /// See `Store::remove_agent`.
    pub fn remove_agent(&self, agent: AgentId) {
        self.push(agent, Write::Remove);
    }

    fn push(&self, agent: AgentId, write: Write) {
        let mut waiting = self.shared.lock();
        match (waiting.agents.iter_mut().find(|(id, _)| *id == agent).map(|(_, held)| held), write) {
            (Some(Write::Whole(held) | Write::Append(held)), Write::Append(lines)) => held.extend(lines),
            // Nothing follows a removal.
            (Some(Write::Remove), Write::Append(_)) => {}
            (Some(held), write) => *held = write,
            (None, write) => waiting.agents.push_back((agent, write)),
        }
        self.shared.changed.notify_all();
    }

    /// Waits until everything given so far is written, `FLUSH` at most.
    pub fn flush(&self) {
        let busy = |w: &mut Waiting| w.writing || w.account.is_some() || !w.agents.is_empty();
        drop(self.shared.changed.wait_timeout_while(self.shared.lock(), FLUSH, busy));
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.shared.lock().ended = true;
        self.shared.changed.notify_all();
        // `failed` may drop the last owner on the saver's own thread, which goes on by itself.
        if self.thread.thread().id() != std::thread::current().id() {
            self.flush();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The saver's thread.
    fn write(&self, store: &Store, failed: impl Fn(Option<AgentId>, io::Error)) {
        let mut waiting = self.lock();
        loop {
            let account = waiting.account.take();
            let agent = if account.is_none() { waiting.agents.pop_front() } else { None };
            if account.is_none() && agent.is_none() {
                if waiting.ended {
                    return;
                }
                waiting = self.changed.wait(waiting).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            waiting.writing = true;
            drop(waiting);
            if let Some(Err(error)) = account.map(|account| store.write_account(account)) {
                failed(None, error);
            }
            if let Some((id, write)) = agent {
                let written = match write {
                    Write::Whole(file) => store.write_agent(id, &file),
                    Write::Append(lines) => store.append(id, &lines),
                    Write::Remove => store.remove_agent(id),
                };
                if let Err(error) = written {
                    failed(Some(id), error);
                }
            }
            waiting = self.lock();
            waiting.writing = false;
            self.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::SystemTime;

    use super::*;
    use crate::EventKind;

    #[test]
    fn a_burst_of_changes_lands_in_order_and_what_cannot_be_written_is_told() {
        let data = tempfile::tempdir().unwrap();
        let open = || Store::new(data.path().into());
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = open().seed(now).unwrap();
        let (tx, failures) = mpsc::channel();
        let saver = Saver::new(open(), move |agent, _| tx.send(agent).unwrap());

        let game = account.workspaces[0].id;
        let gone = account.workspaces[0].agents.pop().unwrap().id;
        account.workspaces[0].name = "Renamed".into();
        let agent = &mut account.workspaces[0].agents[0];
        let event = |agent: &mut Agent, tool: String| {
            agent.events.push(Event { at: now, kind: EventKind::StudioTool { tool, change: None } });
            saver.append_event(agent.id, agent.events.last().unwrap()).unwrap();
        };
        for n in 0..100 {
            event(agent, format!("before {n}"));
            agent.title = format!("Step {n}");
            saver.save_agent(game, agent).unwrap();
            event(agent, format!("after {n}"));
        }
        let (id, title, events) = (agent.id, agent.title.clone(), agent.events.len());
        saver.remove_agent(gone);
        saver.save(&account).unwrap();
        saver.flush();

        let saved = open().load().unwrap().unwrap();
        assert_eq!(saved.workspaces[0].name, "Renamed");
        assert!(saved.workspaces[0].agents.iter().all(|a| a.id != gone));
        let agent = saved.workspaces[0].agents.iter().find(|a| a.id == id).unwrap();
        assert_eq!((&agent.title, agent.events.len()), (&title, events), "each event once");
        assert!(agent.events.iter().zip(account.workspaces[0].agents[0].events.iter()).all(|(a, b)| a.kind == b.kind));

        assert!(failures.try_recv().is_err());
        std::fs::remove_dir_all(data.path().join("sessions")).unwrap();
        std::fs::write(data.path().join("sessions"), "").unwrap();
        saver.save_agent(game, &account.workspaces[0].agents[0]).unwrap();
        assert_eq!(failures.recv_timeout(FLUSH), Ok(Some(id)));
    }
}

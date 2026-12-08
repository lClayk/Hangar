//! Commands for the bridges in Studio, ported from Rojo Manager. A bridge polls Hangar without pause:
//! each poll brings the result of the command the previous one handed it, and is held until the next
//! command for that bridge, or a while (see `Server::poll_bridge`). A command carries the seconds its
//! caller waits, and a bridge from 20 stops it a little before then and answers why, so its poll loop
//! always moves on. A bridge has one poll at a time: a newer one ends the one held before (Studio gave
//! up on it), and a command whose answer was lost with it is handed again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

/// One command for a bridge, as its poll receives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Command {
    pub id: u64,
    pub action: String,
    pub args: Value,
    /// How long its caller waits for the result, in whole seconds.
    pub seconds: u64,
}

/// How a held poll ended.
#[derive(Debug, PartialEq)]
pub enum Held {
    /// With the bridge's next command.
    Command(Command),
    /// Nudged, or its hold ran out: the engine looks again for something new for the bridge.
    Nudged,
    /// The bridge asked to report again (see `Link::wake`).
    Woken,
    /// A newer poll of the same bridge came, so nobody reads this one's answer.
    Superseded,
}

/// How long past its caller's wait a handed command keeps its bridge busy: the bridge stops the
/// command a little before the caller gives up, then answers with its next poll.
const HANDED_GRACE: Duration = Duration::from_secs(15);
/// The most posts to /upload one command keeps: a command posts its result once, and `unsaved` once
/// per 22 MB of a large Terrain (100 MB at most), or a little more.
const MAX_UPLOADS: usize = 16;

#[derive(Default)]
pub struct Link {
    inner: Mutex<Inner>,
    wake: Condvar,
}

#[derive(Default)]
struct Inner {
    last_id: u64,
    /// Commands not yet handed out, by bridge.
    queued: HashMap<u64, VecDeque<Command>>,
    /// Commands someone waits on, with their bridge and their result once it arrives.
    results: HashMap<u64, (u64, Option<Result<Value, String>>)>,
    /// Bridges whose held poll should end now without a command: something else waits for them.
    nudged: HashSet<u64>,
    /// Bridges that asked to end their held poll (see `wake`), because what they report changed.
    woken: HashSet<u64>,
    /// Each bridge's held poll, by the number each poll takes, so a newer poll ends an older one.
    held: HashMap<u64, u64>,
    last_poll: u64,
    /// The command each bridge was last handed, until it answers, and until when the bridge counts as
    /// busy with it: a bridge runs one command at a time, without polling, and posts its large result
    /// before answering, so what it posts belongs to this one.
    handed: HashMap<u64, (Command, Instant)>,
    /// Large results posted for commands someone waits on (see `upload`), in order, until taken.
    uploads: HashMap<u64, Vec<Value>>,
}

impl Link {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Hand a command to `bridge` on its next poll and wait for the result it reports.
    pub fn run(&self, bridge: u64, action: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        self.run_uploading(bridge, action, args, timeout).map(|(result, _)| result)
    }

    /// `run`, with what the bridge posted to /upload while it ran the command, in order: usually one
    /// post or none, several for a result larger than one post takes (see `Server::studio_only`).
    pub fn run_uploading(
        &self,
        bridge: u64,
        action: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<(Value, Vec<Value>), String> {
        let deadline = Instant::now() + timeout;
        let mut inner = self.lock();
        inner.last_id += 1;
        let id = inner.last_id;
        let seconds = timeout.as_secs().max(1);
        inner.queued.entry(bridge).or_default().push_back(Command { id, action: action.into(), args, seconds });
        inner.results.insert(id, (bridge, None));
        self.wake.notify_all();
        loop {
            if let Some(result) = inner.results.get_mut(&id).and_then(|(_, result)| result.take()) {
                inner.results.remove(&id);
                let uploads = inner.uploads.remove(&id).unwrap_or_default();
                return result.map(|result| (result, uploads));
            }
            let now = Instant::now();
            if now >= deadline {
                inner.results.remove(&id);
                inner.uploads.remove(&id);
                if let Some(queue) = inner.queued.get_mut(&bridge) {
                    queue.retain(|command| command.id != id);
                }
                return Err(format!(
                    "Studio did not answer within {} seconds. The command may still be running there; check \
                     before you run it again.",
                    timeout.as_secs()
                ));
            }
            inner = self.wake.wait_timeout(inner, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// `hold`, for a caller that only needs the command.
    #[cfg(test)]
    pub fn poll(&self, bridge: u64, result: Option<(u64, Result<Value, String>)>, hold: Duration) -> Option<Command> {
        match self.hold(bridge, result, hold) {
            Held::Command(command) => Some(command),
            _ => None,
        }
    }

    /// A poll from `bridge`: record the result it brings, then wait up to `hold` for its next command,
    /// a `nudge` or a `wake`.
    pub fn hold(&self, bridge: u64, result: Option<(u64, Result<Value, String>)>, hold: Duration) -> Held {
        let deadline = Instant::now() + hold;
        let mut inner = self.lock();
        let answered = result.as_ref().map(|(id, _)| *id);
        if let Some((id, result)) = result
            && let Some((_, slot)) = inner.results.get_mut(&id)
        {
            *slot = Some(result);
            self.wake.notify_all();
        }
        // A bridge runs the command it was handed before it polls again, and brings its result, so a
        // poll without it means the answer that handed it was lost (Studio gave up on that poll, or
        // the bridge reconnected): it is handed again while someone still waits on it.
        if let Some((command, _)) = inner.handed.remove(&bridge).filter(|(command, _)| Some(command.id) != answered)
            && inner.results.get(&command.id).is_some_and(|(_, result)| result.is_none())
        {
            inner.queued.entry(bridge).or_default().push_front(command);
        }
        inner.last_poll += 1;
        let ticket = inner.last_poll;
        if inner.held.insert(bridge, ticket).is_some() {
            self.wake.notify_all();
        }
        let held = loop {
            if inner.held.get(&bridge) != Some(&ticket) {
                break Held::Superseded;
            }
            if let Some(command) = inner.queued.get_mut(&bridge).and_then(VecDeque::pop_front) {
                // Busy until it answers, or a while past its caller's wait: a Studio that closed
                // mid-command must not count as open for good.
                let until = Instant::now() + Duration::from_secs(command.seconds) + HANDED_GRACE;
                inner.handed.insert(bridge, (command.clone(), until));
                break Held::Command(command);
            }
            if inner.woken.remove(&bridge) {
                break Held::Woken;
            }
            if inner.nudged.remove(&bridge) {
                break Held::Nudged;
            }
            let now = Instant::now();
            if now >= deadline {
                break Held::Nudged;
            }
            inner = self.wake.wait_timeout(inner, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        };
        if inner.held.get(&bridge) == Some(&ticket) {
            inner.held.remove(&bridge);
        }
        held
    }

    /// Whether `bridge` has a poll held now: it is there, though it last polled a while ago.
    pub fn holds(&self, bridge: u64) -> bool {
        self.lock().held.contains_key(&bridge)
    }

    /// End `bridge`'s held poll, or its next one, so the engine can answer with something new.
    pub fn nudge(&self, bridge: u64) {
        self.lock().nudged.insert(bridge);
        self.wake.notify_all();
    }

    /// End `bridge`'s held poll, or its next one, because the bridge asked: what it reports changed.
    /// Only for a bridge the engine knows, so nothing posted to the port can grow `woken`.
    pub fn wake(&self, bridge: u64) {
        self.lock().woken.insert(bridge);
        self.wake.notify_all();
    }

    /// Fail every command waiting on `bridge`, whose Studio is gone, with `why` it went, so callers
    /// hear it now rather than at their timeout.
    pub fn abandon(&self, bridge: u64, why: &str) {
        let mut inner = self.lock();
        inner.queued.remove(&bridge);
        inner.handed.remove(&bridge);
        inner.woken.remove(&bridge);
        for (waiting, result) in inner.results.values_mut() {
            if *waiting == bridge && result.is_none() {
                *result = Some(Err(why.into()));
            }
        }
        self.wake.notify_all();
    }

    /// Keep what `bridge` posted to /upload for the command it is running, while someone waits on
    /// that command. Answers whether it was kept: a late one (its command timed out), or anything
    /// else posted there, would stay for good, and past `MAX_UPLOADS` a bridge could grow it.
    pub fn upload(&self, bridge: u64, upload: Value) -> bool {
        let mut inner = self.lock();
        let Some(id) = inner.handed.get(&bridge).map(|(command, _)| command.id) else { return false };
        if !inner.results.get(&id).is_some_and(|(_, result)| result.is_none()) {
            return false;
        }
        let uploads = inner.uploads.entry(id).or_default();
        if uploads.len() >= MAX_UPLOADS {
            return false;
        }
        uploads.push(upload);
        true
    }

    /// Whether `bridge` runs a command it was handed, or someone waits on one for it. A bridge runs a
    /// command before it polls again, so a long one is not a sign that its Studio closed, even after
    /// its caller gave up on it.
    pub fn busy(&self, bridge: u64) -> bool {
        let inner = self.lock();
        inner.handed.get(&bridge).is_some_and(|(_, until)| Instant::now() < *until)
            || inner.results.values().any(|(waiting, result)| *waiting == bridge && result.is_none())
    }

    /// How long `bridge` may take to get through the command it runs and those waiting their turn,
    /// each until it stops at its caller's wait: zero when it has none. A command for it queued
    /// now runs after them.
    pub fn backlog(&self, bridge: u64) -> Duration {
        let inner = self.lock();
        let handed = inner.handed.get(&bridge).map(|(_, until)| until.saturating_duration_since(Instant::now()));
        let queued = inner.queued.get(&bridge).into_iter().flatten().map(|c| Duration::from_secs(c.seconds));
        handed.unwrap_or_default() + queued.sum::<Duration>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn a_held_poll_receives_the_command_and_its_result_reaches_the_caller() {
        let link = Arc::new(Link::default());
        let bridge = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || {
                let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
                assert_eq!((command.action.as_str(), &command.args), ("status", &json!({})));
                link.poll(7, Some((command.id, Ok(json!({"status": "Connected"})))), Duration::ZERO)
            })
        };
        let result = link.run(7, "status", json!({}), Duration::from_secs(5));
        assert_eq!(result, Ok(json!({"status": "Connected"})));
        assert_eq!(bridge.join().unwrap(), None);
    }

    #[test]
    fn a_bridge_is_busy_while_its_command_runs() {
        let link = Arc::new(Link::default());
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(5)))
        };
        let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
        assert!(link.busy(7) && !link.busy(8));
        // Up to its caller's wait and the grace after it, for a command queued behind it.
        let backlog = link.backlog(7);
        assert!(backlog > Duration::from_secs(15) && backlog <= Duration::from_secs(20), "{backlog:?}");
        link.poll(7, Some((command.id, Err("boom".into()))), Duration::ZERO);
        assert_eq!(caller.join().unwrap(), Err("boom".into()));
        assert!(!link.busy(7) && link.backlog(7).is_zero());

        // A command its caller gave up on keeps the bridge busy until it answers.
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(2)))
        };
        let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
        assert_eq!(command.seconds, 2, "the caller's wait");
        assert!(caller.join().unwrap().unwrap_err().contains("may still be running"));
        assert!(link.busy(7));
        link.poll(7, Some((command.id, Ok(json!({})))), Duration::ZERO);
        assert!(!link.busy(7));

        // A Studio that goes mid-command fails it at once, not at the timeout.
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(60)))
        };
        link.poll(7, None, Duration::from_secs(5)).unwrap();
        let started = Instant::now();
        link.abandon(7, "Studio crashed before it answered.");
        assert_eq!(caller.join().unwrap(), Err("Studio crashed before it answered.".into()));
        assert!(started.elapsed() < Duration::from_secs(5) && !link.busy(7));
    }

    #[test]
    fn a_bridge_has_one_poll_and_gets_a_command_whose_answer_was_lost_again() {
        let link = Arc::new(Link::default());
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "status", json!({}), Duration::from_secs(5)))
        };
        let lost = link.poll(7, None, Duration::from_secs(5)).unwrap();
        // The next poll does not bring its result, so it never reached Studio.
        assert_eq!(link.poll(7, None, Duration::ZERO), Some(lost.clone()));
        assert_eq!(link.poll(7, Some((lost.id, Ok(json!(1)))), Duration::ZERO), None, "handed once answered");
        assert_eq!(caller.join().unwrap(), Ok(json!(1)));

        // A poll Studio gave up on ends as the next one comes, so it never takes a command.
        let stale = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.hold(7, None, Duration::from_secs(5)))
        };
        while !link.holds(7) {
            std::thread::yield_now();
        }
        let started = Instant::now();
        assert_eq!(link.hold(7, None, Duration::ZERO), Held::Nudged);
        assert_eq!(stale.join().unwrap(), Held::Superseded);
        assert!(started.elapsed() < Duration::from_secs(1) && !link.holds(7));

        // A bridge whose report changed ends its own held poll, or its next one.
        link.wake(7);
        assert_eq!(link.hold(7, None, Duration::from_secs(5)), Held::Woken);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn an_unanswered_command_times_out_and_is_withdrawn() {
        let link = Link::default();
        let error = link.run(7, "status", json!({}), Duration::from_millis(50)).unwrap_err();
        assert!(error.starts_with("Studio did not answer within"));
        assert_eq!(link.poll(7, None, Duration::ZERO), None);
    }
}

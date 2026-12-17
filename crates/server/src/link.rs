//! Commands for the bridges in Studio, ported from Rojo Manager. A bridge polls Hangar without pause:
//! each poll brings the result of the command the previous one handed it, and is held until the next
//! command for that bridge, or a while (see `Server::poll_bridge`). A command carries the seconds its
//! caller waits, and a bridge from 20 stops it a little before then and answers why, so its poll loop
//! always moves on. A bridge has one poll at a time: a newer one ends the one held before (Studio gave
//! up on it), and a command whose answer was lost with it is handed again, a few times at most. A
//! held poll whose connection closed (Studio crashed, or gave up on it) ends without taking a command,
//! and a command waiting for a bridge whose poll closed that way, and that has not polled since,
//! fails long before its caller's wait. A bridge that only stopped polling (Studio busy applying a big
//! patch, or frozen by a script) keeps its connection, so its command waits the caller's time.
//!
//! A playtest's server bridge from 25 runs several commands at once (see `MAX_RUNNING`): it polls
//! again as soon as it takes one, each poll bringing every result since the last and the ids of the
//! commands it still runs, and asks to report (`wake`) as one finishes. A command handed to it that
//! is neither answered nor running was lost on the way, and is handed again as above.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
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
    /// Whether it may run beside others on a bridge that runs several (see `shares`).
    #[serde(skip)]
    pub shares: bool,
}

/// What a poll says of the commands its bridge was handed: the results it brings, and from a bridge
/// that runs several at once, the ids of those it still runs.
#[derive(Debug, Default)]
pub struct Report {
    pub results: Vec<(u64, Result<Value, String>)>,
    pub running: Option<Vec<u64>>,
}

impl Report {
    /// From a bridge that runs one command at a time: the last one's result, if it brings one.
    #[cfg(test)]
    pub fn one(result: Option<(u64, Result<Value, String>)>) -> Report {
        Report { results: result.into_iter().collect(), running: None }
    }
}

/// Whether a command may run beside others on a bridge that runs several: Luau and Studio tools that
/// change nothing (reads, input). A change runs alone, as do a render and a MicroProfiler recording
/// (two would fight over one client's camera or profiler) and a playtest's stop.
fn shares(action: &str, args: &Value) -> bool {
    match (action, args["tool"].as_str()) {
        ("luau", _) => true,
        ("tool", Some(tool)) => tool != "microprofiler" && !crate::engine::CHANGE_TOOLS.contains(&tool),
        _ => false,
    }
}

/// How a held poll ended.
#[derive(Debug, PartialEq)]
pub enum Held {
    /// With the bridge's next command.
    Command(Arc<Command>),
    /// Nudged, or its hold ran out: the engine looks again for something new for the bridge.
    Nudged,
    /// The bridge asked to report again (see `Link::wake`).
    Woken,
    /// A newer poll of the same bridge came, or its connection closed, so nobody reads this one's
    /// answer.
    Superseded,
}

/// How long past its caller's wait a handed command keeps its bridge busy: the bridge stops the
/// command a little before the caller gives up, then answers with its next poll.
const HANDED_GRACE: Duration = Duration::from_secs(15);
/// The most posts to /upload one command keeps: a command posts its result once, and `unsaved` once
/// per 22 MB of a large Terrain (100 MB at most), or a little more.
const MAX_UPLOADS: usize = 16;
/// How many times one command is handed out at most: once, and again for each answer lost on the
/// way. A bridge that keeps polling without its result past that (one answering the wrong command,
/// or two Studios sharing a bridge id) fails it rather than running it over and over.
const MAX_HANDOUTS: u32 = 3;
/// The most commands a bridge that runs several at once is handed before one answers.
const MAX_RUNNING: usize = 4;
/// How long Hangar keeps a command its caller stopped waiting for while Studio ran it, so its answer
/// can still be collected (see `Link::collect`).
pub const KEPT: Duration = Duration::from_secs(300);
const CANCELLED_BEFORE: &str = "Cancelled before Studio got the command, so it never ran.";
const CLOSING: &str = "Hangar is closing. A command Studio already received may still have run.";

pub struct Link {
    inner: Mutex<Inner>,
    wake: Condvar,
    /// How long a bridge whose held poll's connection closed may go without polling again while a
    /// command waits its turn for it, before that command fails: a live bridge whose request failed
    /// polls again within 5 s (RETRY_SECONDS).
    stalled: Duration,
    /// How often a held poll looks whether its connection closed, and a caller whose command waits
    /// its turn whether the bridge stalled or the caller gave up.
    recheck: Duration,
}

impl Default for Link {
    fn default() -> Link {
        Link {
            inner: Mutex::default(),
            wake: Condvar::new(),
            stalled: Duration::from_secs(20),
            recheck: Duration::from_secs(5),
        }
    }
}

#[derive(Default)]
struct Inner {
    closed: bool,
    last_id: u64,
    /// Commands not yet handed out, by bridge.
    queued: HashMap<u64, VecDeque<Arc<Command>>>,
    /// Commands someone waits on, with their bridge and their result once it arrives.
    results: HashMap<u64, Waiting>,
    /// Bridges whose held poll should end now without a command: something else waits for them.
    nudged: HashSet<u64>,
    /// Bridges that asked to end their held poll (see `wake`), because what they report changed.
    woken: HashSet<u64>,
    /// Each bridge's held poll, by the number each poll takes, so a newer poll ends an older one.
    held: HashMap<u64, u64>,
    last_poll: u64,
    /// When each bridge last polled, or last had a poll answered.
    polled: HashMap<u64, Instant>,
    /// Bridges whose last held poll ended because its connection closed, until they poll again: the
    /// only sign a Studio is gone. A frozen one (a big hydrate, a heavy script) keeps its connection.
    lost: HashSet<u64>,
    /// The commands each bridge was handed, until each answers: one at most, run without polling,
    /// except on a bridge in `several`. A large result a bridge posts belongs to its only one, or
    /// names its command (see `upload`).
    handed: HashMap<u64, Vec<Handed>>,
    /// Bridges that run several commands at once: their polls say which they still run.
    several: HashSet<u64>,
    /// Large results posted for commands someone waits on (see `upload`), in order, until taken.
    uploads: HashMap<u64, Vec<Value>>,
}

/// A command a bridge was handed, until it answers.
struct Handed {
    command: Arc<Command>,
    /// Until when it keeps the bridge busy: a Studio that closed mid-command must not count as open
    /// for good (see `HANDED_GRACE`).
    until: Instant,
    /// Whether the bridge said it runs it (one in `several`). Until then the answer that handed it
    /// may have been lost.
    acked: bool,
}

struct Waiting {
    bridge: u64,
    command: Arc<Command>,
    result: Option<Result<Value, String>>,
    handouts: u32,
    deadline: Instant,
    cancelled: Option<Arc<AtomicBool>>,
    /// Until when it is kept for `Link::collect`, once its caller stopped waiting while Studio ran it.
    kept: Option<Instant>,
}

/// A kept command (see `Link::collect`).
#[derive(Debug, PartialEq)]
pub enum Late {
    /// Studio has not answered it yet.
    Running,
    /// Its answer, with what the bridge posted to /upload for it (see `Link::run_uploading`).
    Answered(Arc<Command>, Result<(Value, Vec<Value>), String>),
}

impl Inner {
    /// See `Link::busy`.
    fn busy(&self, bridge: u64) -> bool {
        self.handed.get(&bridge).is_some_and(|all| all.iter().any(|handed| Instant::now() < handed.until))
            || self.results.values().any(|call| call.bridge == bridge && call.result.is_none() && call.kept.is_none())
    }

    /// Whether `bridge` was handed the command `id` and has not answered it.
    fn has(&self, bridge: u64, id: u64) -> bool {
        self.handed.get(&bridge).is_some_and(|all| all.iter().any(|handed| handed.command.id == id))
    }

    /// Whether `bridge` can take its next queued command now: with none handed, or on a bridge that
    /// runs several, beside others that share, up to MAX_RUNNING.
    fn has_room(&self, bridge: u64) -> bool {
        let Some(all) = self.handed.get(&bridge).filter(|all| !all.is_empty()) else { return true };
        let next = self.queued.get(&bridge).and_then(VecDeque::front);
        self.several.contains(&bridge)
            && all.len() < MAX_RUNNING
            && all.iter().all(|handed| handed.command.shares)
            && next.is_some_and(|next| next.shares)
    }

    /// Forget kept commands no one collected in time.
    fn expire(&mut self) {
        let now = Instant::now();
        let Inner { results, uploads, .. } = self;
        results.retain(|id, call| {
            let keep = call.kept.is_none_or(|until| now < until);
            if !keep {
                uploads.remove(id);
            }
            keep
        });
    }
}

thread_local! {
    /// Set while `cancellable` runs on this thread: its caller gave up once it is true.
    static CANCELLED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Runs `call` with the commands it sends withdrawn once `cancelled` is set while they still wait
/// their turn, so nothing runs for a caller that gave up (an agent cancelled its tool call). A
/// command already handed out runs on: Studio has it.
pub fn cancellable<R>(cancelled: Arc<AtomicBool>, call: impl FnOnce() -> R) -> R {
    let before = CANCELLED.with(|cell| cell.replace(Some(cancelled)));
    let result = call();
    CANCELLED.with(|cell| *cell.borrow_mut() = before);
    result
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
        let started = Instant::now();
        let deadline = started + timeout;
        let cancelled = CANCELLED.with(|cell| cell.borrow().clone());
        let mut inner = self.lock();
        if inner.closed {
            return Err(CLOSING.into());
        }
        inner.expire();
        inner.last_id += 1;
        let id = inner.last_id;
        let seconds = timeout.as_secs().max(1);
        let shares = shares(action, &args);
        let command = Arc::new(Command { id, action: action.into(), args, seconds, shares });
        inner.queued.entry(bridge).or_default().push_back(command.clone());
        let call =
            Waiting { bridge, command, result: None, handouts: 0, deadline, cancelled: cancelled.clone(), kept: None };
        inner.results.insert(id, call);
        self.wake.notify_all();
        loop {
            if let Some(result) = inner.results.get_mut(&id).and_then(|call| call.result.take()) {
                inner.results.remove(&id);
                let uploads = inner.uploads.remove(&id).unwrap_or_default();
                return result.map(|result| (result, uploads));
            }
            let now = Instant::now();
            // A pending call is either queued or the one the bridge is running.
            let waiting = !inner.has(bridge, id);
            // Running an earlier command, which it does without polling (or, on a bridge that runs
            // several, with no room for this one).
            let busy = inner.handed.contains_key(&bridge);
            let quiet = now.duration_since(inner.polled.get(&bridge).copied().unwrap_or(started));
            let lost = inner.lost.contains(&bridge) && !inner.held.contains_key(&bridge);
            let stalled = waiting && !busy && lost && quiet >= self.stalled;
            let gave_up = waiting && cancelled.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed));
            if now >= deadline || stalled || gave_up {
                // A command Studio is running stays kept, so its answer can still be collected.
                if !waiting && let Some(call) = inner.results.get_mut(&id) {
                    call.kept = Some(now + KEPT);
                    let waited = timeout.as_secs();
                    return Err(format!(
                        "Studio did not answer within {waited} seconds and may still be running it (command {id}). \
                         Collect its answer with wait command {id} before you run it again."
                    ));
                }
                let retry = inner.results.remove(&id).is_some_and(|call| call.handouts > 0);
                inner.uploads.remove(&id);
                if let Some(queue) = inner.queued.get_mut(&bridge) {
                    queue.retain(|command| command.id != id);
                }
                let waited = timeout.as_secs();
                return Err(match (waiting && !retry, gave_up, busy) {
                    (true, true, _) => CANCELLED_BEFORE.into(),
                    (true, false, false) => format!(
                        "Studio never took the command, so nothing ran: it last polled Hangar {} seconds ago, so it \
                         may have closed, crashed or frozen. Check that it is open, then run it again.",
                        quiet.as_secs()
                    ),
                    (true, false, true) => format!(
                        "Studio did not start the command within {waited} seconds: it was still busy with an earlier \
                         one, so nothing ran. Run it again once that ends."
                    ),
                    (false, _, _) => format!(
                        "Studio did not answer within {waited} seconds. The command may still be running there; \
                         check before you run it again."
                    ),
                });
            }
            // While it waits its turn, look again now and then for a bridge that stopped polling.
            let wait = deadline - now;
            let wait = if waiting { wait.min(self.recheck) } else { wait };
            inner = self.wake.wait_timeout(inner, wait).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// `hold`, for a caller that only needs the command.
    #[cfg(test)]
    pub fn poll(&self, bridge: u64, result: Option<(u64, Result<Value, String>)>, hold: Duration) -> Option<Command> {
        match self.hold(bridge, result, hold) {
            Held::Command(command) => Some(Arc::unwrap_or_clone(command)),
            _ => None,
        }
    }

    /// `hold_while`, for a poll whose connection cannot close early.
    #[cfg(test)]
    pub fn hold(&self, bridge: u64, result: Option<(u64, Result<Value, String>)>, hold: Duration) -> Held {
        self.hold_while(bridge, Some(Report::one(result)), hold, &|| false)
    }

    /// `poll`, from a bridge that runs several commands at once.
    #[cfg(test)]
    pub fn poll_several(
        &self,
        bridge: u64,
        results: Vec<(u64, Result<Value, String>)>,
        running: Vec<u64>,
        hold: Duration,
    ) -> Option<Command> {
        match self.hold_while(bridge, Some(Report { results, running: Some(running) }), hold, &|| false) {
            Held::Command(command) => Some(Arc::unwrap_or_clone(command)),
            _ => None,
        }
    }

    /// A poll from `bridge`: record what it `report`s (None when the same poll holds on after a nudge),
    /// then wait up to `hold` for its next command, a `nudge` or a `wake`. `closed` says whether the
    /// poll's connection closed; then nobody reads its answer, so it ends without taking a command.
    /// It is asked before a command is taken, and every `recheck` meanwhile.
    pub fn hold_while(&self, bridge: u64, report: Option<Report>, hold: Duration, closed: &dyn Fn() -> bool) -> Held {
        let deadline = Instant::now() + hold;
        let mut inner = self.lock();
        if inner.closed {
            return Held::Superseded;
        }
        inner.polled.insert(bridge, Instant::now());
        inner.lost.remove(&bridge);
        // Each Studio load picks a new bridge id: forget those long gone, so they never pile up.
        if inner.polled.len() > 64 {
            let Inner { polled, held, handed, queued, lost, woken, nudged, .. } = &mut *inner;
            let long = self.stalled * 3;
            // A queue emptied by handing out its commands is no reason to keep a bridge.
            queued.retain(|_, queue| !queue.is_empty());
            let mut gone = Vec::new();
            polled.retain(|bridge, at| {
                let keep = at.elapsed() < long
                    || held.contains_key(bridge)
                    || handed.contains_key(bridge)
                    || queued.contains_key(bridge);
                if !keep {
                    gone.push(*bridge);
                }
                keep
            });
            lost.retain(|bridge| polled.contains_key(bridge));
            // One that polls again is new to the engine, whose answer to it does not wait.
            for bridge in gone {
                woken.remove(&bridge);
                nudged.remove(&bridge);
            }
        }
        if let Some(report) = report {
            self.take_report(&mut inner, bridge, report);
        }
        inner.last_poll += 1;
        let ticket = inner.last_poll;
        if inner.held.insert(bridge, ticket).is_some() {
            self.wake.notify_all();
        }
        let mut checked = Instant::now();
        let held = loop {
            if inner.held.get(&bridge) != Some(&ticket) {
                break Held::Superseded;
            }
            let queued = inner.queued.get(&bridge).is_some_and(|queue| !queue.is_empty());
            if queued || checked.elapsed() >= self.recheck {
                checked = Instant::now();
                if closed() {
                    // Not a poll that counts: the bridge may be gone (see `run_uploading`).
                    inner.held.remove(&bridge);
                    inner.polled.insert(bridge, Instant::now());
                    inner.lost.insert(bridge);
                    return Held::Superseded;
                }
            }
            if let Some(command) =
                inner.has_room(bridge).then(|| inner.queued.get_mut(&bridge).and_then(VecDeque::pop_front)).flatten()
            {
                // A poll can beat the caller's next cancellation check by up to `recheck`.
                // Check here too, before committing to hand the command to Studio.
                let Some(call) = inner.results.get_mut(&command.id) else { continue };
                let cancelled = call.cancelled.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed));
                if cancelled || Instant::now() >= call.deadline {
                    let reason = match (call.handouts, cancelled) {
                        (0, true) => CANCELLED_BEFORE,
                        (0, false) => "Timed out before Studio got the command, so nothing ran.",
                        _ => "Stopped waiting for Studio. The command may already have run.",
                    };
                    call.result = Some(Err(reason.into()));
                    self.wake.notify_all();
                    continue;
                }
                let until = Instant::now() + Duration::from_secs(command.seconds) + HANDED_GRACE;
                call.handouts += 1;
                inner.handed.entry(bridge).or_default().push(Handed { command: command.clone(), until, acked: false });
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
            let wait = (deadline - now).min(self.recheck);
            inner = self.wake.wait_timeout(inner, wait).unwrap_or_else(|e| e.into_inner()).0;
        };
        if inner.held.get(&bridge) == Some(&ticket) {
            inner.held.remove(&bridge);
            inner.polled.insert(bridge, Instant::now());
        }
        held
    }

    /// Record what a poll of `bridge` says of the commands it was handed. Only that bridge answers its
    /// commands: anything local can post to the port. A bridge that runs one at a time runs it before
    /// it polls again and brings its result; one in `several` says which it still runs. A handed
    /// command neither answered nor running means the answer that handed it was lost (Studio gave
    /// up on that poll, or the bridge reconnected): it is handed again while someone still waits on
    /// it, up to MAX_HANDOUTS times. One kept after its caller stopped waiting is not run again, nor
    /// one the bridge said it ran and then dropped (it reloaded).
    fn take_report(&self, inner: &mut Inner, bridge: u64, report: Report) {
        if report.running.is_some() {
            inner.several.insert(bridge);
        }
        let mut answered = HashSet::new();
        for (id, result) in report.results {
            if inner.has(bridge, id)
                && let Some(call) = inner.results.get_mut(&id)
            {
                call.result = Some(result);
                answered.insert(id);
                self.wake.notify_all();
            }
        }
        let running = report.running.unwrap_or_default();
        let mut still = Vec::new();
        for mut handed in inner.handed.remove(&bridge).unwrap_or_default() {
            let id = handed.command.id;
            if answered.contains(&id) {
                continue;
            }
            if running.contains(&id) {
                handed.acked = true;
                still.push(handed);
                continue;
            }
            let Some(call) = inner.results.get_mut(&id).filter(|call| call.result.is_none()) else { continue };
            let why = if handed.acked {
                Some(
                    "Studio stopped running it without an answer (its Hangar bridge reloaded, or the playtest \
                     ended), so whether it finished is unknown. Check before you run it again."
                        .to_string(),
                )
            } else if call.kept.is_some() {
                Some(
                    "Studio's answer to it was lost on the way, so whether it finished is unknown. Check before \
                     you run it again."
                        .to_string(),
                )
            } else if call.handouts >= MAX_HANDOUTS {
                Some(format!(
                    "Studio was handed the command {MAX_HANDOUTS} times but never answered it: another Studio may \
                     share its bridge, or the bridge is broken. Reload the Hangar plugin, then check whether it ran."
                ))
            } else {
                None
            };
            match why {
                Some(why) => {
                    call.result = Some(Err(why));
                    self.wake.notify_all();
                }
                None => inner.queued.entry(bridge).or_default().push_front(handed.command),
            }
        }
        if !still.is_empty() {
            inner.handed.insert(bridge, still);
        }
    }

    /// Whether `bridge` has a poll held now: it is there, though it last polled a while ago.
    pub fn holds(&self, bridge: u64) -> bool {
        self.lock().held.contains_key(&bridge)
    }

    /// Whether `bridge`'s last held poll ended because its connection closed, and it has not polled
    /// since: its Studio or place closed, or is about to ask again. A frozen Studio keeps it open.
    pub fn lost(&self, bridge: u64) -> bool {
        self.lock().lost.contains(&bridge)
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
        inner.several.remove(&bridge);
        inner.held.remove(&bridge);
        inner.lost.remove(&bridge);
        inner.nudged.remove(&bridge);
        inner.woken.remove(&bridge);
        inner.polled.remove(&bridge);
        for call in inner.results.values_mut() {
            if call.bridge == bridge && call.result.is_none() {
                call.result = Some(Err(why.into()));
            }
        }
        self.wake.notify_all();
    }

    /// End every held poll and release callers, including ones whose bridge disappeared.
    pub fn shutdown(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        inner.queued.clear();
        inner.handed.clear();
        inner.several.clear();
        inner.held.clear();
        for call in inner.results.values_mut().filter(|call| call.result.is_none()) {
            call.result = Some(Err(CLOSING.into()));
        }
        self.wake.notify_all();
    }

    /// Keep what `bridge` posted to /upload for the command it is running (the one its post names as
    /// `command`, bridge 25, else its only one), while someone waits on that command or it is kept
    /// (see `collect`). Answers whether it was kept: anything else posted there would stay for good,
    /// and past `MAX_UPLOADS` a bridge could grow it.
    pub fn upload(&self, bridge: u64, mut upload: Value) -> bool {
        let mut inner = self.lock();
        let named = upload.as_object_mut().and_then(|upload| upload.remove("command")).and_then(|id| id.as_u64());
        let id = match (named, inner.handed.get(&bridge).map(Vec::as_slice)) {
            (Some(id), _) => id,
            (None, Some([only])) => only.command.id,
            _ => return false,
        };
        if !inner.has(bridge, id) || !inner.results.get(&id).is_some_and(|call| call.result.is_none()) {
            return false;
        }
        let uploads = inner.uploads.entry(id).or_default();
        if uploads.len() >= MAX_UPLOADS {
            return false;
        }
        uploads.push(upload);
        true
    }

    /// A command its caller stopped waiting for while Studio ran it (see `KEPT`): its answer, once it
    /// comes within `wait`, taken so it is collected once. None for one Hangar does not keep.
    pub fn collect(&self, id: u64, wait: Duration) -> Option<Late> {
        let deadline = Instant::now() + wait;
        let mut inner = self.lock();
        loop {
            inner.expire();
            let call = inner.results.get_mut(&id).filter(|call| call.kept.is_some())?;
            if let Some(result) = call.result.take() {
                let command = call.command.clone();
                inner.results.remove(&id);
                let uploads = inner.uploads.remove(&id).unwrap_or_default();
                return Some(Late::Answered(command, result.map(|result| (result, uploads))));
            }
            let now = Instant::now();
            if now >= deadline || inner.closed {
                return Some(Late::Running);
            }
            inner = self.wake.wait_timeout(inner, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Whether `bridge` runs a command it was handed, or someone waits on one for it. A bridge runs a
    /// command before it polls again, so a long one is not a sign that its Studio closed, even after
    /// its caller gave up on it.
    pub fn busy(&self, bridge: u64) -> bool {
        self.lock().busy(bridge)
    }

    /// Let go of what is kept for `bridge` (a command it was handed, its poll record), unless it is
    /// busy or has a poll held. Checked and done under one lock, so a command queued for it meanwhile
    /// is never failed. Answers whether it let go; no one waits on it then, so nothing fails.
    pub fn let_go(&self, bridge: u64) -> bool {
        let mut inner = self.lock();
        if inner.busy(bridge) || inner.held.contains_key(&bridge) {
            return false;
        }
        inner.queued.remove(&bridge);
        inner.handed.remove(&bridge);
        inner.several.remove(&bridge);
        inner.woken.remove(&bridge);
        inner.nudged.remove(&bridge);
        inner.lost.remove(&bridge);
        inner.polled.remove(&bridge);
        true
    }

    /// How long `bridge` may take to get through the command it runs and those waiting their turn,
    /// each until it stops at its caller's wait: zero when it has none. A command for it queued
    /// now runs after them.
    pub fn backlog(&self, bridge: u64) -> Duration {
        let inner = self.lock();
        // Commands a bridge runs at once end by the last of their times.
        let handed = inner.handed.get(&bridge).into_iter().flatten();
        let handed = handed.map(|handed| handed.until.saturating_duration_since(Instant::now())).max();
        let queued = inner.queued.get(&bridge).into_iter().flatten().map(|c| Duration::from_secs(c.seconds));
        handed.unwrap_or_default() + queued.sum::<Duration>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A link that gives up on a quiet bridge, and looks again, within a test's patience.
    fn quick() -> Link {
        Link { stalled: Duration::from_millis(300), recheck: Duration::from_millis(50), ..Link::default() }
    }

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
    fn only_the_bridge_handed_a_command_answers_it() {
        let link = Arc::new(Link::default());
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(5)))
        };
        let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
        // Another bridge, or any local program posting to the port, names its id.
        link.poll(8, Some((command.id, Ok(json!("forged")))), Duration::ZERO);
        assert!(!caller.is_finished() && link.busy(7));
        link.poll(7, Some((command.id, Ok(json!("real")))), Duration::ZERO);
        assert_eq!(caller.join().unwrap(), Ok(json!("real")));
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
    fn a_bridge_has_one_poll_and_gets_a_command_whose_answer_was_lost_again_a_few_times() {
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

        // A bridge that keeps polling without the result (here answering another command) gets it a
        // few times, never in a loop, then its caller hears why.
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(5)))
        };
        let mut handed = 0;
        let mut answer = None;
        while let Some(command) = link.poll(7, answer.take(), Duration::from_secs(1)) {
            handed += 1;
            answer = Some((command.id + 1000, Ok(json!("another"))));
            assert!(handed <= MAX_HANDOUTS, "handed {handed} times");
        }
        assert_eq!(handed, MAX_HANDOUTS);
        assert!(caller.join().unwrap().unwrap_err().contains("never answered it"));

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
    fn a_held_poll_whose_connection_closed_takes_no_command_and_a_quiet_bridge_fails_it_early() {
        let link = Arc::new(quick());
        let gone = Arc::new(AtomicBool::new(false));
        let held = {
            let (link, gone) = (Arc::clone(&link), Arc::clone(&gone));
            std::thread::spawn(move || {
                link.hold_while(7, None, Duration::from_secs(50), &|| gone.load(Ordering::SeqCst))
            })
        };
        while !link.holds(7) {
            std::thread::yield_now();
        }
        // Studio crashed with its poll held: the poll ends soon, not at its 50 s hold.
        let started = Instant::now();
        gone.store(true, Ordering::SeqCst);
        assert_eq!(held.join().unwrap(), Held::Superseded);
        assert!(started.elapsed() < Duration::from_secs(1) && !link.holds(7));

        // A command for it is never handed out, and fails once the bridge has been quiet a while,
        // saying nothing ran.
        let error = link.run(7, "luau", json!({}), Duration::from_secs(60)).unwrap_err();
        assert!(error.starts_with("Studio never took the command, so nothing ran"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(link.poll(7, None, Duration::ZERO), None, "withdrawn");

        // A bridge that only stopped polling (Studio busy or frozen, its connection open) is waited
        // for the caller's whole time: it may still take the command.
        assert_eq!(link.poll(8, None, Duration::ZERO), None);
        let started = Instant::now();
        assert!(link.run(8, "luau", json!({}), Duration::from_secs(1)).is_err());
        assert!(started.elapsed() >= Duration::from_secs(1));
    }

    #[test]
    fn letting_go_spares_a_bridge_someone_waits_on() {
        let link = Arc::new(quick());
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(5)))
        };
        while !link.busy(7) {
            std::thread::yield_now();
        }
        assert!(!link.let_go(7));
        let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
        link.poll(7, Some((command.id, Ok(json!(1)))), Duration::ZERO);
        assert_eq!(caller.join().unwrap(), Ok(json!(1)));
        link.nudge(7);
        assert!(link.let_go(7));
        let inner = link.lock();
        assert!(!inner.polled.contains_key(&7) && !inner.nudged.contains(&7));
    }

    #[test]
    fn bridges_long_gone_are_forgotten_even_after_taking_commands() {
        let link = Arc::new(quick());
        // Each Studio load is a new bridge: these each took a command, answered it, then went.
        for bridge in 1..=70 {
            let caller = {
                let link = Arc::clone(&link);
                std::thread::spawn(move || link.run(bridge, "luau", json!({}), Duration::from_secs(5)))
            };
            let command = link.poll(bridge, None, Duration::from_secs(5)).unwrap();
            link.poll(bridge, Some((command.id, Ok(json!(1)))), Duration::ZERO);
            assert_eq!(caller.join().unwrap(), Ok(json!(1)));
        }
        link.nudge(5);
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(link.poll(99, None, Duration::ZERO), None);
        let inner = link.lock();
        assert_eq!(inner.polled.keys().collect::<Vec<_>>(), [&99]);
        assert!(inner.queued.is_empty() && inner.nudged.is_empty());
    }

    #[test]
    fn a_cancelled_queued_command_never_reaches_a_poll_even_before_the_caller_wakes() {
        let link = Arc::new(Link::default());
        let cancelled = Arc::new(AtomicBool::new(false));
        let caller = {
            let (link, cancelled) = (link.clone(), cancelled.clone());
            std::thread::spawn(move || {
                cancellable(cancelled, || link.run(7, "tool", json!({}), Duration::from_secs(5)))
            })
        };
        let until = Instant::now() + Duration::from_secs(3);
        while !link.busy(7) {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        // The socket check runs with the queue locked, immediately before dispatch.
        let held = link.hold_while(7, None, Duration::ZERO, &|| {
            cancelled.store(true, Ordering::Relaxed);
            false
        });
        assert_eq!(held, Held::Nudged);
        assert_eq!(caller.join().unwrap().unwrap_err(), CANCELLED_BEFORE);
        assert!(!link.busy(7));
    }

    #[test]
    fn shutdown_releases_held_polls_and_pending_commands() {
        let link = Arc::new(Link::default());
        let poll = {
            let link = link.clone();
            std::thread::spawn(move || link.hold(7, None, Duration::from_secs(5)))
        };
        let caller = {
            let link = link.clone();
            std::thread::spawn(move || link.run(8, "tool", json!({}), Duration::from_secs(5)))
        };
        let until = Instant::now() + Duration::from_secs(3);
        while !link.holds(7) || !link.busy(8) {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        link.shutdown();
        assert_eq!(poll.join().unwrap(), Held::Superseded);
        assert_eq!(caller.join().unwrap().unwrap_err(), CLOSING);
        assert_eq!(link.run(9, "tool", json!({}), Duration::from_secs(5)).unwrap_err(), CLOSING);
    }

    #[test]
    fn a_command_studio_answers_after_its_caller_stopped_waiting_is_kept_to_collect() {
        let link = Arc::new(Link::default());
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "tool", json!({"tool": "create"}), Duration::from_secs(1)))
        };
        let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
        let error = caller.join().unwrap().unwrap_err();
        assert!(error.contains(&format!("wait command {}", command.id)), "{error}");
        assert_eq!(link.collect(command.id, Duration::ZERO), Some(Late::Running));
        assert!(link.busy(7), "Studio still runs it");

        // Studio answers late; a collector already waiting gets it, and only once.
        let collector = {
            let link = Arc::clone(&link);
            let id = command.id;
            std::thread::spawn(move || link.collect(id, Duration::from_secs(5)))
        };
        link.poll(7, Some((command.id, Ok(json!({"created": 1})))), Duration::ZERO);
        let Some(Late::Answered(ran, result)) = collector.join().unwrap() else { panic!() };
        assert_eq!((ran.args["tool"].as_str(), result), (Some("create"), Ok((json!({"created": 1}), vec![]))));
        assert_eq!(link.collect(command.id, Duration::ZERO), None);
        assert!(!link.busy(7));

        // A kept command whose answer was lost is not run again.
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "tool", json!({}), Duration::from_secs(1)))
        };
        let command = link.poll(7, None, Duration::from_secs(5)).unwrap();
        caller.join().unwrap().unwrap_err();
        assert_eq!(link.poll(7, None, Duration::ZERO), None);
        let Some(Late::Answered(_, Err(why))) = link.collect(command.id, Duration::ZERO) else { panic!() };
        assert!(why.contains("was lost"), "{why}");

        // A command that never reached Studio is not kept.
        let error = link.run(9, "tool", json!({}), Duration::from_millis(50)).unwrap_err();
        assert!(error.contains("so nothing ran"), "{error}");
        assert_eq!(link.collect(command.id + 1, Duration::ZERO), None);
    }

    #[test]
    fn an_unanswered_command_times_out_and_is_withdrawn() {
        let link = Link::default();
        let error = link.run(7, "status", json!({}), Duration::from_millis(50)).unwrap_err();
        assert!(error.contains("so nothing ran"), "{error}");
        assert_eq!(link.poll(7, None, Duration::ZERO), None);

        // A caller that gives up withdraws its command while it still waits its turn.
        let link = quick();
        let cancelled = Arc::new(AtomicBool::new(true));
        let error = cancellable(cancelled, || link.run(7, "luau", json!({}), Duration::from_secs(60))).unwrap_err();
        assert!(error.starts_with("Cancelled before Studio got the command"), "{error}");
        assert_eq!(link.poll(7, None, Duration::ZERO), None);
    }

    /// Wait until `bridge` has a command waiting its turn.
    fn until_queued(link: &Link, bridge: u64) {
        while link.lock().queued.get(&bridge).is_none_or(VecDeque::is_empty) {
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_bridge_that_runs_several_runs_reads_side_by_side() {
        let link = Arc::new(Link::default());
        let run = |code: &'static str| {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run_uploading(7, "luau", json!({"code": code}), Duration::from_secs(5)))
        };
        let slow = run("slow");
        let first = link.poll_several(7, vec![], vec![], Duration::from_secs(5)).unwrap();
        let fast = run("fast");
        // It polls again as soon as it takes one, still running it.
        let second = link.poll_several(7, vec![], vec![first.id], Duration::from_secs(5)).unwrap();
        assert_eq!(second.args["code"], "fast");
        // With two running, a large result names its command.
        assert!(!link.upload(7, json!({"part": 1})));
        assert!(link.upload(7, json!({"command": second.id, "part": 1})));
        link.poll_several(7, vec![(second.id, Ok(json!("fast done")))], vec![first.id], Duration::ZERO);
        assert_eq!(fast.join().unwrap(), Ok((json!("fast done"), vec![json!({"part": 1})])));
        assert!(!slow.is_finished() && link.busy(7));
        link.poll_several(7, vec![(first.id, Ok(json!("slow done")))], vec![], Duration::ZERO);
        assert_eq!(slow.join().unwrap(), Ok((json!("slow done"), vec![])));
    }

    #[test]
    fn a_change_runs_alone_on_a_bridge_that_runs_several() {
        let link = Arc::new(Link::default());
        let run = |action: &'static str, args: Value| {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, action, args, Duration::from_secs(5)))
        };
        let read = run("luau", json!({}));
        let first = link.poll_several(7, vec![], vec![], Duration::from_secs(5)).unwrap();
        let change = run("tool", json!({"tool": "set"}));
        until_queued(&link, 7);
        // It waits for the read to end, and then nothing joins it.
        assert_eq!(link.poll_several(7, vec![], vec![first.id], Duration::from_millis(200)), None);
        let set = link.poll_several(7, vec![(first.id, Ok(json!(1)))], vec![], Duration::from_secs(5)).unwrap();
        assert_eq!(set.args["tool"], "set");
        let after = run("tool", json!({"tool": "inspect"}));
        until_queued(&link, 7);
        assert_eq!(link.poll_several(7, vec![], vec![set.id], Duration::from_millis(200)), None);
        let inspect = link.poll_several(7, vec![(set.id, Ok(json!(2)))], vec![], Duration::from_secs(5)).unwrap();
        link.poll_several(7, vec![(inspect.id, Ok(json!(3)))], vec![], Duration::ZERO);
        let results = [read, change, after].map(|caller| caller.join().unwrap());
        assert_eq!(results, [Ok(json!(1)), Ok(json!(2)), Ok(json!(3))]);
    }

    #[test]
    fn a_command_lost_on_the_way_is_handed_again_and_one_the_bridge_dropped_fails() {
        let link = Arc::new(Link::default());
        let caller = {
            let link = Arc::clone(&link);
            std::thread::spawn(move || link.run(7, "luau", json!({}), Duration::from_secs(5)))
        };
        let command = link.poll_several(7, vec![], vec![], Duration::from_secs(5)).unwrap();
        // The answer that handed it was lost: the next poll does not run it.
        let again = link.poll_several(7, vec![], vec![], Duration::from_secs(5)).unwrap();
        assert_eq!(again.id, command.id);
        link.poll_several(7, vec![], vec![command.id], Duration::ZERO);
        // Its bridge reloaded, so it runs it no more and never answers.
        link.poll_several(7, vec![], vec![], Duration::ZERO);
        let error = caller.join().unwrap().unwrap_err();
        assert!(error.starts_with("Studio stopped running it without an answer"), "{error}");
    }
}

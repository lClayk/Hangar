//! Anonymous telemetry for the host, sent to PostHog's EU cloud in batches over HTTPS, without an SDK.
//! All three kinds are off until the user turns them on:
//! - the daily count (Settings > Privacy > Count active installs): one event a day with no install
//!   ID (`DailyCount`). `count.json` holds only the first and last day counted.
//! - usage events (Share anonymous usage data) and crash reports (Send crash reports).
//!
//! Nothing at all is sent until the user finished the setup (`Settings::welcomed`).
//!
//! What goes out is typed: `Usage` holds only enums, counts and flags, and a crash only its kind,
//! process, version and scrubbed code locations (`scrub_path`, `scrub_message`). Both
//! carry a random install ID (`telemetry.json` in the data folder, made on first use, deleted
//! when both switches go off). Every event asks PostHog for no person profile and no GeoIP, and
//! every one sent is appended to `logs/telemetry.log`, which Settings > Privacy opens.
//!
//! Events queue in memory and leave in one batch at most every `FLUSH_EVERY`, and on a clean exit
//! (`flush`). The sending thread sleeps on a condvar while the queue is empty, so idle costs
//! nothing. A failed batch is retried `ATTEMPTS` times, then dropped, quietly. Turning a switch off
//! drops what it queued. Crashes come from `logs/hangar.log` (see `log.rs`): `scan_crashes` reads
//! it at start and when the window process dies, and sends each crash logged after the
//! `crashes_after` mark once.
//!
//! `HANGAR_POSTHOG_KEY` and `HANGAR_POSTHOG_HOST` override the key and host (tests point them at a
//! local fake server). Debug builds send only when `HANGAR_POSTHOG_KEY` is set, so a dev run
//! never reaches the real project. Only the host calls this; the window sends its `Usage` events
//! over IPC (`ToHost::Track`), and everything here does nothing in a process that never `init`s.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hangar_core::{Action, Env, Settings, SyncMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::view::{Page, Section};

/// The PostHog project's public key (safe to ship; it can only send events). Empty disables
/// telemetry entirely.
pub const POSTHOG_KEY: &str = "phc_wAqfUjJh6kLRadUmFNDRmQaBHCMWvwbCuQNfyS6ARGgx";
const POSTHOG_HOST: &str = "https://eu.i.posthog.com";
/// The longest an event waits in the queue.
const FLUSH_EVERY: Duration = Duration::from_secs(5 * 60);
/// Sends tried per batch before its events are dropped.
const ATTEMPTS: u8 = 3;
/// Past this many queued events, the oldest go.
const QUEUE_MAX: usize = 200;
/// How long one send may take; the exit flush waits at most this long.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Past this size telemetry.log starts over, keeping one older file.
const ROLL: u64 = 1024 * 1024;

/// A usage event. Its serde name is the event name and its fields are its properties, so nothing
/// free-form can be sent: add a variant with enum, count or flag fields only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Usage {
    AppStarted { os_build: u32, debug: bool, beta: bool },
    PageViewed { page: Screen },
    PlaceAdded { sync: SyncTool },
    SyncStarted { sync: SyncTool },
    BridgeInstalled { update: bool },
    UpdateInstalled { beta: bool },
    AgentConnected { client: Client },
    CloudAction { action: Action, env: Env },
    StudioChangesReverted { changes: usize },
    RojoManagerImported { places: usize },
}

/// A page of the window, without which game, skill or agent it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    Overview,
    Inbox,
    Activity,
    Places,
    Rules,
    DefaultRules,
    Skills,
    GlobalSkills,
    Skill,
    Instructions,
    Game,
    Keys,
    Agent,
    SettingsAppearance,
    SettingsAgents,
    SettingsPlaces,
    SettingsNotifications,
    SettingsPrivacy,
    SettingsTools,
    SettingsAdvanced,
    SettingsLabs,
    SettingsAbout,
}

impl From<Page> for Screen {
    fn from(page: Page) -> Screen {
        match page {
            Page::Overview => Screen::Overview,
            Page::Inbox => Screen::Inbox,
            Page::Activity => Screen::Activity,
            Page::Places | Page::AllPlaces => Screen::Places,
            Page::Rules => Screen::Rules,
            Page::DefaultRules => Screen::DefaultRules,
            Page::Skills => Screen::Skills,
            Page::GlobalSkills => Screen::GlobalSkills,
            Page::Skill(_) => Screen::Skill,
            Page::Instructions(_) => Screen::Instructions,
            Page::Game => Screen::Game,
            Page::Keys => Screen::Keys,
            Page::Agent(_) => Screen::Agent,
            Page::Settings(section) => match section {
                Section::Appearance => Screen::SettingsAppearance,
                Section::Agents => Screen::SettingsAgents,
                Section::Places => Screen::SettingsPlaces,
                Section::Notifications => Screen::SettingsNotifications,
                Section::Privacy => Screen::SettingsPrivacy,
                Section::Tools => Screen::SettingsTools,
                Section::Advanced => Screen::SettingsAdvanced,
                Section::Labs => Screen::SettingsLabs,
                Section::About => Screen::SettingsAbout,
            },
        }
    }
}

/// A place's sync tool, without a custom command's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncTool {
    Hangar,
    Rojo,
    Argon,
    Custom,
    None,
}

impl From<&SyncMode> for SyncTool {
    fn from(mode: &SyncMode) -> SyncTool {
        match mode {
            SyncMode::Hangar => SyncTool::Hangar,
            SyncMode::Rojo => SyncTool::Rojo,
            SyncMode::Argon => SyncTool::Argon,
            SyncMode::Custom { .. } => SyncTool::Custom,
            SyncMode::None => SyncTool::None,
        }
    }
}

/// An agent's MCP client, from the name it sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    ClaudeCode,
    Codex,
    Other,
}

impl Client {
    pub fn of(name: &str) -> Client {
        let name = name.to_lowercase();
        match () {
            _ if name.contains("claude") => Client::ClaudeCode,
            _ if name.contains("codex") => Client::Codex,
            _ => Client::Other,
        }
    }
}

/// The daily count's event: enough to add up active and new installs, and nothing that links one
/// day's event to another's.
#[derive(Debug, PartialEq, Serialize)]
struct DailyCount {
    /// The install's first count ever.
    new_install: bool,
    first_this_week: bool,
    first_this_month: bool,
    age: Age,
}

/// How long ago the install was first counted.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Age {
    FirstWeek,
    FirstMonth,
    Older,
}

/// What `count.json` holds: the first and last day counted, in UTC days since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Counted {
    first: u64,
    last: u64,
}

/// The count to send `today`, or None when today was counted.
fn daily_count(counted: Option<Counted>, today: u64) -> Option<DailyCount> {
    // Weeks start on Monday; day 0 was a Thursday.
    let week = |day: u64| (day + 3) / 7;
    let month = |day: u64| civil(day).0 * 12 + civil(day).1;
    let last = counted.map(|c| c.last);
    if last == Some(today) {
        return None;
    }
    let age = match counted.map_or(0, |c| today.saturating_sub(c.first)) {
        0..7 => Age::FirstWeek,
        7..30 => Age::FirstMonth,
        _ => Age::Older,
    };
    Some(DailyCount {
        new_install: counted.is_none(),
        first_this_week: last.is_none_or(|last| week(last) != week(today)),
        first_this_month: last.is_none_or(|last| month(last) != month(today)),
        age,
    })
}

/// Which switch an event belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Count,
    Usage,
    Crash,
}

struct Queued {
    kind: Kind,
    event: Value,
    tries: u8,
}

/// What `telemetry.json` holds.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    /// The random install ID every event carries.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// Crashes logged at or before this log time (see `log::Now`) were sent or predate opting in.
    #[serde(skip_serializing_if = "Option::is_none")]
    crashes_after: Option<String>,
}

struct State {
    count: bool,
    usage: bool,
    crashes: bool,
    counted: Option<Counted>,
    /// The day whose count is queued or being sent.
    counting: Option<u64>,
    saved: Saved,
    queue: Vec<Queued>,
    /// Send what is queued now instead of waiting (the exit flush).
    stop: bool,
}

impl State {
    fn allows(&self, kind: Kind) -> bool {
        match kind {
            Kind::Count => self.count,
            Kind::Usage => self.usage,
            Kind::Crash => self.crashes,
        }
    }
}

struct Telemetry {
    state: Mutex<State>,
    wake: Condvar,
    key: String,
    host: String,
    data: PathBuf,
}

static TELEMETRY: OnceLock<Telemetry> = OnceLock::new();

/// The key and host to send to, or None when telemetry is disabled in this build.
fn target() -> Option<(String, String)> {
    let env = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    let key = env("HANGAR_POSTHOG_KEY").or_else(|| (!cfg!(debug_assertions)).then(|| POSTHOG_KEY.to_string()))?;
    let host = env("HANGAR_POSTHOG_HOST").unwrap_or_else(|| POSTHOG_HOST.into());
    (!key.is_empty()).then(|| (key, host.trim_end_matches('/').to_string()))
}

/// Starts telemetry for the host with the saved settings. Call once, at start.
pub fn init(data: PathBuf, settings: &Settings) {
    let Some((key, host)) = target() else { return };
    let read = |name: &str| fs::read(data.join(name)).ok();
    let saved = read("telemetry.json").and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let counted = read("count.json").and_then(|bytes| serde_json::from_slice(&bytes).ok());
    // Started with crash reports on: crashes since the last run still go, unless no mark exists yet.
    let state = State {
        count: false,
        usage: false,
        crashes: settings.welcomed && settings.crash_reports,
        counted,
        counting: None,
        saved,
        queue: Vec::new(),
        stop: false,
    };
    let telemetry = Telemetry { state: Mutex::new(state), wake: Condvar::new(), key, host, data };
    if TELEMETRY.set(telemetry).is_err() {
        return;
    }
    set(settings);
    std::thread::Builder::new().name("telemetry".into()).spawn(run).expect("the telemetry thread starts");
}

/// Applies the Privacy switches: one turned off drops what it queued, crash reports turned on
/// send only crashes from now on, usage data and crash reports both off forget the install ID, and
/// the daily count off forgets the days counted. Until the setup is finished, all are off.
pub fn set(settings: &Settings) {
    let Some(t) = TELEMETRY.get() else { return };
    let mut state = t.lock();
    let crashes = settings.welcomed && settings.crash_reports;
    let crashes_on = crashes && (!state.crashes || state.saved.crashes_after.is_none());
    state.count = settings.welcomed && settings.count_installs;
    state.usage = settings.welcomed && settings.usage_data;
    state.crashes = crashes;
    let queue = std::mem::take(&mut state.queue);
    state.queue = queue.into_iter().filter(|q| state.allows(q.kind)).collect();
    if !state.count {
        (state.counted, state.counting) = (None, None);
        let _ = fs::remove_file(t.data.join("count.json"));
    }
    if !state.usage && !crashes {
        state.saved = Saved::default();
        let _ = fs::remove_file(t.data.join("telemetry.json"));
    } else if crashes_on {
        state.saved.crashes_after = Some(crate::log::Now::get().to_string());
        t.save(&mut state);
    }
    drop(state);
    count();
}

/// Queues today's count, unless it was already sent or the user turned it off. The updater calls
/// this with its checks, so a host that runs for days is counted each day without its own timer.
pub fn count() {
    let Some(t) = TELEMETRY.get() else { return };
    let mut state = t.lock();
    if !state.count || state.counting.is_some() {
        return;
    }
    let now = SystemTime::now();
    let today = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / 86_400;
    let Some(count) = daily_count(state.counted, today) else { return };
    state.counting = Some(today);
    let event = count_event(&count, env!("CARGO_PKG_VERSION"), now);
    t.push(&mut state, Kind::Count, event);
}

/// Queues a usage event, when the user shares usage data.
pub fn track(usage: Usage) {
    let Some(t) = TELEMETRY.get() else { return };
    let mut state = t.lock();
    if !state.usage {
        return;
    }
    let id = t.id(&mut state);
    let event = usage_event(&usage, &id, env!("CARGO_PKG_VERSION"), SystemTime::now());
    t.push(&mut state, Kind::Usage, event);
}

/// Queues the crashes `hangar.log` (and its older file) recorded since the last scan, when the
/// user sends crash reports. Off the calling thread.
pub fn scan_crashes() {
    let Some(t) = TELEMETRY.get() else { return };
    if !t.lock().crashes {
        return;
    }
    let Some(dir) = crate::log::dir() else { return };
    std::thread::spawn(move || {
        let read = |name: &str| fs::read(dir.join(name)).map(|b| String::from_utf8_lossy(&b).into_owned());
        let text = [read("hangar.old.log").unwrap_or_default(), read("hangar.log").unwrap_or_default()].join("\n");
        let found = parse_crashes(&text);
        let mut state = t.lock();
        if !state.crashes {
            return;
        }
        let Some(after) = state.saved.crashes_after.clone() else { return };
        let fresh: Vec<Crash> = found.into_iter().filter(|c| c.stamp > after).collect();
        let Some(last) = fresh.last() else { return };
        state.saved.crashes_after = Some(last.stamp.clone());
        let id = t.id(&mut state);
        let user = user_names();
        for crash in &fresh {
            let event = crash_event(crash, &id, env!("CARGO_PKG_VERSION"), &user);
            t.push(&mut state, Kind::Crash, event);
        }
        t.save(&mut state);
    });
}

/// Sends what is queued now and stops the sending thread: the host's clean exit. Waits at most
/// `TIMEOUT`, and not at all when nothing is queued.
pub fn flush() {
    let Some(t) = TELEMETRY.get() else { return };
    let batch: Vec<Queued> = {
        let mut state = t.lock();
        state.stop = true;
        t.wake.notify_all();
        std::mem::take(&mut state.queue)
    };
    if !batch.is_empty() {
        t.send(&batch);
    }
}

/// The sending thread: asleep while the queue is empty, then one batch per `FLUSH_EVERY`.
fn run() {
    let Some(t) = TELEMETRY.get() else { return };
    loop {
        let batch = {
            let state = t.lock();
            let state =
                t.wake.wait_while(state, |s| s.queue.is_empty() && !s.stop).unwrap_or_else(PoisonError::into_inner);
            let (mut state, _) =
                t.wake.wait_timeout_while(state, FLUSH_EVERY, |s| !s.stop).unwrap_or_else(PoisonError::into_inner);
            if state.stop {
                return;
            }
            std::mem::take(&mut state.queue)
        };
        if batch.is_empty() || t.send(&batch) {
            continue;
        }
        let mut state = t.lock();
        let mut again: Vec<Queued> = batch
            .into_iter()
            .map(|q| Queued { tries: q.tries + 1, ..q })
            .filter(|q| q.tries < ATTEMPTS && state.allows(q.kind))
            .collect();
        again.append(&mut state.queue);
        if !again.iter().any(|q| q.kind == Kind::Count) {
            // Given up for now: the next `count` tries again.
            state.counting = None;
        }
        state.queue = again;
    }
}

impl Telemetry {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, state: &mut State, kind: Kind, event: Value) {
        if state.queue.len() >= QUEUE_MAX {
            // The count is queued once a day; the oldest of the rest goes.
            let oldest = state.queue.iter().position(|q| q.kind != Kind::Count).unwrap_or(0);
            state.queue.remove(oldest);
        }
        state.queue.push(Queued { kind, event, tries: 0 });
        self.wake.notify_all();
    }

    /// The install ID, made and saved on first use.
    fn id(&self, state: &mut State) -> String {
        if let Some(id) = &state.saved.id {
            return id.clone();
        }
        let id = new_id();
        state.saved.id = Some(id.clone());
        self.save(state);
        id
    }

    fn save(&self, state: &mut State) {
        if let Ok(bytes) = serde_json::to_vec_pretty(&state.saved) {
            let _ = hangar_core::write_atomic(&self.data.join("telemetry.json"), &bytes);
        }
    }

    /// Remembers that the count being sent arrived, unless it was turned off meanwhile.
    fn counted(&self) {
        let mut state = self.lock();
        let Some(day) = state.counting.take() else { return };
        let counted = Counted { first: state.counted.map_or(day, |c| c.first), last: day };
        state.counted = Some(counted);
        if let Ok(bytes) = serde_json::to_vec(&counted) {
            let _ = hangar_core::write_atomic(&self.data.join("count.json"), &bytes);
        }
    }

    /// Posts one batch; true when PostHog took it. What was taken is written to telemetry.log.
    fn send(&self, batch: &[Queued]) -> bool {
        let events: Vec<&Value> = batch.iter().map(|q| &q.event).collect();
        let body = json!({ "api_key": self.key, "batch": events });
        let Ok(bytes) = serde_json::to_vec(&body) else { return false };
        let sent = crate::updates::agent()
            .post(format!("{}/batch/", self.host))
            .config()
            .timeout_global(Some(TIMEOUT))
            .build()
            .header("Content-Type", "application/json")
            .send(&bytes[..])
            .is_ok_and(|response| response.status().is_success());
        if sent {
            record(&events);
            if batch.iter().any(|q| q.kind == Kind::Count) {
                self.counted();
            }
        }
        sent
    }
}

/// Appends the events just sent to logs/telemetry.log, one per line after the local time.
fn record(events: &[&Value]) {
    let Some(dir) = crate::log::dir() else { return };
    let path = dir.join("telemetry.log");
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > ROLL) {
        let _ = fs::rename(&path, dir.join("telemetry.old.log"));
    }
    let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) else { return };
    let now = crate::log::Now::get();
    let lines: String = events.iter().map(|event| format!("{now} sent {event}\n")).collect();
    let _ = file.write_all(lines.as_bytes());
}

/// Where telemetry.log is, for Settings > Privacy.
pub fn log_file() -> Option<PathBuf> {
    crate::log::dir().map(|dir| dir.join("telemetry.log"))
}

/// The properties every event carries: anonymous, no GeoIP, and the app's version.
fn base(id: &str, version: &str) -> Map<String, Value> {
    let mut props = Map::new();
    props.insert("$process_person_profile".into(), false.into());
    props.insert("$geoip_disable".into(), true.into());
    props.insert("$lib".into(), "hangar".into());
    props.insert("$lib_version".into(), version.into());
    props.insert("distinct_id".into(), id.into());
    props
}

fn usage_event(usage: &Usage, id: &str, version: &str, at: SystemTime) -> Value {
    let Ok(Value::Object(mut fields)) = serde_json::to_value(usage) else { unreachable!("Usage is a tagged enum") };
    let name = fields.remove("event").unwrap_or_default();
    let mut props = base(id, version);
    props.extend(fields);
    json!({ "event": name, "distinct_id": id, "timestamp": iso(at), "properties": props })
}

/// The daily count's event. PostHog wants an ID on every event, so each gets a random one that is
/// never saved or used again.
fn count_event(count: &DailyCount, version: &str, at: SystemTime) -> Value {
    let id = new_id();
    let Ok(Value::Object(fields)) = serde_json::to_value(count) else { unreachable!("DailyCount is a struct") };
    let mut props = base(&id, version);
    props.extend(fields);
    json!({ "event": "daily_count", "distinct_id": id, "timestamp": iso(at), "properties": props })
}

/// What kind of crash the log recorded.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CrashKind {
    Panic,
    Fault,
}

/// One crash from hangar.log, as read (not yet scrubbed).
#[derive(Debug, PartialEq)]
struct Crash {
    /// The log line's local time, "2026-12-01 17:06:03.120"; sorts as text.
    stamp: String,
    /// "host" or "window".
    process: &'static str,
    kind: CrashKind,
    /// Panics: where (file:line) and the message's first line.
    location: Option<String>,
    message: String,
    /// Faults: the exception code and the address within Hangar.exe.
    code: Option<u32>,
    offset: Option<usize>,
    /// Innermost first, as (function, file, line).
    frames: Vec<(String, Option<String>, Option<u32>)>,
}

/// The crashes in a hangar.log, oldest first.
fn parse_crashes(text: &str) -> Vec<Crash> {
    let mut crashes: Vec<Crash> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        let Some((stamp, process, body)) = header(line) else {
            let Some(crash) = crashes.last_mut().filter(|c| open && c.kind == CrashKind::Panic) else { continue };
            let trimmed = line.trim();
            if let Some((number, function)) = trimmed.split_once(": ")
                && number.bytes().all(|b| b.is_ascii_digit())
                && !number.is_empty()
            {
                crash.frames.push((function.to_string(), None, None));
            } else if let Some(at) = trimmed.strip_prefix("at ")
                && let Some(frame) = crash.frames.last_mut()
                && frame.1.is_none()
            {
                let (file, line) = split_location(at);
                (frame.1, frame.2) = (Some(file.to_string()), line);
            }
            continue;
        };
        open = false;
        if let Some(rest) = body.strip_prefix("panic on thread ")
            && let Some((_, rest)) = rest.split_once(" at ")
        {
            let (location, message) = rest.split_once(": ").unwrap_or((rest, ""));
            crashes.push(Crash {
                stamp: stamp.into(),
                process,
                kind: CrashKind::Panic,
                location: Some(location.into()),
                message: message.into(),
                code: None,
                offset: None,
                frames: Vec::new(),
            });
            open = true;
        } else if let Some(rest) = body.strip_prefix("fatal exception 0x") {
            let hex = |text: &str| {
                let digits: String = text.chars().take_while(char::is_ascii_hexdigit).collect();
                usize::from_str_radix(&digits, 16).ok()
            };
            let code = hex(rest).map(|code| code as u32);
            let address = rest.split_once(" at 0x").and_then(|(_, at)| hex(at));
            let base = rest.split_once("(loaded at 0x").and_then(|(_, at)| hex(at));
            let what = rest.split_once(" (").map(|(_, what)| what).filter(|what| !what.starts_with("loaded"));
            let message = what.and_then(|what| what.split_once(')')).map_or("", |(what, _)| what);
            crashes.push(Crash {
                stamp: stamp.into(),
                process,
                kind: CrashKind::Fault,
                location: None,
                message: message.into(),
                code,
                offset: address.zip(base).and_then(|(address, base)| address.checked_sub(base)),
                frames: Vec::new(),
            });
        }
    }
    crashes
}

/// A log line's time, process and text, when it starts an entry: "<date> <time> <process> <pid> ...".
fn header(line: &str) -> Option<(&str, &'static str, &str)> {
    let bytes = line.as_bytes();
    let shaped = bytes.len() > 24 && bytes[4] == b'-' && bytes[10] == b' ' && bytes[13] == b':' && bytes[19] == b'.';
    if !shaped || !bytes[..4].iter().all(u8::is_ascii_digit) {
        return None;
    }
    // A line the log did not stamp (a panic message's own lines) may hold any text there.
    let mut rest = line.get(24..)?.splitn(3, ' ');
    let process = match rest.next()? {
        "host" => "host",
        "window" => "window",
        _ => return None,
    };
    rest.next()?.parse::<u32>().ok()?;
    Some((line.get(..23)?, process, rest.next()?))
}

/// "file:line" or "file:line:col" into the file and line.
fn split_location(at: &str) -> (&str, Option<u32>) {
    let mut parts = at.rsplitn(3, ':');
    let (last, middle, rest) = (parts.next(), parts.next(), parts.next());
    let number = |part: Option<&str>| part.and_then(|p| p.parse::<u32>().ok());
    match (number(last), number(middle), rest) {
        (Some(_), Some(line), Some(file)) => (file, Some(line)),
        (Some(line), _, _) => (at.rsplit_once(':').map_or(at, |(file, _)| file), Some(line)),
        _ => (at, None),
    }
}

/// A source path as sent: from its last `crates` folder on ("crates/app/src/log.rs"), which keeps
/// Hangar's own sources and drops everything before them (home folder, registry, toolchain).
/// Anything else is not sent.
fn scrub_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(['\\', '/']).collect();
    let at = parts.iter().rposition(|part| *part == "crates")?;
    let kept = &parts[at..];
    let fine = kept.len() >= 3 && kept.iter().all(|p| !p.is_empty() && !p.contains(':'));
    fine.then(|| kept.join("/"))
}

/// A panic message as sent: paths become their `scrub_path` form (or "<path>"), and a message
/// that could still name something of the user's (a path, a run of 6+ digits such as an ID, an
/// email, quoted text, the user's name) is withheld entirely. Rust quotes data in backticks and
/// single quotes ("inside 'ü' of `MyGame`"), so only its own fixed words may be in backticks.
fn scrub_message(message: &str, user: &[String]) -> Option<String> {
    let first = message.lines().next().unwrap_or("").trim();
    let pathy = |word: &str| word.contains('\\') || word.contains(":/") || word.starts_with('/');
    let words: Vec<String> = first
        .split(' ')
        .map(|word| match pathy(word) {
            true => scrub_path(word.trim_matches(|c: char| !c.is_alphanumeric())).unwrap_or_else(|| "<path>".into()),
            false => word.into(),
        })
        .collect();
    let text = words.join(" ");
    let mut run = 0;
    let long_digits = text.chars().any(|c| {
        run = if c.is_ascii_digit() { run + 1 } else { 0 };
        run >= 6
    });
    let lower = text.to_lowercase();
    let named = user.iter().any(|name| lower.contains(&name.to_lowercase()));
    const RUST: [&str; 6] = ["Result::unwrap()", "Result::unwrap_err()", "Option::unwrap()", "Err", "Ok", "None"];
    let ticked = text.split('`').skip(1).step_by(2).any(|span| !RUST.contains(&span));
    let single = text.split(' ').any(|word| word.starts_with('\''));
    let risky = long_digits || named || ticked || single || text.contains(['"', '@', '\\']) || text.contains(":/");
    (!risky && !text.is_empty()).then(|| text.chars().take(200).collect())
}

/// The user's account name and home folder name, which a message must not contain.
fn user_names() -> Vec<String> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let folder = home.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
    let account = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).ok();
    account.into_iter().chain(folder).filter(|name| name.len() >= 3).collect()
}

fn crash_event(crash: &Crash, id: &str, version: &str, user: &[String]) -> Value {
    let location = crash.location.as_deref().map(split_location);
    let location = location.and_then(|(file, line)| Some((scrub_path(file)?, line)));
    let (kind, value) = match crash.kind {
        CrashKind::Panic => ("Panic".to_string(), scrub_message(&crash.message, user)),
        CrashKind::Fault => {
            let code = crash.code.map_or("Fault".to_string(), |code| format!("Fault 0x{code:08X}"));
            // The fault's own words come from Hangar's fixed list in log.rs, never from data.
            let what = ["access violation", "stack overflow"].into_iter().find(|w| *w == crash.message);
            (code, what.map(String::from))
        }
    };
    let strip_hash = |function: &str| match function.rsplit_once("::h") {
        Some((name, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => name.to_string(),
        _ => function.to_string(),
    };
    let mut frames: Vec<Value> = crash
        .frames
        .iter()
        .filter(|(function, ..)| !function.starts_with('<') || function.contains(" as "))
        .take(50)
        .map(|(function, file, line)| {
            let file = file.as_deref().and_then(scrub_path);
            let mut frame = json!({
                "platform": "custom",
                "lang": "rust",
                "function": strip_hash(function),
                "in_app": file.as_deref().is_some_and(|f| !f.starts_with("crates/gpui")),
                "resolved": true,
            });
            if let Some(file) = file {
                frame["filename"] = file.into();
                frame["lineno"] = line.map_or(Value::Null, Value::from);
            }
            frame
        })
        .collect();
    if frames.is_empty()
        && let Some((file, line)) = &location
    {
        frames.push(json!({
            "platform": "custom", "lang": "rust", "function": "panic", "filename": file,
            "lineno": line, "in_app": true, "resolved": true,
        }));
    }
    // PostHog, like Sentry, lists the outermost frame first.
    frames.reverse();
    let mut exception = json!({
        "type": kind,
        "value": value.as_deref().unwrap_or("(message withheld)"),
        "mechanism": { "handled": false, "synthetic": false },
    });
    if !frames.is_empty() {
        exception["stacktrace"] = json!({ "type": "raw", "frames": frames });
    }
    let mut props = base(id, version);
    props.insert("$exception_list".into(), json!([exception]));
    props.insert("$exception_level".into(), "fatal".into());
    props.insert("process".into(), crash.process.into());
    props.insert("crash".into(), if crash.kind == CrashKind::Panic { "panic" } else { "fault" }.into());
    if let Some((file, line)) = location {
        props.insert("location".into(), format!("{file}:{}", line.unwrap_or(0)).into());
    }
    if let Some(offset) = crash.offset {
        props.insert("offset".into(), format!("{offset:#x}").into());
    }
    json!({ "event": "$exception", "distinct_id": id, "properties": props })
}

/// A random version 4 UUID, from the standard library's randomly seeded hasher keys.
fn new_id() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut bytes = [0u8; 16];
    for half in bytes.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        half.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// `at` as an ISO 8601 UTC time, "2026-12-01T16:06:03.120Z".
fn iso(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (days, secs) = (since.as_secs() / 86_400, since.as_secs() % 86_400);
    let (year, month, day) = civil(days);
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    format!("{year}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{:03}Z", since.subsec_millis())
}

/// The (year, month, day) `days` after 1970-01-01 (Howard Hinnant's algorithm).
pub(crate) fn civil(days: u64) -> (i64, i64, i64) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// Windows' build number, for the app started event. 0 on macOS, which sends none.
#[cfg(target_os = "macos")]
pub fn os_build() -> u32 {
    0
}

/// Windows' build number, for the app started event.
#[cfg(windows)]
pub fn os_build() -> u32 {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut data = [0u16; 32];
    let mut size = (data.len() * 2) as u32;
    // SAFETY: both names are static NUL-terminated strings, and `size` is the byte size of `data`.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let text = String::from_utf16_lossy(&data[..(size as usize / 2).saturating_sub(1)]);
    if status == ERROR_SUCCESS { text.trim().parse().unwrap_or(0) } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = r"2026-12-01 10:00:00.000 host 4100 started 0.1.0 (pid 4100, debug build)
2026-12-01 10:00:05.120 window 4200 panic on thread main at crates\app\src\log.rs:66: HANGAR_CRASH asked for a panic
stack backtrace:
   0: std::backtrace_rs::backtrace::win64::trace
             at /rustc/abc123/library/std/src/../../backtrace/src/backtrace/win64.rs:85
   1: hangar::log::init::{{closure}}::h0123456789abcdef
             at C:\Users\alex\code\Hangar\crates\app\src\log.rs:52:22
   2: <unknown>
2026-12-01 10:00:06.000 host 4100 the window process ended without closing its window
2026-12-01 10:01:00.000 host 4100 fatal exception 0xC0000005 (access violation) at 0x7FF600001234 (loaded at 0x7ff600000000)
";

    #[test]
    fn crash_log_parses_panics_and_faults() {
        let crashes = parse_crashes(LOG);
        assert_eq!(crashes.len(), 2);
        let panic = &crashes[0];
        assert_eq!(
            (panic.stamp.as_str(), panic.process, panic.kind),
            ("2026-12-01 10:00:05.120", "window", CrashKind::Panic)
        );
        assert_eq!(panic.location.as_deref(), Some(r"crates\app\src\log.rs:66"));
        assert_eq!(panic.message, "HANGAR_CRASH asked for a panic");
        assert_eq!(panic.frames.len(), 3);
        assert_eq!(panic.frames[1].1.as_deref(), Some(r"C:\Users\alex\code\Hangar\crates\app\src\log.rs"));
        assert_eq!(panic.frames[1].2, Some(52));
        let fault = &crashes[1];
        assert_eq!((fault.process, fault.kind, fault.code), ("host", CrashKind::Fault, Some(0xC000_0005)));
        assert_eq!((fault.message.as_str(), fault.offset), ("access violation", Some(0x1234)));
        // Shaped like a stamp up to a character that straddles where the process name starts.
        assert!(parse_crashes("2026-12-01 10:00:00.00x\u{e9} host 1 panic on thread main at a.rs:1: b\n").is_empty());
    }

    #[test]
    fn crash_events_keep_only_repo_paths() {
        let crashes = parse_crashes(LOG);
        let event = crash_event(&crashes[0], "id-1", "0.1.0", &["alex".into()]);
        let text = event.to_string();
        assert!(!text.contains("alex") && !text.contains("rustc") && !text.contains(":\\\\"), "{text}");
        let props = &event["properties"];
        assert_eq!(props["location"], "crates/app/src/log.rs:66");
        let exception = &props["$exception_list"][0];
        assert_eq!(exception["value"], "HANGAR_CRASH asked for a panic");
        let frames = exception["stacktrace"]["frames"].as_array().unwrap();
        // Outermost first, <unknown> dropped, hash suffix gone.
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["function"], "hangar::log::init::{{closure}}");
        assert_eq!(frames[0]["filename"], "crates/app/src/log.rs");
        assert!(frames[1].get("filename").is_none());
        let fault = crash_event(&crashes[1], "id-1", "0.1.0", &[]);
        assert_eq!(fault["properties"]["$exception_list"][0]["type"], "Fault 0xC0000005");
        assert_eq!(fault["properties"]["offset"], "0x1234");
    }

    #[test]
    fn messages_lose_paths_and_withhold_ids_and_names() {
        let user = ["alex".to_string()];
        assert_eq!(
            scrub_message(r"could not read C:\Users\x\Hangar\crates\core\src\store.rs here", &user).as_deref(),
            Some("could not read crates/core/src/store.rs here")
        );
        assert_eq!(
            scrub_message(r"no file at D:\Games\MyGame\default.project.json", &user).as_deref(),
            Some("no file at <path>")
        );
        assert_eq!(scrub_message("place 123456 not found", &user), None);
        assert_eq!(scrub_message(r#"called `Result::unwrap()` on an `Err` value: "MyGame""#, &user), None);
        assert_eq!(scrub_message("Alex's folder", &user), None);
        let boundary = "byte index 3 is not a char boundary; it is inside 'ü' (bytes 2..4) of `Lobby`";
        assert_eq!(scrub_message(boundary, &user), None);
        let unwrap = "called `Option::unwrap()` on a `None` value";
        assert_eq!(scrub_message(unwrap, &user).as_deref(), Some(unwrap));
        assert_eq!(
            scrub_message("index out of bounds: the len is 3 but the index is 7", &user).as_deref(),
            Some("index out of bounds: the len is 3 but the index is 7")
        );
        assert_eq!(scrub_path("/home/alex/.cargo/registry/src/index.crates.io-1949/serde-1.0/src/de.rs"), None);
    }

    #[test]
    fn usage_events_are_anonymous_and_typed() {
        let at = UNIX_EPOCH + Duration::from_millis(1_764_604_800_120);
        let event = usage_event(&Usage::PageViewed { page: Screen::SettingsPrivacy }, "id-1", "0.1.0", at);
        assert_eq!(event["event"], "page_viewed");
        assert_eq!(event["distinct_id"], "id-1");
        assert_eq!(event["timestamp"], "2025-12-01T16:00:00.120Z");
        let props = &event["properties"];
        assert_eq!(props["$process_person_profile"], false);
        assert_eq!(props["$geoip_disable"], true);
        assert_eq!(props["page"], "settings_privacy");
        let cloud = usage_event(&Usage::CloudAction { action: Action::Publish, env: Env::Test }, "id-1", "0.1.0", at);
        assert_eq!((&cloud["properties"]["action"], &cloud["properties"]["env"]), (&json!("publish"), &json!("test")));
    }

    #[test]
    fn an_install_counts_once_a_day_week_and_month() {
        let day = |y: i64, m: i64, d: i64| (0..40_000).find(|&n| civil(n) == (y, m, d)).unwrap();
        let count = |first, last, today| daily_count(Some(Counted { first, last }), today);
        let monday = day(2026, 11, 30);
        let new = daily_count(None, monday).unwrap();
        assert!(new.new_install && new.first_this_week && new.first_this_month && new.age == Age::FirstWeek);
        assert_eq!(count(monday, monday, monday), None, "once a day");
        // Tuesday is the same week, but December.
        let tuesday = count(monday, monday, monday + 1).unwrap();
        assert!(!tuesday.new_install && !tuesday.first_this_week && tuesday.first_this_month);
        // Sunday to Monday is a new week in the same month.
        let next = count(monday, day(2026, 12, 6), day(2026, 12, 7)).unwrap();
        assert!(next.first_this_week && !next.first_this_month && next.age == Age::FirstMonth);
        assert_eq!(count(monday, monday, monday + 30).unwrap().age, Age::Older);
        // The same month a year later, and a clock set back, still count.
        assert!(count(monday, monday, day(2027, 11, 30)).unwrap().first_this_month);
        assert!(count(monday, monday + 100, monday).is_some());
    }

    #[test]
    fn counts_carry_a_new_id_each_time() {
        let count = daily_count(None, 20_000).unwrap();
        let [a, b] = [(); 2].map(|()| count_event(&count, "0.1.0", UNIX_EPOCH));
        assert_ne!(a["distinct_id"], b["distinct_id"]);
        assert_eq!(a["properties"]["age"], "first_week");
        assert_eq!(a["properties"]["$process_person_profile"], false);
    }

    #[test]
    fn install_ids_are_random_uuids() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        assert_eq!((a.len(), &a[14..15]), (36, "4"));
    }
}

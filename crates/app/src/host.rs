//! The host (`Hangar.exe`): one per data folder, in the tray (the menu bar on macOS). It owns the
//! hub (account, store, keys, places engine, agent sessions and approvals) and the control server
//! HangarMCP calls. Its main thread runs the system's loop, which the tray icon needs (a plain
//! Win32 message loop, or NSApplication on macOS; see `platform`), and it never loads the GPU. The
//! window is a separate process (`Hangar.exe --window`) started on demand, so closing it gives all
//! of its memory back while agents keep working.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime};

use hangar_control::{ControlServer, Handler};
use hangar_core::{AgentId, Sent, Settings, Store, WorkspaceId};
use hangar_places::BridgeUpdate;

use crate::hub::{Change, Hub};
use crate::ipc::{self, Open, ToHost, ToWindow, Unclean};
use crate::telemetry::{self, Usage};
use crate::tray::{self, Tray};
use crate::updates::{self, Updater};
use crate::{connect, instance, log, platform, startup};

/// What the tray, second launches, the hub and the window process ask of the host.
pub enum Msg {
    /// Open the window, or bring it to the front; with a workspace, on its Inbox.
    Show(Option<WorkspaceId>),
    /// Open the window on the Inbox of the game with the oldest waiting approval.
    ShowWaiting,
    /// Show the hidden lane Studio the tray lists at this index, or with None every hidden one.
    ShowHidden(Option<usize>),
    /// Start a place's sync from the tray, or stop it while it runs.
    ToggleSync(WorkspaceId, String),
    /// A notification was clicked: open the window where it points. Windows' tray tells.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    NotificationClicked,
    /// The taskbar switched between light and dark: redraw the tray glyph to match. Windows only.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    TaskbarTheme,
    /// Quit, and why (for the log): the tray's Quit or `Hangar.exe --quit`.
    Quit(&'static str),
    /// The window process with this number is closing or gone.
    WindowClosed(u64),
    /// The window process with this number ended without closing its window first.
    WindowLost(u64),
    /// The updater's state changed: send it to the window.
    Updates,
    /// Quit and start Hangar.exe again, and why: an update is in place, or Settings' Restart.
    Restart(&'static str),
    /// The hub's state changed: send the window a snapshot and, unless only Output changed, update
    /// the tray and maybe notify.
    Changed,
    /// The window lost track of the events it has: send them all again.
    Resync,
}

/// Messages queue here; `platform::wake` then has the main thread handle them.
static INBOX: OnceLock<mpsc::Sender<Msg>> = OnceLock::new();
/// A Changed message is queued; changes come in bursts, and one snapshot covers them.
static CHANGED: AtomicBool = AtomicBool::new(false);
/// A change since the last Changed was more than Output, so the tray and notifications look again.
/// Set at start, for the first look.
static ALERTS: AtomicBool = AtomicBool::new(true);
/// A window process is open; only it shows Output, so Output alone wakes nothing without one.
static WINDOW: AtomicBool = AtomicBool::new(false);
/// The least time between two Changed snapshots: a burst of changes (an agent's calls, a Studio's
/// Output) gets one per gap, however many it holds, and the window redraws as often at most.
const SNAPSHOT_GAP: Duration = Duration::from_millis(100);

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// Ask the host's thread to do something; callable from any thread.
pub fn post(msg: Msg) {
    if let Some(tx) = INBOX.get() {
        let _ = tx.send(msg);
        platform::wake();
    }
}

/// Why the host ends, and the reason the log gives.
#[derive(Clone, Copy)]
enum Exit {
    Quit(&'static str),
    /// Hangar.exe starts again once this one is gone (an update was installed, or Settings asked).
    Restart(&'static str),
}

/// On the main thread, after `post`: handle the queued messages, and quit when one says so.
fn on_wake() {
    let Some(exit) = HOST.with(|host| host.borrow_mut().as_mut().and_then(Host::drain)) else { return };
    if let Some(host) = HOST.with(|host| host.borrow_mut().take()) {
        host.shutdown(matches!(exit, Exit::Quit(_)));
    }
    match exit {
        Exit::Quit(reason) => {
            log::exit(reason);
            // Agents ask the user to open Hangar again rather than start it themselves.
            if let Some(quit) = hangar_control::quit_path() {
                let _ = hangar_core::write_atomic(&quit, b"");
            }
        }
        Exit::Restart(reason) => {
            log::exit(reason);
            // The new host waits for this one to exit, so it can take the single-instance lock.
            let started = std::env::current_exe().and_then(|exe| {
                let mut command = Command::new(exe);
                command.arg("--after").arg(std::process::id().to_string());
                #[cfg(windows)]
                std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // CREATE_NO_WINDOW
                command.spawn()
            });
            if let Err(error) = started {
                log::line(&format!("could not start Hangar again: {error}"));
            }
        }
    }
    platform::quit();
}

/// Lines for the open window process, if any.
type Sink = Arc<Mutex<Option<mpsc::Sender<String>>>>;

struct Host {
    hub: Arc<Hub>,
    inbox: mpsc::Receiver<Msg>,
    tray: Option<Tray>,
    window: Option<(u64, Child)>,
    opened: u64,
    sink: Sink,
    /// What the open window has of each agent's events, so a snapshot sends only the rest.
    sent: Sent,
    control: Option<ControlServer>,
    /// Studio's bridge port could not be served at start (another program held it): opening the
    /// window tries again.
    bridge_down: bool,
    updater: Arc<Updater>,
    /// How the last run, or the last window, ended badly; the next window opened says so once.
    unclean: Option<Unclean>,
    /// Approvals already seen, so each notifies once.
    seen: HashSet<(AgentId, usize)>,
    /// When the last Changed snapshot went out (see `SNAPSHOT_GAP`).
    changed_at: Instant,
    /// Agents already seen done or failed, and the key warnings already given (kept in warned.json, so
    /// a restart doesn't repeat them), so each notifies once.
    finished: HashSet<AgentId>,
    expiring: HashSet<String>,
    /// What the last notification was about, which its click opens.
    notified: Option<Open>,
    /// The notice last seen, so a new one notifies once while the window is closed or behind.
    noticed: Option<String>,
}

impl Host {
    /// Handle the queued messages; how the host ends, once it should.
    fn drain(&mut self) -> Option<Exit> {
        while let Ok(msg) = self.inbox.try_recv() {
            match msg {
                Msg::Show(inbox) => self.show(inbox.map(Open::Inbox)),
                Msg::ShowWaiting => {
                    let first = self.hub.alerts(SystemTime::now()).waiting.first().map(|w| w.workspace);
                    self.show(first.map(Open::Inbox));
                }
                Msg::ShowHidden(index) => {
                    let hidden = self.hub.hidden_lanes().into_iter().enumerate();
                    let picked = hidden.filter(|(at, _)| index.is_none_or(|index| index == *at));
                    for (_, (workspace, place, lane, _)) in picked {
                        self.hub.command(hangar_core::Command::Studio {
                            workspace,
                            place,
                            lane,
                            studio: hangar_core::Studio::Shown,
                        });
                    }
                }
                Msg::ToggleSync(workspace, place) => {
                    if let Some(command) = self.hub.toggle_sync(workspace, &place) {
                        self.hub.command(command);
                    }
                }
                Msg::NotificationClicked => self.show(self.notified),
                Msg::TaskbarTheme => {
                    if let Some(tray) = &self.tray {
                        tray.update_glyph();
                    }
                }
                Msg::Quit(reason) => return Some(Exit::Quit(reason)),
                Msg::Restart(reason) => return Some(Exit::Restart(reason)),
                Msg::Updates => self.send(&ToWindow::Updates { state: self.updater.state() }),
                Msg::WindowLost(id) => {
                    if self.window.as_ref().is_some_and(|(open, _)| *open == id) {
                        log::line("the window process ended without closing its window");
                        telemetry::scan_crashes();
                        self.unclean = Some(Unclean::Window);
                    }
                    self.window_closed(id);
                }
                Msg::WindowClosed(id) => self.window_closed(id),
                Msg::Changed => {
                    // CHANGED stays set while it waits, so the changes meanwhile queue nothing more.
                    let wait = SNAPSHOT_GAP.saturating_sub(self.changed_at.elapsed());
                    if !wait.is_zero() {
                        std::thread::spawn(move || {
                            std::thread::sleep(wait);
                            post(Msg::Changed);
                        });
                        continue;
                    }
                    CHANGED.store(false, Ordering::SeqCst);
                    self.changed_at = Instant::now();
                    self.send_state();
                    if ALERTS.swap(false, Ordering::SeqCst) {
                        self.alerts();
                    }
                }
                Msg::Resync => {
                    self.sent = Sent::default();
                    self.send_state();
                }
            }
        }
        None
    }

    /// Window process `id` is closing or gone. Sent when the window starts closing and again when
    /// its process ends.
    fn window_closed(&mut self, id: u64) {
        if self.window.as_ref().is_some_and(|(open, _)| *open == id) {
            if let Some((_, mut child)) = self.window.take() {
                // Reaped once it exits, so closed windows leave no zombie processes.
                std::thread::spawn(move || {
                    if let Ok(status) = child.wait()
                        && !status.success()
                    {
                        log::line(&format!("the window process exited with {status}"));
                    }
                });
            }
            *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = None;
            WINDOW.store(false, Ordering::SeqCst);
        }
    }

    /// Sends the open window a snapshot. Only an open window reads it, and a window that opens
    /// gets a whole one.
    fn send_state(&mut self) {
        if let Some(tx) = &*self.sink.lock().unwrap_or_else(PoisonError::into_inner) {
            let _ = tx.send(ipc::state_line(&self.hub.snapshot(&mut self.sent)));
        }
    }

    fn send(&self, message: &ToWindow) {
        if let Some(tx) = &*self.sink.lock().unwrap_or_else(PoisonError::into_inner) {
            let _ = tx.send(ipc::line(message));
        }
    }

    /// Shows the waiting count on the tray, and notifies about what is new while the window is
    /// closed or behind another, as the Notifications settings allow: approvals, agents that
    /// finished or failed, keys about to expire; and a new problem in the banner, such as a sync the
    /// tray started that failed. A click opens the first one's page. Runs on every change (and so
    /// at startup), never on a timer.
    fn alerts(&mut self) {
        let alerts = self.hub.alerts(SystemTime::now());
        let notify = &alerts.notify;
        let mut lines: Vec<(&str, String, Option<Open>)> = Vec::new();
        let fresh: Vec<_> = alerts.waiting.iter().filter(|w| !self.seen.contains(&(w.agent, w.event))).collect();
        if let Some(first) = fresh.first().filter(|_| notify.approvals) {
            let more = match fresh.len() {
                1 => String::new(),
                count => format!(" (and {} more)", count - 1),
            };
            lines.push(("Approval needed", format!("{}{more}", first.text), Some(Open::Inbox(first.workspace))));
        }
        for (agent, failed, text) in alerts.finished.iter().filter(|(agent, ..)| !self.finished.contains(agent)) {
            match failed {
                true if notify.failed => lines.push(("Agent failed", text.clone(), Some(Open::Agent(*agent)))),
                false if notify.finished => lines.push(("Agent finished", text.clone(), Some(Open::Agent(*agent)))),
                _ => {}
            }
        }
        for (_, text) in alerts.expiring.iter().filter(|(key, _)| !self.expiring.contains(key) && notify.expiring) {
            lines.push(("Key expiring", text.clone(), Some(Open::Keys)));
        }
        let notice = self.hub.current_notice();
        if let Some(text) = notice.as_ref().filter(|_| notice != self.noticed) {
            lines.push(("Hangar", text.clone(), None));
        }
        self.noticed = notice;
        let in_front = self.window.as_ref().is_some_and(|(_, child)| platform::in_front(child.id()));
        if let Some(tray) = self.tray.as_ref().filter(|_| !in_front && !lines.is_empty()) {
            match lines.as_slice() {
                [(title, text, _)] => tray.notify(title, text),
                _ => {
                    let texts: Vec<&str> = lines.iter().map(|(_, text, _)| text.as_str()).collect();
                    tray.notify("Hangar", &texts.join("\n"))
                }
            }
            self.notified = lines[0].2;
        }
        if let Some(tray) = &self.tray {
            let hidden: Vec<String> = self.hub.hidden_lanes().into_iter().map(|(.., label)| label).collect();
            tray.set_status(alerts.waiting.len(), &hidden, &self.hub.tray_places());
        }
        self.seen = alerts.waiting.iter().map(|w| (w.agent, w.event)).collect();
        self.finished = alerts.finished.into_iter().map(|(agent, ..)| agent).collect();
        let expiring: HashSet<String> = alerts.expiring.into_iter().map(|(warning, _)| warning).collect();
        if expiring != self.expiring {
            if let (Some(file), Ok(json)) = (warned_file(), serde_json::to_vec(&expiring)) {
                let _ = hangar_core::write_atomic(&file, &json);
            }
            self.expiring = expiring;
        }
    }

    /// Focus the window, starting its process when it is not open, on the page `open` names. While
    /// the bridge port is down, serving it is tried again first, so the user only has to free it and
    /// open the window.
    fn show(&mut self, open: Option<Open>) {
        platform::allow_foreground();
        if self.bridge_down {
            match self.hub.engine().listen() {
                Ok(port) => {
                    self.bridge_down = false;
                    self.hub.clear_notice(BRIDGE_DOWN);
                    log::line(&format!("bridge port {port} served after all"));
                    // hangar-sync finds the bridge port's owner in control.json.
                    if let Some(control) = &self.control
                        && let Err(error) = control.set_bridge(port)
                    {
                        log::line(&format!("could not record the bridge port in control.json: {error}"));
                    }
                }
                Err(error) => self.hub.notice(bridge_down(&error)),
            }
        }
        if self.window.is_none() {
            match self.open_window() {
                Ok(window) => self.window = Some(window),
                Err(error) => return eprintln!("Could not open the window: {error}"),
            }
        }
        self.send(&ToWindow::Show { open });
    }

    /// Start `Hangar.exe --window` with the state to draw: one thread writes its input, one reads
    /// its messages and applies them in order.
    fn open_window(&mut self) -> std::io::Result<(u64, Child)> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--window")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            unreachable!("both are piped")
        };
        self.opened += 1;
        let window = self.opened;
        let (tx, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in lines {
                if writeln!(input, "{line}").and_then(|()| input.flush()).is_err() {
                    break;
                }
            }
        });
        // The plugin may have changed since the last window.
        self.hub.refresh_bridge();
        // Before its first snapshot, so Output printed after that snapshot reaches it.
        WINDOW.store(true, Ordering::SeqCst);
        self.sent = Sent::default();
        let _ = tx.send(ipc::state_line(&self.hub.snapshot(&mut self.sent)));
        let _ = tx.send(ipc::line(&ToWindow::Updates { state: self.updater.state() }));
        if let Some(what) = self.unclean.take() {
            let _ = tx.send(ipc::line(&ToWindow::Unclean { what }));
        }
        let (hub, replies, updater) = (Arc::clone(&self.hub), tx.clone(), Arc::clone(&self.updater));
        std::thread::spawn(move || {
            let mut closing = false;
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<ToHost>(&line) {
                    Ok(ToHost::Command { command }) => hub.command(command),
                    Ok(ToHost::CheckKey { id, secret }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let result = hub.check_key(secret);
                            let _ = replies.send(ipc::line(&ToWindow::KeyChecked { id, result }));
                        });
                    }
                    Ok(ToHost::Diff { id, workspace, agent, file }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let (result, path) = hub.file_diff(workspace, agent, &file);
                            let _ = replies.send(ipc::line(&ToWindow::Diff { id, result, path }));
                        });
                    }
                    Ok(ToHost::Revert { workspace, agent, changes }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let result = hub.revert(workspace, agent, changes);
                            let _ = replies.send(ipc::line(&ToWindow::Reverted { result }));
                        });
                    }
                    Ok(ToHost::LaneMemory { id }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let memory = hub.lane_memory();
                            let _ = replies.send(ipc::line(&ToWindow::LaneMemory { id, memory }));
                        });
                    }
                    Ok(ToHost::SyncLog { id, workspace, place, lane }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let lines = hub.sync_log(workspace, &place, lane);
                            let _ = replies.send(ipc::line(&ToWindow::SyncLog { id, lines }));
                        });
                    }
                    Ok(ToHost::Resolve { id, workspace, place, lane, keys, keep }) => {
                        let replies = replies.clone();
                        hub.resolve(workspace, place, lane, keys, keep, move |result| {
                            let _ = replies.send(ipc::line(&ToWindow::Resolved { id, result }));
                        });
                    }
                    Ok(ToHost::Resync) => post(Msg::Resync),
                    Ok(ToHost::Rojo { id, workspace, place, lane, action }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let result = hub.rojo(workspace, &place, lane, &action);
                            let _ = replies.send(ipc::line(&ToWindow::Rojo { id, result }));
                        });
                    }
                    Ok(ToHost::RecheckKey { key }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let result = hub.recheck_key(&key);
                            let _ = replies.send(ipc::line(&ToWindow::KeyRechecked { key, result }));
                        });
                    }
                    Ok(ToHost::CheckSkills { workspace, force }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let checks = hub.sources.check(&hub.skill_sources(workspace), force);
                            let _ = replies.send(ipc::line(&ToWindow::SkillChecks { checks }));
                        });
                    }
                    Ok(ToHost::GithubOffered { id, url }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let result = hub.sources.offered(&url);
                            let _ = replies.send(ipc::line(&ToWindow::GithubOffered { id, result }));
                        });
                    }
                    Ok(ToHost::GithubFetch { id, urls }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let result = hub.sources.fetch(&urls);
                            let _ = replies.send(ipc::line(&ToWindow::GithubFetched { id, result }));
                        });
                    }
                    Ok(ToHost::Track { event }) => telemetry::track(event),
                    Ok(ToHost::CheckUpdates) => updater.check_now(),
                    Ok(ToHost::Restart) => post(Msg::Restart("Restart from Settings")),
                    Ok(ToHost::InstallUpdate) => updater.install_now(),
                    Ok(ToHost::Closing) => {
                        closing = true;
                        post(Msg::WindowClosed(window));
                    }
                    // Never echoed: the line may hold a secret.
                    Err(error) => eprintln!("Unreadable message from the window: {error}"),
                }
            }
            post(if closing { Msg::WindowClosed(window) } else { Msg::WindowLost(window) });
        });
        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        Ok((window, child))
    }

    /// Quit (`quit`) or restart: the window process, the control server and every sync stop, and on
    /// quit the Studios Hangar opened are closed or shown (see `Hub::shutdown`).
    fn shutdown(mut self, quit: bool) {
        self.tray = None;
        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = None;
        WINDOW.store(false, Ordering::SeqCst);
        if let Some((_, mut child)) = self.window.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(server) = self.control.take() {
            server.close();
        }
        self.hub.shutdown(quit);
        telemetry::flush();
    }
}

/// How the notice about the bridge port starts, so it can be cleared once the port is served.
const BRIDGE_DOWN: &str = "Studio's bridge cannot reach Hangar";

/// The notice for a bridge port Hangar could not serve: who holds it, and what to do.
fn bridge_down(error: &std::io::Error) -> String {
    format!("{BRIDGE_DOWN}: {error}. Close that program, then open this window again to retry.")
}

pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--quit") {
        std::process::exit(instance::quit(Duration::from_secs(30)));
    }
    // Restarted: the old host is still winding down and holds the instance lock.
    if let Some(pid) = args.iter().position(|a| a == "--after").and_then(|at| args.get(at + 1)?.parse().ok()) {
        platform::wait_for_exit(pid, Duration::from_secs(30));
    }
    platform::init(on_wake);
    let (tx, inbox) = mpsc::channel();
    let _ = INBOX.set(tx);
    // A start at sign-in goes straight to the tray.
    let background = args.iter().any(|arg| arg == startup::BACKGROUND);
    // A second launch asks this host to show its window, and exits.
    if !instance::claim(background) {
        return;
    }
    log::init("host");
    let app_dir =
        std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)).unwrap_or_default();
    // Started by an agent, Hangar would run in its folder (often a worktree), and so would every
    // Studio it opens, which keeps Windows from deleting or renaming that folder.
    let _ = std::env::set_current_dir(&app_dir);
    updates::remove_replaced(&app_dir);
    if let Some(quit) = hangar_control::quit_path() {
        let _ = std::fs::remove_file(quit);
    }
    let Some(data) = hangar_core::data_dir() else {
        instance::release();
        return platform::show_error("Hangar has no data folder.");
    };
    let store = Store::new(data.clone());
    store.remove_stale_temps(Duration::from_secs(60));
    let (account, account_aside) = match Hub::load(&store) {
        Ok(loaded) => loaded,
        Err(error) => {
            log::line(&format!("could not load the keys and games: {error}"));
            // The error shows until it is closed; a launch meanwhile shows its own instead of none.
            instance::release();
            return platform::show_error(&format!(
                "Could not load your keys and games in {}:\n\n{error}",
                data.display()
            ));
        }
    };
    let (settings, settings_aside) = Settings::load_or_set_aside(SystemTime::now());
    let beta = settings.beta_updates;
    telemetry::init(data.clone(), &settings);
    let hub = Hub::new(store, account, settings, data, |change| {
        match change {
            Change::State => ALERTS.store(true, Ordering::SeqCst),
            Change::Output if !WINDOW.load(Ordering::SeqCst) => return,
            Change::Output => {}
        }
        if !CHANGED.swap(true, Ordering::SeqCst) {
            post(Msg::Changed);
        }
    });
    // Before any Studio opens. Studio reloads a plugin whose file changes, so while one runs (a lane
    // kept open across an update, the user's own) the update waits until each Studio's bridge says it
    // holds nothing its files do not, asked as bridges come and go.
    match hub.engine().update_bridge() {
        Some(BridgeUpdate::Updated(_)) => log::line("updated the bridge plugin Hangar installed to this build"),
        Some(BridgeUpdate::Waits) => log::line("Studios are open, so the bridge plugin updates once each is at rest"),
        Some(BridgeUpdate::Failed(error)) => log::line(&format!("could not update the bridge plugin: {error}")),
        None => {}
    }
    // Settings shows the update, or that it waits.
    hub.refresh_bridge();
    let bridge = hub.engine().listen().inspect_err(|error| hub.notice(bridge_down(error)));
    hub.start_places();
    let parent = platform::parent().map_or("unknown".into(), |(pid, name)| format!("{name} {pid}"));
    let port = bridge.as_ref().map_or_else(|error| format!("unavailable, {error}"), u16::to_string);
    let build = if cfg!(debug_assertions) { "debug" } else { "release" };
    let unclean =
        log::begin_run(&format!("pid {}, parent {parent}, bridge port {port}, {build} build", std::process::id()))
            .map(|_| Unclean::Host);
    telemetry::track(Usage::AppStarted { os_build: telemetry::os_build(), debug: cfg!(debug_assertions), beta });
    telemetry::scan_crashes();
    for (what, aside) in [("keys and games", account_aside), ("settings", settings_aside)] {
        let Some(aside) = aside else { continue };
        let name = aside.path.file_name().unwrap_or_default().to_string_lossy();
        log::line(&format!("could not read the {what}, kept the file as {name}: {}", aside.error));
        hub.notice(format!(
            "Your {what} could not be read. The file was kept as {name} in Hangar's data folder, and Hangar started without it."
        ));
    }
    // Run from inside the ZIP, Hangar.exe is alone in a temp folder: nothing may point at it.
    if !connect::extracted() {
        log::line("HangarMCP is not beside Hangar.exe, so startup and agent connections are off");
        hub.notice(connect::EXTRACT.into());
    } else {
        if let Some(what) = startup::on_start() {
            log::line(what);
        }
        // Moved since agents were connected, their entries still start the old HangarMCP.
        let server = connect::server();
        let stale: Vec<&str> = connect::Client::ALL
            .into_iter()
            .filter(|client| matches!(connect::hookup(*client, &server), Ok(connect::Hookup::Elsewhere(_))))
            .map(connect::Client::label)
            .collect();
        if !stale.is_empty() {
            let starts = if stale.len() == 1 { "starts" } else { "start" };
            hub.notice(format!(
                "{} {starts} another copy of HangarMCP. Update it in Settings > Agents.",
                stale.join(" and ")
            ));
        }
    }
    let handler: Arc<dyn Handler> = hub.clone();
    let down = bridge.is_err();
    let control = ControlServer::start(handler, hub.notifier(), bridge.ok())
        .inspect_err(|error| {
            log::line(&format!("agents cannot reach Hangar, no control API or control.json: {error}"));
            hub.notice(format!("Agents cannot reach Hangar: {error}"));
        })
        .ok();
    tray::forward_events();
    let tray = Tray::build().inspect_err(|error| eprintln!("Could not show the tray icon: {error}")).ok();
    // What was already waiting or finished notified before, and so did the key warnings in warned.json.
    let alerts = hub.alerts(SystemTime::now());
    // GitHub calls use the GitHub CLI's sign-in now (`gh`); a token older versions saved goes. It
    // is one for every profile, so an isolated one (HANGAR_DATA_DIR) leaves it to the user's own.
    #[cfg(windows)]
    if std::env::var_os("HANGAR_DATA_DIR").is_none_or(|dir| dir.is_empty()) {
        let _ = hangar_cloud::secrets::delete_old_github_token();
    }
    let host = Host {
        hub,
        inbox,
        tray,
        window: None,
        opened: 0,
        sink: Arc::default(),
        sent: Sent::default(),
        control,
        bridge_down: down,
        updater: Updater::start(app_dir, || post(Msg::Updates), || post(Msg::Restart("restarting into the update"))),
        unclean,
        changed_at: Instant::now().checked_sub(SNAPSHOT_GAP).unwrap_or_else(Instant::now),
        seen: alerts.waiting.iter().map(|w| (w.agent, w.event)).collect(),
        finished: alerts.finished.into_iter().map(|(agent, ..)| agent).collect(),
        expiring: warned_file()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default(),
        notified: None,
        noticed: None,
    };
    HOST.with(|slot| *slot.borrow_mut() = Some(host));
    if !background {
        post(Msg::Show(None));
    }
    post(Msg::Changed);
    platform::run();
}

/// Where the key warnings already given are kept.
fn warned_file() -> Option<std::path::PathBuf> {
    hangar_core::data_dir().map(|dir| dir.join("warned.json"))
}

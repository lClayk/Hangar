//! The host (`Hangar.exe`): one per data folder, in the tray. It owns the hub (account, store,
//! keys, places engine, agent sessions and approvals) and the control server HangarMCP calls. It
//! runs a plain Win32 message loop on the main thread (the tray icon needs one) and never loads the
//! GPU. The window is a separate process (`Hangar.exe --window`) started on demand, so closing it
//! gives all of its memory back while agents keep working.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::SystemTime;

use hangar_cloud::{ApiKey, secrets};
use hangar_control::{ControlServer, Handler};
use hangar_core::{AgentId, Settings, Store, WorkspaceId};

use crate::hub::Hub;
use crate::ipc::{self, ToHost, ToWindow};
use crate::tray::{self, Tray};
use crate::{instance, platform};

/// What the tray, second launches, the hub and the window process ask of the host.
pub enum Msg {
    /// Open the window, or bring it to the front; with a workspace, on its Inbox.
    Show(Option<WorkspaceId>),
    /// Open the window on the Inbox of the game with the oldest waiting approval.
    ShowWaiting,
    NotificationClicked,
    /// The taskbar switched between light and dark: redraw the tray glyph to match.
    TaskbarTheme,
    Quit,
    /// The window process with this number is closing or gone.
    WindowClosed(u64),
    /// The hub's state changed: send the window a snapshot, update the tray, maybe notify.
    Changed,
}

/// Messages queue here; `platform::wake` then has the main thread handle them.
static INBOX: OnceLock<mpsc::Sender<Msg>> = OnceLock::new();
/// A Changed message is queued; changes come in bursts, and one snapshot covers them.
static CHANGED: AtomicBool = AtomicBool::new(false);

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

/// On the main thread, after `post`: handle the queued messages, and quit when one says so.
fn on_wake() {
    let quit = HOST.with(|host| host.borrow_mut().as_mut().is_some_and(|host| !host.drain()));
    if quit {
        if let Some(host) = HOST.with(|host| host.borrow_mut().take()) {
            host.shutdown();
        }
        platform::quit();
    }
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
    control: Option<ControlServer>,
    /// Approvals already seen, so each notifies once.
    seen: HashSet<(AgentId, usize)>,
    /// Agents already seen done or failed, and keys already seen expiring, so each notifies once.
    finished: HashSet<AgentId>,
    expiring: HashSet<String>,
    /// The workspace of the last notification, which its click opens on.
    notified: Option<WorkspaceId>,
}

impl Host {
    /// Handle the queued messages; false once the host should quit.
    fn drain(&mut self) -> bool {
        while let Ok(msg) = self.inbox.try_recv() {
            match msg {
                Msg::Show(inbox) => self.show(inbox),
                Msg::ShowWaiting => {
                    let first = self.hub.alerts(SystemTime::now()).waiting.first().map(|w| w.workspace);
                    self.show(first);
                }
                Msg::NotificationClicked => self.show(self.notified),
                Msg::TaskbarTheme => {
                    if let Some(tray) = &self.tray {
                        tray.update_glyph();
                    }
                }
                Msg::Quit => return false,
                Msg::WindowClosed(id) => {
                    // Sent when the window starts closing and again when its process ends.
                    if self.window.as_ref().is_some_and(|(open, _)| *open == id) {
                        if let Some((_, mut child)) = self.window.take() {
                            // Reaped once it exits, so closed windows leave no zombie processes.
                            std::thread::spawn(move || child.wait());
                        }
                        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    }
                }
                Msg::Changed => {
                    CHANGED.store(false, Ordering::SeqCst);
                    self.send(&ToWindow::State { snapshot: self.hub.snapshot() });
                    self.alerts();
                }
            }
        }
        true
    }

    fn send(&self, message: &ToWindow) {
        if let Some(tx) = &*self.sink.lock().unwrap_or_else(PoisonError::into_inner) {
            let _ = tx.send(ipc::line(message));
        }
    }

    /// Shows the waiting count on the tray, and notifies about what is new while the window is
    /// closed or behind another, as the Notifications settings allow: approvals, agents that
    /// finished or failed, keys about to expire. Runs on every change (and so at startup), never on
    /// a timer.
    fn alerts(&mut self) {
        let alerts = self.hub.alerts(SystemTime::now());
        let notify = &alerts.notify;
        let mut lines: Vec<(&str, String)> = Vec::new();
        let fresh: Vec<_> = alerts.waiting.iter().filter(|w| !self.seen.contains(&(w.agent, w.event))).collect();
        let approval = fresh.first().filter(|_| notify.approvals).map(|first| first.workspace);
        if let Some(first) = fresh.first().filter(|_| notify.approvals) {
            let more = match fresh.len() {
                1 => String::new(),
                count => format!(" (and {} more)", count - 1),
            };
            lines.push(("Approval needed", format!("{}{more}", first.text)));
        }
        for (_, failed, text) in alerts.finished.iter().filter(|(agent, ..)| !self.finished.contains(agent)) {
            match failed {
                true if notify.failed => lines.push(("Agent failed", text.clone())),
                false if notify.finished => lines.push(("Agent finished", text.clone())),
                _ => {}
            }
        }
        for (_, text) in alerts.expiring.iter().filter(|(key, _)| !self.expiring.contains(key) && notify.expiring) {
            lines.push(("Key expiring", text.clone()));
        }
        let in_front = self.window.as_ref().is_some_and(|(_, child)| platform::in_front(child.id()));
        if let Some(tray) = self.tray.as_ref().filter(|_| !in_front && !lines.is_empty()) {
            match lines.as_slice() {
                [(title, text)] => tray.notify(title, text),
                _ => tray.notify("Hangar", &lines.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join("\n")),
            }
            self.notified = approval;
        }
        if let Some(tray) = &self.tray {
            tray.set_waiting(alerts.waiting.len());
        }
        self.seen = alerts.waiting.iter().map(|w| (w.agent, w.event)).collect();
        self.finished = alerts.finished.into_iter().map(|(agent, ..)| agent).collect();
        self.expiring = alerts.expiring.into_iter().map(|(key, _)| key).collect();
    }

    /// Focus the window, starting its process when it is not open.
    fn show(&mut self, inbox: Option<WorkspaceId>) {
        platform::allow_foreground();
        if self.window.is_none() {
            match self.open_window() {
                Ok(window) => self.window = Some(window),
                Err(error) => return eprintln!("Could not open the window: {error}"),
            }
        }
        self.send(&ToWindow::Show { inbox });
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
        let _ = tx.send(ipc::line(&ToWindow::State { snapshot: self.hub.snapshot() }));
        let _ = tx.send(ipc::line(&ToWindow::GithubToken { set: github_token() }));
        let (hub, replies) = (Arc::clone(&self.hub), tx.clone());
        std::thread::spawn(move || {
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
                    Ok(ToHost::SyncLog { id, workspace, place, lane }) => {
                        let (hub, replies) = (Arc::clone(&hub), replies.clone());
                        std::thread::spawn(move || {
                            let lines = hub.sync_log(workspace, &place, lane);
                            let _ = replies.send(ipc::line(&ToWindow::SyncLog { id, lines }));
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
                    Ok(ToHost::SetGithubToken { token }) => {
                        let saved = match token {
                            Some(token) => secrets::store_github_token(&ApiKey::new(token)),
                            None => secrets::delete_github_token(),
                        };
                        if let Err(error) = saved {
                            hub.set_notice(format!("Could not save the GitHub token: {error}"));
                        }
                        hub.sources.forget_errors();
                        let _ = replies.send(ipc::line(&ToWindow::GithubToken { set: github_token() }));
                    }
                    Ok(ToHost::Closing) => post(Msg::WindowClosed(window)),
                    // Never echoed: the line may hold a secret.
                    Err(error) => eprintln!("Unreadable message from the window: {error}"),
                }
            }
            post(Msg::WindowClosed(window));
        });
        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        Ok((window, child))
    }

    /// Quit: the window process, the control server and every sync stop.
    fn shutdown(mut self) {
        self.tray = None;
        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if let Some((_, mut child)) = self.window.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(server) = self.control.take() {
            server.close();
        }
        self.hub.shutdown();
    }
}

/// An error dialog, for when the host cannot start.
fn show_error(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    // SAFETY: both strings outlive the call, and no owner window is needed.
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Hangar could not start"), MB_OK | MB_ICONERROR);
    }
}

pub fn run() {
    platform::init(on_wake);
    let (tx, inbox) = mpsc::channel();
    let _ = INBOX.set(tx);
    // A second launch asks this host to show its window, and exits.
    if !instance::claim() {
        return;
    }
    let Some(data) = hangar_core::data_dir() else { return show_error("Hangar has no data folder.") };
    let store = Store::new(data.clone());
    let account = match Hub::load(&store) {
        Ok(account) => account,
        Err(error) => return show_error(&format!("Could not load the account in {}:\n\n{error}", data.display())),
    };
    let hub = Hub::new(store, account, Settings::load(), data, || {
        if !CHANGED.swap(true, Ordering::SeqCst) {
            post(Msg::Changed);
        }
    });
    let bridge =
        hub.engine().listen().inspect_err(|error| hub.notice(format!("Studio's bridge cannot reach Hangar: {error}")));
    let handler: Arc<dyn Handler> = hub.clone();
    let control = ControlServer::start(handler, hub.notifier(), bridge.ok())
        .inspect_err(|error| hub.notice(format!("Agents cannot reach Hangar: {error}")))
        .ok();
    tray::forward_events();
    let tray = Tray::build().inspect_err(|error| eprintln!("Could not show the tray icon: {error}")).ok();
    // What was already waiting or finished notified before; expiring keys notify once at startup.
    let alerts = hub.alerts(SystemTime::now());
    let host = Host {
        hub,
        inbox,
        tray,
        window: None,
        opened: 0,
        sink: Arc::default(),
        control,
        seen: alerts.waiting.iter().map(|w| (w.agent, w.event)).collect(),
        finished: alerts.finished.into_iter().map(|(agent, ..)| agent).collect(),
        expiring: HashSet::new(),
        notified: None,
    };
    HOST.with(|slot| *slot.borrow_mut() = Some(host));
    post(Msg::Show(None));
    post(Msg::Changed);
    platform::run();
}

/// Whether a GitHub token is saved in Credential Manager, for Settings.
fn github_token() -> bool {
    secrets::load_github_token().is_ok_and(|token| token.is_some())
}

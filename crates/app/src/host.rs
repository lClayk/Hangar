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
                    let first = self.hub.waiting().first().map(|w| w.workspace);
                    self.show(first);
                }
                Msg::NotificationClicked => self.show(self.notified),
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
                    self.approvals();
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

    /// Shows the waiting count on the tray, and notifies about a new approval while the window is
    /// closed or behind another, when the Notifications setting allows it.
    fn approvals(&mut self) {
        let waiting = self.hub.waiting();
        let fresh: Vec<_> = waiting.iter().filter(|w| !self.seen.contains(&(w.agent, w.event))).collect();
        let in_front = self.window.as_ref().is_some_and(|(_, child)| platform::in_front(child.id()));
        if let (Some(tray), Some(first)) = (&self.tray, fresh.first())
            && !in_front
            && self.hub.notify_approvals()
        {
            let more = match fresh.len() {
                1 => String::new(),
                count => format!(" (and {} more)", count - 1),
            };
            tray.notify("Approval needed", &format!("{}{more}", first.text));
            self.notified = Some(first.workspace);
        }
        if let Some(tray) = &self.tray {
            tray.set_waiting(waiting.len());
        }
        self.seen = waiting.iter().map(|w| (w.agent, w.event)).collect();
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
    if let Err(error) = hub.engine().listen() {
        eprintln!("Studio's bridge cannot reach Hangar: {error}");
    }
    let handler: Arc<dyn Handler> = hub.clone();
    let control = ControlServer::start(handler, hub.notifier())
        .inspect_err(|error| eprintln!("Agents cannot reach Hangar: {error}"))
        .ok();
    tray::forward_events();
    let tray = Tray::build().inspect_err(|error| eprintln!("Could not show the tray icon: {error}")).ok();
    let seen = hub.waiting().iter().map(|w| (w.agent, w.event)).collect();
    let host = Host { hub, inbox, tray, window: None, opened: 0, sink: Arc::default(), control, seen, notified: None };
    HOST.with(|slot| *slot.borrow_mut() = Some(host));
    post(Msg::Show(None));
    post(Msg::Changed);
    platform::run();
}

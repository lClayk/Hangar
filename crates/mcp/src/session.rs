//! This process's session with whoever owns Studio's bridge port, found when the client
//! initializes (or on the first tool call, if that failed):
//!
//! - The Hangar app, or `hangar-sync serve`: the control file naming the port
//!   (`Client::for_bridge`). Registering says which kind of host it is (`HostKind`).
//! - Nothing, on a machine that uses the Hangar app (its account.json exists): the app, started
//!   in the background from beside this exe (`launch_app`). When that fails, sessions say "Hangar
//!   is not running" instead of taking the app's port.
//! - Nothing else: this process hosts the bridge itself, with a Studio-only target in the working
//!   directory and the control API on the port (`Hosted`), and registers with it like any agent
//!   tool. Other sessions then attach to it.
//!
//! A host that goes away is looked for again on the next call (the app is started again), and a
//! host that no longer knows the session (it restarted) gets a new registration. The session ends
//! when stdin closes.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hangar_control::{
    Call, Client, ClientError, ClientInfo, ControlError, ControlServer, EndSession, HostKind, Register, Registered,
    SessionId,
};
use hangar_server::{Attach, Connection, Event, Host, OutputBatch, Poll, Route, Server, TargetId};

pub struct Session {
    port: u16,
    cwd: PathBuf,
    /// A host to use instead of finding one (tests).
    fixed: Option<Client>,
    state: Mutex<State>,
    /// Set when the host kind changed, so the client hears that the tool list did.
    changed: AtomicBool,
}

struct State {
    info: ClientInfo,
    phase: Phase,
}

enum Phase {
    /// Not registered yet; the last error says why.
    New(Option<String>),
    Live(Box<Live>),
    Ended,
}

struct Live {
    client: Client,
    registered: Registered,
    /// Set while this process hosts the bridge.
    hosted: Option<Hosted>,
    /// The last Output line read, so studio_output shows only newer ones. A new registration
    /// starts over: another host numbers its lines anew.
    output_seen: u64,
}

/// What a call needs from the live session.
type Found = (Client, SessionId, HostKind);

impl Live {
    fn found(&self) -> Found {
        (self.client.clone(), self.registered.session, self.registered.host)
    }
}

impl Session {
    pub fn new(port: u16, cwd: PathBuf) -> Session {
        let info = ClientInfo { name: "unknown".into(), version: String::new() };
        let state = Mutex::new(State { info, phase: Phase::New(None) });
        Session { port, cwd, fixed: None, state, changed: AtomicBool::new(false) }
    }

    /// A session with the host behind `client`, never hosting the bridge itself.
    #[cfg(test)]
    pub fn with_client(client: Client, cwd: PathBuf) -> Session {
        Session { fixed: Some(client), ..Session::new(hangar_server::BRIDGE_PORT, cwd) }
    }

    /// Registers with the host; `resume` names the session a restarted host should carry on.
    fn connect(&self, info: &ClientInfo, resume: Option<SessionId>) -> Result<Live, String> {
        match &self.fixed {
            Some(client) => {
                let register =
                    Register { client: info.clone(), cwd: self.cwd.clone(), pid: std::process::id(), resume };
                let registered = client.call(None, &register).map_err(|error| error.to_string())?;
                Ok(Live { client: client.clone(), registered, hosted: None, output_seen: 0 })
            }
            None => connect(self.port, &self.cwd, info, resume),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Records the MCP client and connects. Failure is kept for the instructions; tools retry.
    pub fn initialize(&self, info: ClientInfo) {
        self.state().info = info;
        let _ = self.live();
    }

    /// The host to call, the session's id with it, and its kind; connecting first if needed.
    fn live(&self) -> Result<Found, String> {
        let mut state = self.state();
        match &state.phase {
            Phase::Live(live) => return Ok(live.found()),
            Phase::Ended => return Err("This session has ended.".into()),
            Phase::New(_) => {}
        }
        match self.connect(&state.info, None) {
            Ok(live) => {
                let found = live.found();
                state.phase = Phase::Live(Box::new(live));
                Ok(found)
            }
            Err(message) => {
                state.phase = Phase::New(Some(message.clone()));
                Err(message)
            }
        }
    }

    /// Connects again after the host answered that it does not know session `stale`, or went away.
    /// Another call may have done it first; then that registration is used.
    fn reconnect(&self, stale: SessionId) -> Result<Found, String> {
        let mut state = self.state();
        let before = match &state.phase {
            Phase::Live(live) if live.registered.session != stale => return Ok(live.found()),
            Phase::Live(live) => live.registered.host,
            _ => return Err("This session has ended.".into()),
        };
        let live = self.connect(&state.info, Some(stale))?;
        let found = live.found();
        if found.2 != before {
            self.changed.store(true, Ordering::Relaxed);
        }
        state.phase = Phase::Live(Box::new(live));
        Ok(found)
    }

    /// Calls the host for this session. A host that restarted no longer knows it: register again
    /// and call once more, which is safe since the host ran nothing for the unknown session. A
    /// host that went away is looked for (or the app started) again the same way.
    pub fn call<C: Call>(&self, call: &C) -> Result<C::Reply, String> {
        let (client, id, _) = self.live()?;
        match client.call(Some(id), call) {
            Err(ClientError::Refused(error)) if error.status == ControlError::UNKNOWN_SESSION => {}
            Err(ClientError::NotRunning) => {}
            reply => return reply.map_err(|error| error.to_string()),
        }
        let (client, id, _) = self.reconnect(id)?;
        client.call(Some(id), call).map_err(|error| error.to_string())
    }

    /// What the host told us at registration, while live.
    pub fn registered(&self) -> Option<Registered> {
        match &self.state().phase {
            Phase::Live(live) => Some(live.registered.clone()),
            _ => None,
        }
    }

    /// The kind of host the session has; the app's until it has one, as that offers every tool.
    pub fn host(&self) -> HostKind {
        self.registered().map_or(HostKind::App, |registered| registered.host)
    }

    /// The last Studio Output line this session read (0 for none).
    pub fn output_seen(&self) -> u64 {
        match &self.state().phase {
            Phase::Live(live) => live.output_seen,
            _ => 0,
        }
    }

    /// Records that the session read Output up to line `seq`.
    pub fn saw_output(&self, seq: u64) {
        if let Phase::Live(live) = &mut self.state().phase {
            live.output_seen = live.output_seen.max(seq);
        }
    }

    /// Whether this process hosts the bridge itself.
    pub fn hosting(&self) -> bool {
        matches!(&self.state().phase, Phase::Live(live) if live.hosted.is_some())
    }

    /// Why connecting failed, while not connected.
    pub fn error(&self) -> Option<String> {
        match &self.state().phase {
            Phase::New(error) => error.clone(),
            _ => None,
        }
    }

    /// Whether the tool list changed since this was last asked.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }

    /// Ends the session once. The app hears of it; other hosts keep nothing per session. A bridge
    /// this process hosts closes with it.
    pub fn end(&self) -> Result<(), String> {
        let mut state = self.state();
        let Phase::Live(live) = std::mem::replace(&mut state.phase, Phase::Ended) else {
            return Ok(());
        };
        if live.registered.host != HostKind::App {
            return Ok(());
        }
        live.client.call(Some(live.registered.session), &EndSession).map_err(|error| error.to_string())
    }
}

/// Finds the bridge port's owner, or hosts the bridge, and registers (see the module docs).
fn connect(port: u16, cwd: &Path, info: &ClientInfo, resume: Option<SessionId>) -> Result<Live, String> {
    let register = Register { client: info.clone(), cwd: cwd.to_path_buf(), pid: std::process::id(), resume };
    if let Some(client) = Client::for_bridge(port) {
        match client.call(None, &register) {
            Ok(registered) => return Ok(Live { client, registered, hosted: None, output_seen: 0 }),
            Err(ClientError::NotRunning) => {} // a control file left by a host that crashed
            Err(error) => return Err(error.to_string()),
        }
    }
    let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
    if data.join("account.json").is_file() {
        let client = Client::locate();
        let registered = match client.call(None, &register) {
            Err(ClientError::NotRunning) => launch_app(&client, &register),
            reply => reply,
        };
        let registered = registered.map_err(|error| error.to_string())?;
        return Ok(Live { client, registered, hosted: None, output_seen: 0 });
    }
    let hosted = Hosted::start(port, cwd, data)?;
    let client = Client::for_bridge(port).ok_or("The bridge this process hosts has no control file")?;
    let registered = client.call(None, &register).map_err(|error| error.to_string())?;
    Ok(Live { client, registered, hosted: Some(hosted), output_seen: 0 })
}

/// How long a Hangar started by `launch_app` may take to answer: it loads the account and starts
/// the places' syncs first.
const LAUNCH_WAIT: Duration = Duration::from_secs(30);

/// Starts the Hangar beside this exe in the background (no window, as at sign-in) and registers
/// with it once its control API answers. `NotRunning` when there is no Hangar here to start, or it
/// did not answer in time.
fn launch_app(client: &Client, register: &Register) -> Result<Registered, ClientError> {
    let app = std::env::current_exe()
        .map_err(|_| ClientError::NotRunning)?
        .with_file_name(format!("Hangar{}", std::env::consts::EXE_SUFFIX));
    let mut command = Command::new(app);
    // Detached, so it outlives this session, and off stdio, which is the MCP channel.
    command.arg("--background").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn().map_err(|_| ClientError::NotRunning)?;
    let deadline = Instant::now() + LAUNCH_WAIT;
    loop {
        match client.call(None, register) {
            Err(ClientError::NotRunning) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            reply => return reply,
        }
    }
}

/// The bridge port served by this process: a Hangar Sync server whose one target is the working
/// directory without a project (Studio tools only), answered over the control API by `Attach`.
struct Hosted {
    server: Arc<Server>,
    control: Option<ControlServer>,
}

/// Every Studio that connects belongs to the one target.
struct McpHost {
    target: TargetId,
}

impl Host for McpHost {
    fn name(&self) -> String {
        format!("Hangar MCP {}", env!("CARGO_PKG_VERSION"))
    }

    fn emit(&self, _: Event) {}

    fn route(&self, _: u64, _: &Poll, _: Option<Connection>) -> Route {
        Route { target: Some(self.target.clone()), ..Route::default() }
    }

    fn route_output(&self, _: &OutputBatch, _: Option<Connection>) -> Option<TargetId> {
        Some(self.target.clone())
    }
}

impl Hosted {
    fn start(port: u16, cwd: &Path, data: PathBuf) -> Result<Hosted, String> {
        let name = cwd.file_name().map_or_else(|| "Studio".into(), |name| name.to_string_lossy().into_owned());
        let target = TargetId::place(&name);
        let server = Server::new(data, McpHost { target: target.clone() });
        server.listen(port).map_err(|error| {
            format!("Port {port} is taken by another program ({error}). Give Hangar MCP another with --port.")
        })?;
        server.add_target(&target, cwd, None);
        let attach = Arc::new(Attach::new(Arc::clone(&server), target));
        let control = ControlServer::start_for_bridge(attach, port)
            .map_err(|error| format!("Could not start the control API: {error}"))?;
        // Forgets Studios that went quiet, as hangar-sync serve does, until the server shuts down.
        server.keep_pruning();
        Ok(Hosted { server, control: Some(control) })
    }
}

impl Drop for Hosted {
    /// Removes the control file, so no one finds a bridge that is gone, and frees the port.
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            control.close();
        }
        self.server.shutdown();
    }
}

//! This process's session with whoever owns Studio's bridge port, found when the client
//! initializes (or on the first tool call, if that failed):
//!
//! - The Hangar app while it runs, on a machine that uses it (its account.json exists), even when
//!   another host holds the bridge port: it has every tool.
//! - Else `hangar-sync serve`, or the app: the control file naming the port (`Client::for_bridge`).
//!   Registering says which kind of host it is (`HostKind`).
//! - Nothing, on a machine that uses the Hangar app: the app, started in the background from beside
//!   this exe (`launch_app`), unless the user quit it (`quit_path`). Initializing never waits for
//!   it to start, so a client's startup limit never cuts the session off: the first tool call does,
//!   and brings the guidance the instructions lacked (`take_briefing`). When starting fails,
//!   sessions say "Hangar is not running" instead of taking the app's port.
//! - Nothing else: this process hosts the bridge itself, with a Studio-only target in the working
//!   directory and the control API on the port (`Hosted`), and registers with it like any agent
//!   tool. Other sessions then attach to it.
//!
//! A host that goes away is looked for again on the next call (the app is started again), and a
//! host that no longer knows the session (it restarted) gets a new registration. While the user
//! has quit the app, `wait_for_host` lets an agent wait for it to come back. The session ends
//! when stdin closes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hangar_control::{
    Call, Client, ClientError, ClientInfo, ControlError, ControlServer, EndSession, HostKind, ListStudios, Register,
    Registered, SessionId, StudioServer, quit_path,
};
use hangar_server::{Attach, Connection, Event, Host, OutputBatch, Poll, Route, Server, TargetId};

/// Where a file `Session::file` refused must be, after the argument's name.
pub const OUTSIDE: &str =
    "must be inside your working directory, the game folder you named, or the system's temp folder";

pub struct Session {
    port: u16,
    cwd: PathBuf,
    /// A host to use instead of finding one (tests).
    fixed: Option<Client>,
    state: Mutex<State>,
    /// Set when the host kind changed, so the client hears that the tool list did.
    changed: AtomicBool,
    /// Set once the client listed the tools (see `list_tools`).
    listed: AtomicBool,
    /// Set once the client has the game's guidance (see `take_briefing`).
    briefed: AtomicBool,
    /// The owners holding a lane of their own (see `owners`).
    owners: Mutex<BTreeSet<String>>,
    /// How many tool calls run on this connection (see `begin`).
    running: Mutex<usize>,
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
    /// The size of each playtest client's last render, by the player asked for ("" for the first),
    /// which input positions are in (see `studio::input`).
    views: BTreeMap<String, (u32, u32)>,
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
        let (changed, briefed, owners) = (AtomicBool::new(false), AtomicBool::new(false), Mutex::default());
        let listed = AtomicBool::new(false);
        Session { port, cwd, fixed: None, state, changed, listed, briefed, owners, running: Mutex::new(0) }
    }

    /// The owners holding a lane of their own on this connection, as `tools::run` notes their lane
    /// open and close.
    pub fn owners(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.owners.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session with the host behind `client`, never hosting the bridge itself.
    #[cfg(test)]
    pub fn with_client(client: Client, cwd: PathBuf) -> Session {
        Session { fixed: Some(client), ..Session::new(hangar_server::BRIDGE_PORT, cwd) }
    }

    /// Registers with the host; `resume` names the session a restarted host should carry on, and
    /// `game` the game it works in from outside every game folder (`Register::game`).
    /// `wait`: a Hangar app this starts is waited for; else it starts in the background.
    fn connect(
        &self,
        info: &ClientInfo,
        resume: Option<SessionId>,
        game: Option<String>,
        wait: bool,
    ) -> Result<Live, String> {
        let register = Register { client: info.clone(), cwd: self.cwd.clone(), pid: std::process::id(), resume, game };
        match &self.fixed {
            Some(client) => registered(client.clone(), client.call(None, &register)),
            None => connect(self.port, &register, wait),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Where the agent works, which a relative file a tool takes starts from: its working directory,
    /// or the folder of the game it works in from outside every game folder (`Registered::folder`),
    /// since it works there as if from that folder.
    pub fn folder(&self) -> PathBuf {
        self.with_registered(|registered| registered.folder.clone()).flatten().unwrap_or_else(|| self.cwd.clone())
    }

    /// A file the agent names for a tool to read or write itself (a model, a profile): relative to
    /// `folder`, and inside it, the working directory the client started in, or the system's temp
    /// folder, where agents keep scratch files. None anywhere else (`OUTSIDE` says so).
    pub fn file(&self, file: &str) -> Option<PathBuf> {
        let folder = self.folder();
        let path = folder.join(file);
        let mut roots = vec![folder, self.cwd.clone(), std::env::temp_dir()];
        // The system's temp folder on macOS is $TMPDIR, under /var/folders, but agents keep scratch
        // files in /tmp there as on Linux.
        if cfg!(unix) {
            roots.extend(["/tmp", "/private/tmp"].map(PathBuf::from));
        }
        roots.iter().find_map(|root| hangar_sync::inside(root, &path))
    }

    /// Records the MCP client and connects, without waiting for a Hangar app it has to start.
    /// Failure is kept for the instructions; tools retry.
    pub fn initialize(&self, info: ClientInfo) {
        self.state().info = info;
        let _ = self.live_with(false);
    }

    /// Whether the client should get the game's guidance now: once, as soon as the session is
    /// registered. The instructions carry it when it registered at initialize; else the first tool
    /// reply after it registers.
    pub fn take_briefing(&self) -> bool {
        self.with_registered(|_| ()).is_some() && !self.briefed.swap(true, Ordering::Relaxed)
    }

    /// The host to call, the session's id with it, and its kind; connecting first if needed.
    fn live(&self) -> Result<Found, String> {
        self.live_with(true)
    }

    /// `live`; `wait` as for `connect`.
    fn live_with(&self, wait: bool) -> Result<Found, String> {
        let mut state = self.state();
        match &state.phase {
            Phase::Live(live) => return Ok(live.found()),
            Phase::Ended => return Err("This session has ended.".into()),
            Phase::New(_) => {}
        }
        match self.connect(&state.info, None, None, wait) {
            Ok(live) => {
                let found = live.found();
                // Tools listed before it connected were the app's (see `host`); another host has fewer,
                // another Studio MCP server (`studio_server`) has other Studio tools, and the user's
                // full-screen recordings add an option to render.
                let registered = &live.registered;
                let other =
                    found.2 != HostKind::App || registered.studio_tools.is_some() || registered.fullscreen_recordings;
                if other && self.listed.load(Ordering::Relaxed) {
                    self.changed.store(true, Ordering::Relaxed);
                }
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
    /// Another call may have done it first; then that registration is used. A session that moved
    /// into a game (a game came to hold its folder), or from outside every game into a game's
    /// Studio or out of it, or into the only game, gets that game's guidance with its next reply.
    /// A game it named, it names again.
    fn reconnect(&self, stale: SessionId) -> Result<Found, String> {
        let mut state = self.state();
        let (before, fullscreen, no_game, game, named) = match &state.phase {
            Phase::Live(live) if live.registered.session != stale => return Ok(live.found()),
            Phase::Live(live) => {
                let r = &live.registered;
                let named = r.folder.as_ref().map(|_| r.workspace.clone());
                (r.host, r.fullscreen_recordings, r.no_game, r.workspace.clone(), named)
            }
            _ => return Err("This session has ended.".into()),
        };
        let live = self.connect(&state.info, Some(stale), named, true)?;
        let found = live.found();
        if found.2 != before || live.registered.fullscreen_recordings != fullscreen {
            self.changed.store(true, Ordering::Relaxed);
        }
        if live.registered.no_game != no_game || live.registered.workspace != game {
            self.briefed.store(false, Ordering::Relaxed);
        }
        state.phase = Phase::Live(Box::new(live));
        Ok(found)
    }

    /// Starts a tool call, first working in `game` when it names one (see `name_game`). Answers what
    /// to hold while the call runs, and the line `name_game` answered. A connection works in one game
    /// at a time and runs its calls at once, so naming another game is refused while any other call
    /// runs, and the switch happens under the lock that counts calls, so none starts during it: each
    /// call keeps the game it started in until it ends.
    pub fn begin(&self, game: Option<&str>) -> Result<(Running<'_>, Option<String>), String> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let named = match game {
            Some(game) => self.name_game(game, *running)?,
            None => None,
        };
        *running += 1;
        Ok((Running(self), named))
    }

    /// Works in `game` from outside every game folder, as if from its folder (`Register::game`):
    /// registers again naming it, unless the session works in it already. Refused while `others`
    /// calls run (see `begin`). Answers a line saying so when it switched; a refusal, such as from a
    /// game folder, leaves the session as it was.
    fn name_game(&self, game: &str, others: usize) -> Result<Option<String>, String> {
        let game = game.trim();
        if self.live()?.2 != HostKind::App {
            return Err("game needs the Hangar app; this session's host serves one project.".into());
        }
        let mut state = self.state();
        let Phase::Live(live) = &state.phase else { return Err("This session has ended.".into()) };
        let r = &live.registered;
        if !r.no_game && r.workspace.eq_ignore_ascii_case(game) {
            return Ok(None);
        }
        if others > 0 {
            return Err(format!(
                "Another call on this connection is still running, and a connection works in one game at a time: \
                 name {game} once it ends."
            ));
        }
        let live = self.connect(&state.info, Some(r.session), Some(game.to_string()), true)?;
        let (name, folder) = (live.registered.workspace.clone(), live.registered.folder.clone());
        state.phase = Phase::Live(Box::new(live));
        self.briefed.store(false, Ordering::Relaxed);
        // Its folder changed, and with it whether check runs there (`tools::can_check`).
        self.changed.store(true, Ordering::Relaxed);
        Ok(Some(match folder {
            Some(folder) => format!("You work in {name} now: edit its files in {}.", folder.display()),
            None => format!("You work in {name} now."),
        }))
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

    /// Waits up to `limit` for the host to answer, looking about once a second, so an agent carries
    /// on by itself once the user opens Hangar again. Like any call it never starts an app the
    /// user quit, and starts one that is simply not running. Ends early once `cancelled`.
    pub fn wait_for_host(&self, limit: Duration, cancelled: impl Fn() -> bool) -> Result<String, String> {
        let deadline = Instant::now() + limit;
        loop {
            // Any answer means the host is up, even one refusing the call (a host without it).
            let error = match self.live() {
                Ok((client, id, _)) => match client.call(Some(id), &ListStudios) {
                    Err(ClientError::NotRunning) => self.reconnect(id).err(),
                    Err(ClientError::Refused(error)) if error.status == ControlError::UNKNOWN_SESSION => {
                        self.reconnect(id).err()
                    }
                    Err(ClientError::Unreachable(error)) => Some(error),
                    Err(ClientError::TimedOut(_)) => Some("Hangar is running but not answering.".into()),
                    Ok(_) | Err(ClientError::Refused(_)) => None,
                },
                Err(error) => Some(error),
            };
            let Some(error) = error else { return Ok("Hangar is running; its tools work.".into()) };
            if Instant::now() >= deadline || cancelled() {
                return Err(format!("Not back yet: {error} Call wait again to keep waiting."));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// What the host told us at registration, while live.
    pub fn registered(&self) -> Option<Registered> {
        self.with_registered(Registered::clone)
    }

    /// `read` of what the host told us at registration, while live, without copying all of it.
    pub fn with_registered<R>(&self, read: impl FnOnce(&Registered) -> R) -> Option<R> {
        match &self.state().phase {
            Phase::Live(live) => Some(read(&live.registered)),
            _ => None,
        }
    }

    /// The Studio MCP server the user picked in place of Hangar's Studio tools (see `proxy`), while live.
    pub fn studio_server(&self) -> Option<StudioServer> {
        self.with_registered(|registered| registered.studio_tools.clone()).flatten()
    }

    /// The kind of host the session has; the app's until it has one, as that offers every tool.
    pub fn host(&self) -> HostKind {
        self.with_registered(|registered| registered.host).unwrap_or(HostKind::App)
    }

    /// Whether `render` lists `fullscreen`: the user allowed full-screen recordings when the
    /// session registered.
    pub fn fullscreen_recordings(&self) -> bool {
        self.with_registered(|registered| registered.fullscreen_recordings).unwrap_or(false)
    }

    /// `host`, for the tools a client lists: once the session connects to a host with fewer, the
    /// client hears that the list changed.
    pub fn list_tools(&self) -> HostKind {
        self.listed.store(true, Ordering::Relaxed);
        self.host()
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

    /// Records the size of a render of `player`'s client ("" for the first).
    pub fn saw_view(&self, player: &str, size: (u32, u32)) {
        if let Phase::Live(live) = &mut self.state().phase {
            live.views.insert(player.to_string(), size);
        }
    }

    /// The size of the last render of `player`'s client ("" for the first), if any.
    pub fn view(&self, player: &str) -> Option<(u32, u32)> {
        match &self.state().phase {
            Phase::Live(live) => live.views.get(player).copied(),
            _ => None,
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

/// A tool call running on a session, from `Session::begin` until this drops.
pub struct Running<'a>(&'a Session);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        *self.0.running.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
    }
}

/// Finds the bridge port's owner, or hosts the bridge, and registers (see the module docs). A
/// Hangar app this has to start is waited for when `wait`; else it starts in the background.
fn connect(port: u16, register: &Register, wait: bool) -> Result<Live, String> {
    let cwd = &register.cwd;
    let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
    let app = data.join("account.json").is_file();
    if app {
        let client = Client::locate();
        match client.call(None, register) {
            Err(ClientError::NotRunning) => {}
            reply => return registered(client, reply),
        }
    }
    if let Some(client) = Client::for_bridge(port) {
        match client.call(None, register) {
            Err(ClientError::NotRunning) => {} // a control file left by a host that crashed
            reply => return registered(client, reply),
        }
    }
    if app {
        if quit_path().is_some_and(|quit| quit.is_file()) {
            let quit = "The user quit Hangar. Ask them to open it; wait without approval waits until it is back.";
            return Err(quit.into());
        }
        let client = Client::locate();
        if !wait {
            start_app().map_err(|error| error.to_string())?;
            return Err("Hangar is starting in the background; wait waits until its tools work.".into());
        }
        let reply = launch_app(&client, register);
        return registered(client, reply);
    }
    let hosted = match Hosted::start(port, cwd, data) {
        Ok(hosted) => hosted,
        // Another session may have just taken the port and not yet written its control file.
        Err(error) => return join_new_host(port, register).unwrap_or(Err(error)),
    };
    let client = Client::for_bridge(port).ok_or("The bridge this process hosts has no control file")?;
    let reply = client.call(None, register);
    registered(client, reply).map(|live| Live { hosted: Some(hosted), ..live })
}

/// The live session `client`'s answer to `Register` makes.
fn registered(client: Client, reply: Result<Registered, ClientError>) -> Result<Live, String> {
    let registered = reply.map_err(|error| error.to_string())?;
    Ok(Live { client, registered, hosted: None, output_seen: 0, views: BTreeMap::new() })
}

/// How long a session that could not take the port looks for the host that just took it.
const JOIN_WAIT: Duration = Duration::from_secs(3);

/// Registers with the process that took `port` a moment ago, once its control file is there: two
/// sessions starting at once both find no host, and one of them binds first. None when no host
/// turns up within JOIN_WAIT, so the port is someone else's.
fn join_new_host(port: u16, register: &Register) -> Option<Result<Live, String>> {
    let deadline = Instant::now() + JOIN_WAIT;
    loop {
        if let Some(client) = Client::for_bridge(port) {
            match client.call(None, register) {
                Err(ClientError::NotRunning) => {}
                reply => return Some(registered(client, reply)),
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// How long a Hangar started by `launch_app` may take to answer: it loads the account and starts
/// the places' syncs first.
const LAUNCH_WAIT: Duration = Duration::from_secs(30);

/// Starts the Hangar beside this exe in the background (as `start_app` does) and registers with it
/// once its control API answers. `NotRunning` when there is no Hangar here to start, or it did not
/// answer in time.
fn launch_app(client: &Client, register: &Register) -> Result<Registered, ClientError> {
    start_app()?;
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

/// Starts the Hangar beside this exe in the background, with no window, as at sign-in. `NotRunning`
/// when there is no Hangar here to start. A second one started meanwhile leaves the first.
fn start_app() -> Result<(), ClientError> {
    let exe = std::env::current_exe().map_err(|_| ClientError::NotRunning)?;
    let app = exe.with_file_name(format!("Hangar{}", std::env::consts::EXE_SUFFIX));
    let mut command = Command::new(app);
    // Detached, so it outlives this session, and off stdio, which is the MCP channel. It runs in
    // its own folder, never the agent's, which Windows would then refuse to delete.
    command.arg("--background").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(folder) = exe.parent() {
        command.current_dir(folder);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        keep_stdio();
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn().map(drop).map_err(|_| ClientError::NotRunning)
}

/// Keeps this process's standard handles, the MCP client's pipes, out of the processes it starts.
/// Windows hands every inheritable handle to a child, so the app would hold the client's pipes
/// for its whole life, and the client would never see this process end.
#[cfg(windows)]
fn keep_stdio() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn SetHandleInformation(handle: isize, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE and STD_ERROR_HANDLE: -10, -11 and -12 as DWORDs.
    for which in [-10i32, -11, -12] {
        // SAFETY: plain Win32 calls on this process's own standard handles; a missing one is skipped.
        unsafe {
            let handle = GetStdHandle(which as u32);
            if handle != 0 && handle != -1 {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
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

    fn route_output(&self, _: &OutputBatch, _: Option<Connection>) -> Route {
        Route { target: Some(self.target.clone()), ..Route::default() }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_file_is_in_the_working_directory_or_the_temp_folder() {
        // An absolute folder on any system: "C:/MyGame" is a relative path on macOS and Linux.
        let root = if cfg!(windows) { "C:/" } else { "/" };
        let session = Session::new(0, Path::new(root).join("MyGame"));
        assert_eq!(session.file("out/profile.json"), Some(Path::new(root).join("MyGame/out/profile.json")));
        let scratch = std::env::temp_dir().join("agent").join("profile.json");
        assert_eq!(session.file(&scratch.to_string_lossy()), Some(scratch));
        assert_eq!(session.file("../Elsewhere/profile.json"), None);
        assert_eq!(session.file(&format!("{root}Elsewhere/profile.json")), None);
        if cfg!(unix) {
            assert_eq!(session.file("/tmp/agent/model.rbxm"), Some(PathBuf::from("/tmp/agent/model.rbxm")));
            assert_eq!(session.file("/private/tmp/model.rbxm"), Some(PathBuf::from("/private/tmp/model.rbxm")));
        }
    }
}

//! This process's agent session with the host. It registers at MCP initialize, or on the first tool
//! call when Hangar was closed then, registers again when the host no longer knows it (Hangar
//! restarted), and ends with the end tool or when stdin closes. An outside Studio MCP the game
//! uses starts on a thread of its own (`rpc` runs `start_outside`), so initialize never waits on it.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use hangar_control::{
    Call, Client, ClientError, ClientInfo, ControlError, EndReason, EndSession, ProxyCall, Register, Registered,
    SessionId, StudioMcp,
};
use serde_json::Value;

use crate::proxy::Proxy;

/// Starts the outside Studio MCP; tests swap in a fake.
pub type Spawn = fn(&StudioMcp) -> io::Result<Proxy>;

pub struct Session {
    client: Client,
    cwd: PathBuf,
    spawn: Spawn,
    state: Mutex<State>,
    /// Wakes tool calls waiting for the outside Studio MCP to finish starting.
    started: Condvar,
}

struct State {
    info: ClientInfo,
    phase: Phase,
}

enum Phase {
    /// Not registered yet; the last error says why.
    New(Option<String>),
    Live(Live),
    Ended,
}

struct Live {
    registered: Registered,
    outside: Outside,
}

/// The game's outside Studio MCP, as far as it has come.
enum Outside {
    /// The game uses Hangar's own Studio tools.
    None,
    /// Named at registration, not started yet (see `Session::take_outside`).
    Named(StudioMcp),
    Starting,
    Ready(Arc<Proxy>),
    /// It would not start; its tools stay away.
    Failed,
}

impl Session {
    pub fn new(client: Client, cwd: PathBuf, spawn: Spawn) -> Session {
        let info = ClientInfo { name: "unknown".into(), version: String::new() };
        let state = Mutex::new(State { info, phase: Phase::New(None) });
        Session { client, cwd, spawn, state, started: Condvar::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the MCP client and registers. Failure is kept for the instructions; tools retry.
    pub fn initialize(&self, info: ClientInfo) {
        self.state().info = info;
        let _ = self.id();
    }

    fn register(&self, state: &State) -> Result<Registered, String> {
        let call = Register { client: state.info.clone(), cwd: self.cwd.clone(), pid: std::process::id() };
        self.client.call(None, &call).map_err(|error| error.to_string())
    }

    /// The session's id, registering first if needed.
    pub fn id(&self) -> Result<SessionId, String> {
        let mut state = self.state();
        match &state.phase {
            Phase::Live(live) => return Ok(live.registered.session),
            Phase::Ended => return Err("This session has ended.".into()),
            Phase::New(_) => {}
        }
        match self.register(&state) {
            Ok(registered) => {
                let id = registered.session;
                let outside = registered.studio_mcp.clone().map_or(Outside::None, Outside::Named);
                state.phase = Phase::Live(Live { registered, outside });
                Ok(id)
            }
            Err(message) => {
                state.phase = Phase::New(Some(message.clone()));
                Err(message)
            }
        }
    }

    /// Registers again after the host answered that it does not know session `stale`, keeping the
    /// outside Studio MCP. Another call may have done it first; then that id is used.
    fn reregister(&self, stale: SessionId) -> Result<SessionId, String> {
        let mut state = self.state();
        match &state.phase {
            Phase::Live(live) if live.registered.session != stale => return Ok(live.registered.session),
            Phase::Live(_) => {}
            _ => return Err("This session has ended.".into()),
        }
        let registered = self.register(&state)?;
        let id = registered.session;
        if let Phase::Live(live) = &mut state.phase {
            live.registered = registered;
        }
        Ok(id)
    }

    /// Calls the host for this session. A host that restarted no longer knows it: register again
    /// and call once more, which is safe since the host ran nothing for the unknown session.
    pub fn call<C: Call>(&self, call: &C) -> Result<C::Reply, String> {
        let id = self.id()?;
        match self.client.call(Some(id), call) {
            Err(ClientError::Refused(error)) if error.status == ControlError::UNKNOWN_SESSION => {
                let id = self.reregister(id)?;
                self.client.call(Some(id), call).map_err(|error| error.to_string())
            }
            reply => reply.map_err(|error| error.to_string()),
        }
    }

    /// What the host told us at registration, while live.
    pub fn registered(&self) -> Option<Registered> {
        match &self.state().phase {
            Phase::Live(live) => Some(live.registered.clone()),
            _ => None,
        }
    }

    /// Why registering failed, while not registered.
    pub fn error(&self) -> Option<String> {
        match &self.state().phase {
            Phase::New(error) => error.clone(),
            _ => None,
        }
    }

    /// The outside Studio MCP to start, handed out once: its caller runs `start_outside` with it.
    pub fn take_outside(&self) -> Option<StudioMcp> {
        let mut state = self.state();
        let Phase::Live(live) = &mut state.phase else { return None };
        let Outside::Named(mcp) = &live.outside else { return None };
        let mcp = mcp.clone();
        live.outside = Outside::Starting;
        Some(mcp)
    }

    /// Starts the outside Studio MCP. Answers whether its tools are now offered; a session that
    /// ended meanwhile stops it again.
    pub fn start_outside(&self, mcp: &StudioMcp) -> bool {
        let started = (self.spawn)(mcp)
            .inspect_err(|error| {
                // MCP clients keep stderr in their logs.
                eprintln!("Could not start the outside Studio MCP {}: {error}", mcp.name);
            })
            .ok();
        let mut state = self.state();
        let ready = match &mut state.phase {
            Phase::Live(live) => {
                live.outside = started.map_or(Outside::Failed, |proxy| Outside::Ready(Arc::new(proxy)));
                matches!(live.outside, Outside::Ready(_))
            }
            _ => false,
        };
        self.started.notify_all();
        ready
    }

    /// Whether the game takes its Studio tools from an outside MCP, started or not.
    pub fn outside_studio(&self) -> bool {
        self.registered().is_some_and(|r| r.studio_mcp.is_some())
    }

    /// The outside Studio MCP once started, without waiting.
    pub fn proxy(&self) -> Option<Arc<Proxy>> {
        match &self.state().phase {
            Phase::Live(Live { outside: Outside::Ready(proxy), .. }) => Some(proxy.clone()),
            _ => None,
        }
    }

    /// The outside Studio MCP, waiting while it starts, for a tool call that may be one of its.
    pub fn proxy_for_call(&self) -> Option<Arc<Proxy>> {
        let mut state = self.state();
        loop {
            match &state.phase {
                Phase::Live(Live { outside: Outside::Starting, .. }) => {
                    state = self.started.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
                Phase::Live(Live { outside: Outside::Ready(proxy), .. }) => return Some(proxy.clone()),
                _ => return None,
            }
        }
    }

    /// Reports a call to the outside Studio MCP, then forwards it unless the host refused.
    pub fn forward(&self, proxy: &Proxy, tool: &str, arguments: Value) -> Result<Value, String> {
        self.call(&ProxyCall { tool: tool.into(), arguments: arguments.clone() })?;
        proxy.call(tool, arguments)
    }

    /// Ends the session once and stops the outside Studio MCP. Nothing to end before registering.
    pub fn end(&self, reason: EndReason, summary: Option<String>) -> Result<(), String> {
        let mut state = self.state();
        let Phase::Live(live) = std::mem::replace(&mut state.phase, Phase::Ended) else {
            return Ok(());
        };
        self.started.notify_all();
        let call = EndSession { reason, summary };
        self.client.call(Some(live.registered.session), &call).map_err(|error| error.to_string())
    }
}

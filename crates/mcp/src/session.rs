//! This process's agent session with the host. It registers at MCP initialize, or on the first tool
//! call when Hangar was closed then, and ends with the end tool or when stdin closes.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hangar_control::{
    Call, Client, ClientInfo, EndReason, EndSession, ProxyCall, Register, Registered, SessionId, StudioMcp,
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
    proxy: Option<Arc<Proxy>>,
}

impl Session {
    pub fn new(client: Client, cwd: PathBuf, spawn: Spawn) -> Session {
        let info = ClientInfo { name: "unknown".into(), version: String::new() };
        Session { client, cwd, spawn, state: Mutex::new(State { info, phase: Phase::New(None) }) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the MCP client and registers. Failure is kept for the instructions; tools retry.
    pub fn initialize(&self, info: ClientInfo) {
        self.state().info = info;
        let _ = self.id();
    }

    /// The session's id, registering first if needed.
    pub fn id(&self) -> Result<SessionId, String> {
        let mut state = self.state();
        match &state.phase {
            Phase::Live(live) => return Ok(live.registered.session),
            Phase::Ended => return Err("This session has ended.".into()),
            Phase::New(_) => {}
        }
        let call = Register { client: state.info.clone(), cwd: self.cwd.clone(), pid: std::process::id() };
        match self.client.call(None, &call) {
            Ok(registered) => {
                let proxy = registered.studio_mcp.as_ref().and_then(|mcp| match (self.spawn)(mcp) {
                    Ok(proxy) => Some(Arc::new(proxy)),
                    Err(error) => {
                        // MCP clients keep stderr in their logs.
                        eprintln!("Could not start the outside Studio MCP {}: {error}", mcp.name);
                        None
                    }
                });
                let id = registered.session;
                state.phase = Phase::Live(Live { registered, proxy });
                Ok(id)
            }
            Err(error) => {
                let message = error.to_string();
                state.phase = Phase::New(Some(message.clone()));
                Err(message)
            }
        }
    }

    /// Calls the host for this session.
    pub fn call<C: Call>(&self, call: &C) -> Result<C::Reply, String> {
        let id = self.id()?;
        self.client.call(Some(id), call).map_err(|error| error.to_string())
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

    pub fn proxy(&self) -> Option<Arc<Proxy>> {
        match &self.state().phase {
            Phase::Live(live) => live.proxy.clone(),
            _ => None,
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
        let call = EndSession { reason, summary };
        self.client.call(Some(live.registered.session), &call).map_err(|error| error.to_string())
    }
}

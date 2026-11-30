//! The control API between Hangar's host and HangarMCP, the stdio MCP server each agent session runs.
//!
//! The host owns every decision. It implements [`Handler`] and starts a [`ControlServer`] at launch:
//! a token-protected HTTP server on a random 127.0.0.1 port that writes `{port, token, pid}` to
//! `control.json` in the data dir ([`control_path`]). It calls [`Notifier::notify`] whenever the user
//! decides an approval or a session ends, so held approval waits look again, and
//! [`ControlServer::close`] on exit.
//!
//! HangarMCP uses a [`Client`]: it reads `control.json` on each call and sends typed calls
//! ([`protocol`]), each answered with its `Call::Reply`. Nothing secret flows toward the agent: keys
//! stay in the host, which runs keyed actions itself and replies with their results.

mod client;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod protocol;
mod server;

pub use client::{Client, ClientError};
pub use hangar_core::data_dir;
pub use protocol::*;
pub use server::{ControlServer, MAX_BODY, Notifier, WAIT};

use std::path::PathBuf;

/// The running host's `control.json`.
pub fn control_path() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("control.json"))
}

/// A call the host understood but refused; `status` is the HTTP status it is sent with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlError {
    pub message: String,
    pub status: u16,
}

impl ControlError {
    /// The status for a session the host does not know, as after it restarted: HangarMCP
    /// registers again. Ended sessions get 410 instead and stay ended.
    pub const UNKNOWN_SESSION: u16 = 440;

    pub fn new(message: impl Into<String>, status: u16) -> Self {
        ControlError { message: message.into(), status }
    }

    /// 400 Bad Request.
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(message, 400)
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ControlError {}

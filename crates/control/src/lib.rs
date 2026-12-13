//! The control API between a host and the agent tools that attach to it: the Hangar app and
//! HangarMCP, or hangar-sync serve and any process driving its Studios (see docs/sync.md, Attach).
//!
//! The host owns every decision. It implements [`Handler`] and starts a [`ControlServer`] at launch:
//! a token-protected HTTP server on a random 127.0.0.1 port that writes `{port, token, pid, bridge}`
//! to its control file in the data dir: `control.json` for the app ([`control_path`]),
//! `control-<bridge port>.json` for hangar-sync serve ([`bridge_control_path`]). `bridge` is the
//! Studio bridge port the host owns, so [`Client::for_bridge`] finds whoever owns a port. The app
//! calls [`Notifier::notify`] whenever the user decides an approval or a session ends, so held
//! approval waits look again, and every host calls [`ControlServer::close`] on exit.
//!
//! Agent tools use a [`Client`]: it reads the control file on each call and sends typed calls
//! ([`protocol`]), each answered with its `Call::Reply`. Nothing secret flows toward the agent: keys
//! stay in the host, which runs keyed actions itself and replies with their results.

mod client;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod http;
pub mod protocol;
mod server;

pub use client::{Client, ClientError};
pub use hangar_core::data_dir;
pub use protocol::*;
pub use server::{ControlServer, MAX_BODY, MAX_MODEL, Notifier, WAIT};

use std::path::PathBuf;

/// The running Hangar app's `control.json`.
pub fn control_path() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("control.json"))
}

/// The control file of a host other than the app (hangar-sync serve) that owns Studio's bridge
/// port `port`.
pub fn bridge_control_path(port: u16) -> Option<PathBuf> {
    data_dir().map(|dir| dir.join(format!("control-{port}.json")))
}

/// There from when the user quits the Hangar app (the tray's Quit, or `--quit`) until it starts
/// again, so HangarMCP asks for the app instead of starting it behind the user's back.
pub fn quit_path() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("quit"))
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

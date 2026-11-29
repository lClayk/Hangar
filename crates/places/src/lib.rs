//! Hangar's places engine, ported from Rojo Manager and cut down to Hangar's model: Rojo servers for
//! places and lanes, lanes as git worktrees, the Studio windows Hangar opens for them (shown or
//! hidden, muted while hidden, closed when idle), and Hangar's bridge plugin in Studio, which runs
//! Luau, starts and stops playtests, and streams Studio's Output. No UI.
//!
//! # Model
//!
//! A *target* ([`TargetId`]) is a place, or a lane of one. Each target has a Rojo project folder,
//! at most one Rojo server on a port of its own, and at most one Studio. A place opens its published
//! place in Studio, or a place file built from its folder when it has none; a lane always opens a
//! place file built from its worktree, so each lane gets a Studio of its own. A Studio belongs to the
//! target whose place its bridge reports.
//!
//! # API
//!
//! ```text
//! let engine = Engine::new(hangar_places::data_dir(), |event| { /* Event::Changed / Log / Output / Notice */ });
//! engine.listen()?;                                    // serve the bridges on BRIDGE_PORT (34881)
//! engine.set_mute_hidden(true);                         // on by default
//!
//! // Targets
//! engine.add_place("Lobby", folder, Some((place_id, universe_id)))?;  // or None: build a place file
//! engine.create_lane("Lobby", "fix-door")?;            // worktree on branch hangar/fix-door; reused if there
//! engine.lane_diff("Lobby", "fix-door")?;              // DiffStats { files, added, removed }
//! engine.remove_lane("Lobby", "fix-door", force)?;     // stops it, removes the worktree, keeps the branch
//! engine.remove_place("Lobby")?;                       // after its lanes
//! engine.targets(); engine.status(&id); engine.logs(&id);
//!
//! // Rojo servers (blocking: call off the UI thread)
//! engine.serve(&id)?;                                  // -> port, once Rojo answers
//! engine.stop(&id);
//!
//! // Studio (blocking)
//! engine.open_studio(&id, hidden)?;                    // serves first; waits for the bridge and Rojo
//! engine.set_hidden(&id, hidden)?;
//! engine.close_studio(&id)?;                           // only a Studio Hangar opened
//! engine.set_idle_close(&id, Some(minutes))?;          // None turns it off
//! engine.answer_sync(&id, accept)?;                    // when Status::confirming
//!
//! // Studio tools, through the bridge (blocking)
//! engine.run_luau(&id, code)?;                         // -> {"success", "returnValue", "output"}
//! engine.start_playtest(&id, Playtest::Play)?;         // or Playtest::Run
//! engine.stop_playtest(&id)?;
//! engine.output(&id, since, Level::Warning, 100)?;     // OutputPage { lines, next }; also Event::Output
//!
//! // The bridge plugin
//! install::install_bridge(&install::default_plugins_dir(), &data_dir)?;
//! install::installed_bridge(&plugins_dir, &data_dir);  // Some(BridgeBuild) once installed
//!
//! engine.shutdown();                                   // stops every server; Studios stay open
//! ```
//!
//! Events are emitted from engine threads, never while the engine holds a lock, so a handler may call
//! back into the engine. Errors are plain messages written for people.
//!
//! # Safety on a shared machine
//!
//! Every Rojo server runs in a kill-on-close job, so stopping it, or Hangar ending in any way, ends
//! the real rojo.exe behind Rokit's shim too. Hangar only closes Studio processes it launched, checked
//! to still be Studio, and never ends a process by name. Studios Hangar opened are recorded in
//! studios.json in the data folder, so a restarted Hangar can still close them.

mod bridge;
mod engine;
pub mod install;
pub mod lanes;
mod link;
mod procs;
mod studio_process;
#[cfg(windows)]
mod studio_sound;

use std::path::PathBuf;

pub use bridge::{BRIDGE_PORT, Context, Level};
pub use engine::{
    Engine, Event, FIRST_PORT, LogLine, MAX_IDLE_CLOSE, OutputLine, OutputPage, Playtest, ServerState, Status,
    StudioPlace, StudioState, TargetId,
};
pub use lanes::DiffStats;

/// Hangar's data folder: `HANGAR_DATA_DIR` when set, else %LOCALAPPDATA%\Hangar.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("HANGAR_DATA_DIR").filter(|dir| !dir.is_empty()) {
        let dir = PathBuf::from(dir);
        return std::path::absolute(&dir).unwrap_or(dir);
    }
    let home = std::env::home_dir().unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA").map_or_else(|| home.join("AppData").join("Local"), PathBuf::from);
    local.join("Hangar")
}

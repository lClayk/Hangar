//! Hangar's places engine: sync for places and lanes, and the Studio windows Hangar opens for them
//! (shown or hidden, muted while hidden on Windows, closed when idle). Hangar Sync itself, the bridge port and
//! the bridge plugin are `hangar_server`'s, shared with the standalone hangar-sync CLI. No UI.
//!
//! # Model
//!
//! A *target* ([`TargetId`]) is a place, or a lane of one. Each target has a Rojo project folder,
//! a sync mode (`SyncMode`), and at most one Studio. In Hangar mode the engine loads the project
//! with `hangar_sync`, watches its files and sends each change to the target's Studios through the
//! bridge; Rojo, Argon and Custom run that tool's server on a port of its own and its own plugin
//! connects; None syncs nothing. A place opens its published place in Studio, or a place file
//! built from its folder when it has none. A lane is the place's project folder inside an agent
//! session's own working copy (see `lanes`), in the place's mode; it always opens a place file built
//! from that folder, so each lane gets a Studio of its own. A Studio belongs to the target whose
//! place its bridge reports.
//!
//! # API
//!
//! ```text
//! let engine = Engine::new(hangar_places::data_dir().unwrap(), |event| { /* Event::Changed / Log / Output / Notice */ });
//! engine.listen()?;                                    // serve the bridges on BRIDGE_PORT (34881)
//! engine.set_mute_hidden(true);                         // on by default
//! engine.set_hidden_desktop(on);                       // hidden Studios open on their own desktop (Windows)
//! engine.set_rest_all(on);                             // every hidden Studio rests, not only lanes' (Windows)
//!
//! // Targets
//! engine.add_place("Lobby", folder, None, Some((place_id, universe_id)), mode)?;  // or None: build a place file
//! engine.add_lane("Lobby", "a1b2c3d4", lane_folder, None, mode)?;  // the place's folder in a session's working copy
//! engine.set_also(&place, Some(test_place_id))?;      // its test place's Studios belong to it too
//! engine.add_studio("studio:123", StudioPlace::Published { .. }, cwd)?;  // any open Studio, for its tools
//! engine.set_mode(&id, SyncMode::Rojo)?;               // restarts its sync if it ran
//! engine.remove_lane("Lobby", "a1b2c3d4")?;            // stops it and closes its Studio (close_studio)
//! engine.remove_place("Lobby")?;
//! lanes::diff_stats(working_copy)?;                    // DiffStats { files, more, added, removed } against HEAD
//! engine.targets(); engine.status(&id); engine.logs(&id);
//! place_file(folder, &mode)?;                          // an rbxl built in process, for publishing
//!
//! // Sync (blocking: call off the UI thread)
//! engine.serve(&id)?;                                  // Hangar: loads and watches; a tool: -> port once it answers
//! engine.stop(&id);
//!
//! // Two-way sync (Hangar mode, bridge 5): Studio edits are written to the files, journaled in
//! // <data>/journal/<target>/, logged as Event::Log { wrote: Some(StudioWrite), .. }
//! engine.set_writeback(&id, false)?;                   // files to Studio only; a place's lanes follow
//! engine.status(&id).unwrap().diverged;                // Vec<Divergence>, found when matching a Studio
//! engine.resolve(&id, &[key], Keep::Files)?;           // or Keep::Studio; no keys: all (blocking)
//! engine.set_protected(&place, true)?;                 // a live place: files never reach its Studio
//! engine.set_playtest_sync(&id, true)?;                // file changes reach a playtest's server too
//!
//! // Studios and their places (bridge 6, blocking)
//! engine.studios();                                    // Vec<OpenStudio>: active Edit-mode bridges
//! engine.import(bridge, folder, "MyGame")?;            // a project from that Studio's place
//! engine.select(&id, file)?;                           // select what a file makes in Studio
//! engine.status(&id).unwrap().sync.selection;          // what is selected there, with its files
//! engine.render(&id, &Render { instance: Some(path), ..Default::default() })?; // framed in Studio's viewport
//!                                                      // (a still Studio cannot capture: its window's)
//! engine.storyboard(folder, &Render { video: Some(VideoAsk::Saved(file)), .. })?; // a saved video's span
//!
//! // Studio (blocking)
//! engine.open_studio(&id, Look::User { confirmed: false })?;             // syncs first; waits for the bridge, never for sync;
//!                                                      // one on its own desktop opens again to show
//! engine.launch_studio(&id)?;                          // shown, as it is: no sync, no wait
//! engine.wait_studio(&id)?;                            // until its bridge reports (3 min at most, or it closes)
//! engine.set_hidden(&id, hidden)?;
//! engine.close_studio(&id, Unwritten::Refuse)?;        // only a Studio Hangar opened; a lane's saves
//!                                                      // what lives only there first (bridge 21), as
//!                                                      // does a place's own on a file Hangar built;
//!                                                      // any other is asked to close (see `Ending`)
//! engine.set_idle_close(&id, Some(minutes))?;          // None turns it off
//!
//! // Studio tools, through the bridge (blocking)
//! engine.run_luau(&id, &RunLuau { .. })?;             // Edit, or a playtest's server or client
//!                                                      // -> {"success", "returnValue", "output"}
//! engine.start_playtest(&id, Playtest::Play)?;         // Run, or Multiplayer(players): a local
//!                                                      // server and clients, Studios of their own
//! engine.stop_playtest(&id)?;
//! engine.output(&id, &ReadOutput { .. })?;             // OutputPage { lines, next }; also Event::Output
//! engine.script_refs(&id, &line.text);                 // Vec<ScriptRef>: the synced files a line names
//! engine.studio_tool(&id, "tree", args, Context::Edit)?;  // Hangar MCP's Studio tools (bridge 8);
//!                                                      // Context::Client runs them in a client
//!
//! // The bridge plugin, built in process: connects every Edit Studio for the Studio tools while
//! // Hangar runs (POST /serves); a place syncs only while its sync runs. open_studio writes a
//! // one-time token into a place file it built, which Hangar confirms (POST /activate).
//! install::install_bridge(&install::plugins_dir().unwrap(), &data_dir)?;
//! install::installed_bridge(&plugins_dir, &data_dir);  // Some(BridgeBuild) once installed
//!
//! engine.close_unclaimed_lanes();                      // LANE_GRACE after start: lanes nobody came back to
//! engine.shutdown(quit);                               // stops every sync; on quit, closes lane Studios
//! ```
//!
//! Edit-mode Luau and starting a playtest first wait until every Studio of the target has applied
//! the latest file change (the sync barrier, 10 s at most). With a tool Hangar hears nothing from
//! (Rojo, Argon, a custom command) syncing it, `engine.barrier` answers `Barrier::Unverified`.
//!
//! Events are emitted from engine threads, never while the engine holds a lock, so a handler may call
//! back into the engine. Errors are plain messages written for people.
//!
//! # Safety on a shared machine
//!
//! Every tool server runs in a kill-on-close job on Windows, so stopping it, or Hangar ending in any
//! way, ends the real rojo.exe behind Rokit's shim too. On macOS it runs in a process group of its
//! own, which stopping it ends; one left by a crashed Hangar keeps running. Hangar only closes
//! Studio processes it launched, checked to still be Studio, and never ends a process by name.
//! Studios Hangar opened are recorded in studios.json in the data folder, so a restarted Hangar can
//! still close them.

mod backups;
mod engine;
#[cfg(windows)]
mod fullscreen;
pub mod install;
pub mod lanes;
mod output;
mod procs;
mod pull;
mod putback;
mod studio_mcp;
/// Roblox's Studio MCP program, for agents whose Studio tools it gives (Settings > Agents).
pub use studio_mcp::exe as studio_mcp_exe;
mod studio_process;
#[cfg(windows)]
mod studio_sound;
mod unsaved;
#[cfg(windows)]
mod video;
#[cfg(windows)]
mod video_read;
#[cfg(windows)]
mod video_sound;

pub use engine::{
    Barrier, BridgeUpdate, Engine, FilePreview, LANE_GRACE, Look, Status, StudioPlace, StudioState, Unwritten,
};
pub use hangar_core::data_dir;
pub use hangar_server::{
    BRIDGE_PORT, Context, Divergence, Event, Keep, OutputPage, Playtest, StudioWrite, TargetId, place_file,
};

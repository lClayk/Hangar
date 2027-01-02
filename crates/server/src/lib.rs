//! Hangar Sync's server: serves Rojo projects to Studio through the HangarBridge plugin, both ways,
//! on the bridge port. One server, one plugin and one protocol for two hosts: the Hangar app
//! (`hangar-places` adds tool servers, hidden Studio windows and lanes around it) and the
//! standalone `hangar-sync` CLI. No UI. See docs/sync.md.
//!
//! # Model
//!
//! A *target* ([`TargetId`]) is a Rojo project folder that syncs (`start`), or a Studio-only target
//! without a project, whose Studios still run Luau, playtests and Output. A Studio's bridge polls
//! the bridge port; the [`Host`] says which target each poll belongs to. A bridge without a target
//! still runs commands, such as an export for Import place.
//!
//! # API
//!
//! ```text
//! let server = Server::new(data_dir, host);            // host: impl Host (name, emit, route, ...)
//! server.listen(BRIDGE_PORT)?;
//! server.add_target(&id, folder, Some("default.project.json".into()));  // None: Studio only
//! server.start(&id)?;                                  // load, watch, write sourcemap.json
//! server.status(&id);  server.logs(&id);  server.studios();
//! server.sync_barrier(&id, SYNC_TIMEOUT)?;             // every Studio applied the latest change
//! server.run_luau(&id, &RunLuau { code, context: LuauContext::Edit, .. })?;  // after the barrier
//! server.start_playtest(&id, Playtest::Play)?;  server.stop_playtest(&id)?;
//! server.output(&id, &ReadOutput { after, limit, level, oldest, contains })?;
//! server.studio(&id, "tree", json!({ "path": "Workspace" }), Context::Edit)?;  // Tools.luau, bridge 8
//! // Context::Client (bridge 18): a playtest's client, args.player naming whose.
//! server.resolve(&id, &keys, Keep::Files)?;            // divergences, see Status::sync
//! server.import(bridge, folder, "MyGame")?;  server.select(&id, file)?;  server.render(&id, &Render::default())?;
//! server.set_writeback(&id, false)?;  server.set_protected(&id, true)?;  server.set_playtest_sync(&id, true)?;
//! server.prune();                                      // drop Studios that went quiet; Event::Studio
//! server.keep_pruning();                               // or prune on a thread until shutdown
//! server.shutdown();
//!
//! // Agents attach through the control API (crates/control), answered for one target by Attach.
//! ControlServer::start_for_bridge(Arc::new(Attach::new(server, id)), BRIDGE_PORT)?;
//!
//! plugin::install_bridge(&plugin::plugins_dir().unwrap(), &data_dir)?;
//! ```
//!
//! Edit-mode Luau and starting a playtest first wait until every Studio of the target has applied
//! the latest file change (the sync barrier, 10 s at most).

mod attach;
mod bridge;
mod engine;
mod link;
mod noise;
pub mod plugin;
pub mod render;
pub mod rojo;
mod sourcemap;

pub use attach::{Attach, context, luau_result};
pub use bridge::{BRIDGE_PORT, Context, Opened, OutputBatch, Poll, Removed, RojoLink, RojoState, SyncTool};
pub use engine::{
    BRIDGE_TTL, CHOOSE_BRIDGE, CLIENT_BRIDGE, Capture, CaptureEntry, Connection, Divergence, DivergenceKind, Event,
    Exit, Host, Keep, LogLine, MAX_PLACE_NAME, OutputLine, OutputPage, PLAYTEST_BRIDGE, Playtest, RenderError,
    RojoOffer, Route, SYNC_BRIDGE, SYNC_TIMEOUT, Server, Status, StudioWrite, TOOLS_BRIDGE, TargetId, WRITEBACK_BRIDGE,
    aimed, dialect, file_stem, hangar_dialect, journal_folder, place_file, project_file, short_hash, two_syncs,
};
pub use engine::{Edited, NotWritten, Reference, StudioOnly, Unchecked, Unsaved, UnsavedModel};
pub use hangar_core::{Level, StudioSync, data_dir};
pub use link::cancellable;
pub use sourcemap::Sourcemap;

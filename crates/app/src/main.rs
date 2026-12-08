//! Hangar: one full-screen place to run a Roblox game's agents, places, Studio and Open Cloud keys.
//!
//! `Hangar.exe` is the host: a tray app (a menu bar app on macOS) that owns the account, keys,
//! places engine and agent sessions (`host.rs`, `hub.rs`). It starts the window as a second process, `Hangar.exe --window`
//! (`window.rs`), only while the window is open; the two talk over the window's stdin and stdout
//! (`ipc.rs`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod appearance;
mod backdrop;
mod cli;
mod connect;
mod editor;
mod forms;
mod gh;
mod groups;
mod guidance_view;
mod hidden;
mod host;
mod hub;
mod imports;
mod instance;
mod instructions;
mod ipc;
mod log;
mod menu;
mod motion;
mod overview;
mod pages;
mod places;
#[cfg(target_os = "macos")]
#[path = "platform_macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "platform_windows.rs"]
mod platform;
mod rojo;
mod rojo_view;
mod setup;
mod sources;
mod startup;
mod status_icon;
mod telemetry;
mod theme;
mod tips;
mod tools;
mod tray;
mod ui;
mod update_view;
mod updates;
mod uploads;
mod view;
mod window;

fn main() {
    #[cfg(target_os = "macos")]
    platform::extend_path();
    if std::env::args().any(|arg| arg == "--window") {
        window::run();
    } else {
        host::run();
    }
}

//! Hangar: one full-screen place to run a Roblox game's agents, places, Studio and Open Cloud keys.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod forms;
mod pages;
mod theme;
mod ui;
mod view;

use std::borrow::Cow;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

/// Embeds assets/icons/<name>.svg for each name, served at icons/<name>.svg.
macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        fn icon(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("icons/", $name, ".svg") => Some(include_bytes!(concat!("../assets/icons/", $name, ".svg"))),)*
                _ => None,
            }
        }
    };
}

icons![
    "chevron-down",
    "arrow-up",
    "arrow-down",
    "compose",
    "search",
    "home",
    "inbox",
    "pulse",
    "cube",
    "window",
    "key",
    "book",
    "bot",
    "gear",
    "user",
    "help",
    "sign-out",
    "plus",
    "check",
    "dots",
    "stop",
    "database",
    "file",
    "play",
    "shield",
    "terminal",
    "minus",
    "x",
    "status-alert",
    "chevron-right",
    "chevron-up",
    "status-half",
    "status-check",
    "status-x",
    "contrast",
    "bell",
    "lock",
    "info",
    "arrow-left",
    "pencil",
    "trash",
    "folder",
    "copy",
    "gamepad",
    "status-queued",
];

/// Hangar's icons first, then the component library's own (window controls).
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match icon(path) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

fn main() {
    gpui_kit::application().with_assets(Assets).run(|cx| {
        gpui_kit::init(cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("Hangar".into()), ..TitleBar::title_bar_options() }),
            window_bounds: Some(WindowBounds::Maximized(Bounds::centered(None, size(px(1400.), px(860.)), cx))),
            window_min_size: Some(size(px(900.), px(560.))),
            app_id: Some("com.lclayk.hangar".into()),
            ..TitleBar::window_options()
        };
        if let Err(error) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| view::Hangar::new(window, cx)))
        {
            eprintln!("Could not open the window: {error}");
            cx.quit();
            return;
        }
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
}

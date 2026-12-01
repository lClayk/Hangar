//! The window process (`Hangar.exe --window`): the GPUI window, drawing the state the host sends
//! and sending it one command per change. It exits when the window closes, or when the host goes.

use std::borrow::Cow;
use std::io::BufRead;
use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::*;
use hangar_core::Snapshot;

use crate::ipc::{Link, ToHost, ToWindow};
use crate::{backdrop, orb, view};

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
    "refresh",
    "link",
    "status-alert",
    "chevron-right",
    "chevron-up",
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

/// Hangar's icons and theme thumbnails first, then the component library's own (window controls).
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match icon(path).or_else(|| backdrop::thumb(path)) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// The window's root: Hangar, cached so it draws only when it changed, under the live orb layer,
/// whose ticks repaint only itself.
struct Shell {
    hangar: Entity<view::Hangar>,
    live: Entity<orb::LiveOrb>,
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut fill = StyleRefinement::default();
        fill.size.width = Some(relative(1.).into());
        fill.size.height = Some(relative(1.).into());
        div().relative().size_full().child(self.hangar.clone().cached(fill)).child(self.live.clone())
    }
}

pub fn run() {
    // The host sends the state first; the window opens with it.
    let mut first = String::new();
    let snapshot =
        match std::io::stdin().lock().read_line(&mut first).ok().and_then(|_| serde_json::from_str(&first).ok()) {
            Some(ToWindow::State { snapshot }) => Snapshot::decode(snapshot),
            _ => return eprintln!("Start Hangar.exe; the window opens from it."),
        };
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => return eprintln!("Unreadable state from Hangar: {error}"),
    };
    let (tx, rx) = async_channel::unbounded::<ToWindow>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<ToWindow>(&line) {
                Ok(message) => {
                    let _ = tx.send_blocking(message);
                }
                Err(error) => eprintln!("Unreadable message from Hangar: {error}"),
            }
        }
        // The host is gone.
        std::process::exit(0);
    });
    let link = Arc::new(Link::new());

    gpui_kit::application().with_assets(Assets).run(move |cx| {
        gpui_kit::init(cx);
        crate::theme::load_fonts(cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("Hangar".into()), ..TitleBar::title_bar_options() }),
            window_bounds: Some(WindowBounds::Maximized(Bounds::centered(None, size(px(1400.), px(860.)), cx))),
            window_min_size: Some(size(px(900.), px(560.))),
            app_id: Some("com.lclayk.hangar".into()),
            ..TitleBar::window_options()
        };
        let closing = Arc::clone(&link);
        let opened = gpui_kit::open_window(options, cx, |window, cx| {
            let slot = orb::Slot::default();
            let hangar = cx.new(|cx| view::Hangar::new(snapshot, link, slot.clone(), window, cx));
            let live = cx.new(|_| orb::LiveOrb::new(slot, 32.));
            cx.new(|_| Shell { hangar, live })
        });
        let (handle, view) = match opened {
            Ok((handle, shell)) => (handle, shell.read(cx).hangar.clone()),
            Err(error) => {
                eprintln!("Could not open the window: {error}");
                cx.quit();
                return;
            }
        };
        let _ = handle.update(cx, |_, window, cx| {
            window.on_window_should_close(cx, move |_, _| {
                closing.send(&ToHost::Closing);
                true
            });
        });
        let view = view.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(message) = rx.recv().await {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| view.on_message(message, window, cx)).ok();
                });
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
}

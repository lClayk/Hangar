//! The window process (`Hangar.exe --window`): the GPUI window, drawing the state the host sends
//! and sending it one command per change. It exits when the window closes, or when the host goes.

use std::borrow::Cow;
use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::TitleBar;
use gpui_kit::*;
use hangar_core::Snapshot;

use crate::ipc::{Link, ToHost, ToWindow};
use crate::view;

// Cmd+W and Cmd+Q: the window process has no menu bar to hold them.
#[cfg(target_os = "macos")]
actions!(hangar, [CloseWindow]);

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
    "figure",
    "music",
    "video",
    "window",
    "vscode",
    "cursor",
    "zed",
    "windsurf",
    "eye-off",
    "key",
    "book",
    "bot",
    "gear",
    "user",
    "help",
    "plus",
    "check",
    "dots",
    "stop",
    "database",
    "file",
    "play",
    "shield",
    "terminal",
    "wrench",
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
    "agent-running",
    "agent-waiting",
    "agent-done",
    "agent-failed",
    "agent-ended",
    "update",
    "sun",
    "moon",
    "monitor",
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

/// The shortest time between two frames of the window while another app is active (GPUI's default
/// is 30 a second). Input to the window, such as the pointer moving over it, lifts the limit.
const INACTIVE_FRAME: Duration = Duration::from_millis(250);

/// What the thread reading the host's messages hands the window: a state, decoded there so the
/// window's thread only applies it, or any other message.
pub enum Incoming {
    State(Box<serde_json::Result<Snapshot>>),
    Message(ToWindow),
}

pub fn run() {
    crate::log::init("window");
    crate::log::line(&format!("started (loaded at {:#x})", crate::log::base()));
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
    let link = Arc::new(Link::new());
    let (tx, rx) = async_channel::unbounded::<Incoming>();
    let sent = Arc::clone(&link);
    std::thread::spawn(move || {
        // The last state taken, as its line. The host sends a state for each change it notices, and
        // one the same as the last would only draw the same frame again.
        let mut last = first.trim_end().to_string();
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line == last && !sent.take_sent() {
                continue;
            }
            let incoming = match serde_json::from_str::<ToWindow>(&line) {
                Ok(ToWindow::State { snapshot }) => {
                    last = line;
                    Incoming::State(Box::new(Snapshot::decode(snapshot)))
                }
                Ok(message) => Incoming::Message(message),
                Err(error) => {
                    eprintln!("Unreadable message from Hangar: {error}");
                    continue;
                }
            };
            let _ = tx.send_blocking(incoming);
        }
        // The host is gone.
        crate::log::line("exiting: the host is gone");
        std::process::exit(0);
    });

    gpui_kit::application().with_assets(Assets).run(move |cx| {
        gpui_kit::init(cx);
        crate::theme::load_fonts(cx);
        #[cfg(target_os = "macos")]
        {
            // Both close the window, as its close button does; Hangar keeps running in the menu
            // bar, whose Quit ends it.
            cx.bind_keys([KeyBinding::new("cmd-w", CloseWindow, None), KeyBinding::new("cmd-q", CloseWindow, None)]);
            let close = Arc::clone(&link);
            cx.on_action(move |_: &CloseWindow, cx| {
                crate::log::line("exiting: window closed");
                close.send(&ToHost::Closing);
                cx.quit();
            });
        }
        let mut options = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("Hangar".into()), ..TitleBar::title_bar_options() }),
            window_bounds: Some(WindowBounds::Maximized(Bounds::centered(None, size(px(1400.), px(860.)), cx))),
            window_min_size: Some(size(px(900.), px(560.))),
            app_id: Some("com.lclayk.hangar".into()),
            // While the user works in another app, agents' changes draw a few times a second at most:
            // states that come in between wait and draw together.
            inactive_frame_interval: Some(INACTIVE_FRAME),
            ..TitleBar::window_options()
        };
        // Tests only: HANGAR_WINDOW_BOUNDS=x,y,w,h opens the window there, not maximized and not
        // activated, so test windows stay on a side monitor. With no display there, it never opens.
        if let Ok(spec) = std::env::var("HANGAR_WINDOW_BOUNDS") {
            let parts: Vec<f32> = spec.split(',').filter_map(|part| part.trim().parse().ok()).collect();
            let [x, y, width, height] = parts[..] else {
                crate::log::line(&format!("exiting: HANGAR_WINDOW_BOUNDS {spec:?} is not x,y,w,h"));
                return cx.quit();
            };
            let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
            let Some(display) = cx.displays().into_iter().find(|d| d.bounds().contains(&bounds.origin)) else {
                crate::log::line(&format!("exiting: no display holds HANGAR_WINDOW_BOUNDS {spec:?}"));
                return cx.quit();
            };
            options.display_id = Some(display.id());
            options.window_bounds = Some(WindowBounds::Windowed(bounds));
            options.focus = false;
        }
        let closing = Arc::clone(&link);
        let opened =
            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| view::Hangar::new(snapshot, link, window, cx)));
        let (handle, view) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                eprintln!("Could not open the window: {error}");
                cx.quit();
                return;
            }
        };
        let flush = view.downgrade();
        let _ = handle.update(cx, |_, window, cx| {
            // macOS leaves a new window behind the app in front. It comes forward once its first
            // frame is drawn, so it never shows up empty.
            #[cfg(target_os = "macos")]
            window.on_next_frame(|window, _| window.on_next_frame(|_, cx| cx.activate(true)));
            window.on_window_should_close(cx, move |_, cx| {
                crate::log::line("exiting: window closed");
                // What a field still holds saves before the window goes.
                flush
                    .update(cx, |view, cx| {
                        view.flush_skill();
                        view.flush_guidance(cx);
                        view.flush_instructions();
                    })
                    .ok();
                closing.send(&ToHost::Closing);
                true
            });
        });
        let view = view.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(incoming) = rx.recv().await {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| match incoming {
                        Incoming::State(snapshot) => view.on_state(*snapshot, window, cx),
                        Incoming::Message(message) => view.on_message(message, window, cx),
                    })
                    .ok();
                });
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
}

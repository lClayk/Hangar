//! macOS: the host's main thread runs NSApplication (the menu bar icon needs it) as an accessory
//! app, with no Dock icon, woken through the main dispatch queue; and a few process helpers.
//! Ported from Rojo Manager.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSWorkspace};

use crate::host::{Msg, post};

static ON_WAKE: OnceLock<fn()> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and AppDelegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HangarAppDelegate"]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// Opening the app again from Finder, Spotlight, or Launchpad while it runs shows the window.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            post(Msg::Show(None));
            true
        }
    }
);

/// Set up the app on the main thread; `wake()` then calls `on_wake` on it.
pub fn init(on_wake: fn()) {
    let _ = ON_WAKE.set(on_wake);
    let mtm = MainThreadMarker::new().expect("the host runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    // SAFETY: NSObject's init on a freshly allocated object.
    let delegate: Retained<AppDelegate> = unsafe { msg_send![AppDelegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // NSApplication holds its delegate weakly; this one lives as long as the app.
    std::mem::forget(delegate);
}

/// Add the folders Rokit, Aftman, Cargo, Homebrew, and similar installers use to PATH. An app
/// opened from Finder gets only the system's short PATH, which misses Rojo, gh, agent CLIs, and
/// the node their scripts run on. Called first thing in main, before any other thread starts.
pub fn extend_path() {
    let home = std::env::home_dir().unwrap_or_default();
    let mut folders: Vec<PathBuf> =
        std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    let usual = [".rokit/bin", ".aftman/bin", ".cargo/bin", ".local/bin"].map(|folder| home.join(folder));
    for folder in usual.into_iter().chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]) {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    if let Ok(path) = std::env::join_paths(folders) {
        // SAFETY: no other thread is running yet to read the environment at the same time.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// Callable from any thread. Work queued before `run()` runs once the app is running.
pub fn wake() {
    DispatchQueue::main().exec_async(|| {
        if let Some(on_wake) = ON_WAKE.get() {
            on_wake();
        }
    });
}

/// Run the app until `quit()`.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("the host runs on the main thread");
    NSApplication::sharedApplication(mtm).run();
}

/// The host has shut everything down by now.
pub fn quit() {
    std::process::exit(0);
}

/// macOS lets the window process activate itself.
pub fn allow_foreground() {}

/// Whether process `pid` is the app in front.
pub fn in_front(pid: u32) -> bool {
    objc2::rc::autoreleasepool(|_| {
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        front.is_some_and(|app| app.processIdentifier() == pid as libc::pid_t)
    })
}

/// Blocks until process `pid` exits; true then. False at once when it cannot be waited on (gone
/// already), so a caller never mistakes a live process for an ended one. A kqueue waits on it.
pub fn wait_for_process(pid: u32) -> bool {
    // SAFETY: a new kqueue with one one-shot exit event for `pid`, closed below; `event` is a valid
    // out buffer of one entry. Registering fails at once when the process is gone.
    unsafe {
        let queue = libc::kqueue();
        if queue < 0 {
            return false;
        }
        let mut change: libc::kevent = std::mem::zeroed();
        change.ident = pid as usize;
        change.filter = libc::EVFILT_PROC;
        change.flags = libc::EV_ADD | libc::EV_ONESHOT;
        change.fflags = libc::NOTE_EXIT;
        let mut event: libc::kevent = std::mem::zeroed();
        let got = libc::kevent(queue, &change, 1, &mut event, 1, std::ptr::null());
        libc::close(queue);
        got == 1 && event.flags & libc::EV_ERROR == 0
    }
}

/// Waits up to `timeout` for process `pid` to exit; at once when it is gone already.
pub fn wait_for_exit(pid: u32, timeout: Duration) {
    let end = Instant::now() + timeout;
    // SAFETY: signal 0 only checks that the process exists.
    while unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// This process's parent: its pid and executable name, for the log. A host started from an
/// agent's shell ends with that shell, which this makes visible.
pub fn parent() -> Option<(u32, String)> {
    // SAFETY: a plain call.
    let parent = unsafe { libc::getppid() };
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `path` holds the byte count passed.
    let length = unsafe { libc::proc_pidpath(parent, path.as_mut_ptr().cast(), path.len() as u32) };
    let name = (length > 0).then(|| {
        let path = String::from_utf8_lossy(&path[..length as usize]).into_owned();
        Path::new(&path).file_name().map_or(path.clone(), |name| name.to_string_lossy().into_owned())
    });
    Some((parent as u32, name.unwrap_or_else(|| "gone".into())))
}

/// Whether animations are on: off with Reduce motion (System Settings > Accessibility > Display),
/// read once.
pub fn animations() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        objc2::rc::autoreleasepool(|_| !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion())
    })
}

/// AppleScript string literal.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Hands a link (`roblox-studio:...`) to the app registered for it.
pub fn open_link(link: &str) -> std::io::Result<()> {
    match Command::new("open").arg(link).status()?.success() {
        true => Ok(()),
        false => Err(std::io::Error::other("macOS could not open the link")),
    }
}

/// An error dialog, for when the host cannot start.
pub fn show_error(text: &str) {
    let script = format!("display alert {} message {} as critical", quoted("Hangar could not start"), quoted(text));
    let _ = Command::new("osascript").arg("-e").arg(script).status();
}

/// A notification in Notification Center. Does not wait for it; a thread reaps osascript.
pub fn notify(title: &str, text: &str) {
    let script = format!("display notification {} with title {}", quoted(text), quoted(title));
    if let Ok(mut shown) = Command::new("osascript").arg("-e").arg(script).spawn() {
        std::thread::spawn(move || shown.wait());
    }
}

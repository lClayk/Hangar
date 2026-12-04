//! One Hangar host per data folder. On Windows the first launch holds a named mutex and waits on
//! two named events; a later launch sets the show event (asking the first to show its window) and
//! exits, and `Hangar.exe --quit` sets the quit event. On macOS a file lock plays the mutex and a
//! Unix socket the events. The names carry "Hangar" and a hash of the data folder, so isolated
//! profiles (HANGAR_DATA_DIR) get their own host and nothing is shared with Rojo Manager.

use std::time::Duration;

use crate::host::{self, Msg};

/// FNV-1a of the data folder.
fn hash() -> u64 {
    let dir = hangar_core::data_dir().unwrap_or_default().to_string_lossy().to_lowercase();
    dir.bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// The mutex and the show and quit events of this data folder's host.
#[cfg(windows)]
fn names() -> [String; 3] {
    let base = format!(r"Local\HangarHost-{:016x}", hash());
    [base.clone(), format!("{base}-show"), format!("{base}-quit")]
}

/// True when this is the first instance; it then forwards show requests as `Msg::Show` and quit
/// requests as `Msg::Quit`. A later launch asks the first to show its window unless `quiet` (a
/// start with Windows), and answers false.
#[cfg(windows)]
pub fn claim(quiet: bool) -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::HSTRING;

    let [mutex, show, quit] = names();
    // SAFETY: plain Win32 calls with owned strings; the handles live for the whole process. The
    // main thread owns the mutex until the process ends, which is what `quit` waits for.
    unsafe {
        let Ok(_mutex) = CreateMutexW(None, true, &HSTRING::from(mutex)) else { return true };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !quiet && let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(show)) {
                // This launch came from the person, so it may hand the foreground to the window.
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(handle);
            }
            return false;
        }
        let events = [show, quit].map(|name| CreateEventW(None, false, false, &HSTRING::from(name)));
        let [Ok(show), Ok(quit)] = events else { return true };
        let handles = [show.0 as usize, quit.0 as usize];
        std::thread::spawn(move || {
            let handles = handles.map(|handle| HANDLE(handle as *mut _));
            loop {
                match WaitForMultipleObjects(&handles, false, INFINITE).0.wrapping_sub(WAIT_OBJECT_0.0) {
                    0 => host::post(Msg::Show(None)),
                    1 => break host::post(Msg::Quit("Quit (--quit)")),
                    _ => break,
                }
            }
        });
    }
    true
}

/// `Hangar.exe --quit`: asks this data folder's host to quit the way the tray's Quit does, and waits
/// up to `timeout` for its process to end. The exit code: 0 it quit, 1 none was running, 2 it is
/// still running (or too old to be asked).
#[cfg(windows)]
pub fn quit(timeout: Duration) -> i32 {
    use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        EVENT_MODIFY_STATE, OpenEventW, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
        WaitForSingleObject,
    };
    use windows::core::HSTRING;

    let [mutex, _, quit] = names();
    // SAFETY: plain Win32 calls; every handle opened here is closed here.
    unsafe {
        let Ok(mutex) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(mutex)) else { return 1 };
        let asked = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(quit)).is_ok_and(|event| {
            let set = SetEvent(event).is_ok();
            let _ = CloseHandle(event);
            set
        });
        let wait = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        let ended = asked && matches!(WaitForSingleObject(mutex, wait), WAIT_OBJECT_0 | WAIT_ABANDONED);
        if ended {
            // Held only for this instant, so a host starting next is never turned away.
            let _ = ReleaseMutex(mutex);
        }
        let _ = CloseHandle(mutex);
        if ended { 0 } else { 2 }
    }
}

/// The lock file and socket of this data folder's host, in the temporary folder.
#[cfg(target_os = "macos")]
fn paths() -> (std::path::PathBuf, std::path::PathBuf) {
    let base = std::env::temp_dir().join(format!("HangarHost-{:016x}", hash()));
    (base.with_extension("lock"), base.with_extension("sock"))
}

/// Takes this data folder's lock without waiting: Some(file) holding it, None when a host holds it.
#[cfg(target_os = "macos")]
fn lock() -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::create(paths().0)?;
    // SAFETY: a plain call on an open file. The lock lasts until the file is closed.
    let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    Ok(taken.then_some(file))
}

/// True when this is the first instance; it then forwards show requests as `Msg::Show` and quit
/// requests as `Msg::Quit`. A later launch asks the first to show its window unless `quiet` (a
/// start at sign-in), and answers false. A file lock plays the mutex and a Unix socket the events.
#[cfg(target_os = "macos")]
pub fn claim(quiet: bool) -> bool {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    let socket = paths().1;
    let lock = match lock() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            if !quiet && let Ok(mut first) = UnixStream::connect(&socket) {
                let _ = first.write_all(b"show");
            }
            return false;
        }
        Err(_) => return true,
    };
    // Held until the process ends, which is what `quit` waits for.
    std::mem::forget(lock);
    // A socket left by a host that has exited answers nothing; replace it.
    let _ = std::fs::remove_file(&socket);
    let Ok(listener) = UnixListener::bind(&socket) else { return true };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut request = String::new();
            if stream.take(16).read_to_string(&mut request).is_err() {
                continue;
            }
            match request.as_str() {
                "show" => host::post(Msg::Show(None)),
                "quit" => {
                    host::post(Msg::Quit("Quit (--quit)"));
                    break;
                }
                _ => {}
            }
        }
    });
    true
}

/// `Hangar --quit`: asks this data folder's host to quit the way the menu's Quit does, and waits up
/// to `timeout` for it to let go of its lock, which it does as its process ends. The exit code: 0 it
/// quit, 1 none was running, 2 it is still running.
#[cfg(target_os = "macos")]
pub fn quit(timeout: Duration) -> i32 {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    if lock().is_ok_and(|lock| lock.is_some()) {
        return 1; // taken and let go at once, so a host starting next is never turned away
    }
    let asked = UnixStream::connect(paths().1).and_then(|mut host| host.write_all(b"quit")).is_ok();
    let end = std::time::Instant::now() + timeout;
    while asked && std::time::Instant::now() < end {
        if lock().is_ok_and(|lock| lock.is_some()) {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    2
}

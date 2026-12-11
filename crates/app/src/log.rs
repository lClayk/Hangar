//! Hangar's log, `<data folder>/logs/hangar.log`, shared by the host and the window process (each
//! line names its process). It records starts, clean exits and their reason, panics, and fatal
//! exceptions (on Windows), so a run that ended on its own leaves a trace. Nothing is written on hot paths or at
//! idle. The host rolls the file to `hangar.old.log` past `ROLL` bytes when it starts.
//!
//! The host also keeps `hangar.live` beside it while it runs: `begin_run` writes it and `exit`
//! removes it, so a start that finds it knows the last run ended without a clean exit.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub use platform::{Now, base};

/// Past this size the host starts a new log, keeping one older file.
const ROLL: u64 = 1024 * 1024;
/// The most of `hangar.live` read: a pid and a start time fit many times over.
const MARKER_MAX: u64 = 200;

/// The open log and which process writes to it ("host" or "window"). Opened for appending, so
/// both processes' lines land whole at the end.
static LOG: OnceLock<(File, &'static str)> = OnceLock::new();

/// The logs folder in the data folder.
pub fn dir() -> Option<PathBuf> {
    hangar_core::data_dir().map(|dir| dir.join("logs"))
}

fn live_marker() -> Option<PathBuf> {
    dir().map(|dir| dir.join("hangar.live"))
}

/// Opens the log for `process` and installs the panic hook and the fatal exception filter. Call
/// once, first thing; logging before it (or without a data folder) does nothing.
pub fn init(process: &'static str) {
    let Some(dir) = dir() else { return };
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("hangar.log");
    if process == "host" && fs::metadata(&path).is_ok_and(|meta| meta.len() > ROLL) {
        let _ = fs::rename(&path, dir.join("hangar.old.log"));
    }
    let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) else { return };
    let _ = LOG.set((file, process));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let location = info.location().map_or("unknown".to_string(), |at| format!("{}:{}", at.file(), at.line()));
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".into());
        let backtrace = std::backtrace::Backtrace::force_capture();
        line(&format!("panic on thread {} at {location}: {message}\n{backtrace}", thread.name().unwrap_or("unnamed")));
        previous(info);
    }));
    platform::install();
    // Debug builds only: HANGAR_CRASH=<process>-panic or <process>-fault crashes this process on
    // purpose, to check that the log records it.
    if cfg!(debug_assertions)
        && let Ok(crash) = std::env::var("HANGAR_CRASH")
    {
        match crash.strip_prefix(process) {
            Some("-panic") => panic!("HANGAR_CRASH asked for a panic"),
            // SAFETY: none; this faults on purpose.
            Some("-fault") => unsafe { std::ptr::without_provenance_mut::<u8>(8).write_volatile(1) },
            _ => {}
        }
    }
}

/// Appends one line, stamped with the local time, the process and its pid.
pub fn line(text: &str) {
    let Some((file, process)) = LOG.get() else { return };
    let mut entry = String::with_capacity(text.len() + 48);
    let _ = writeln!(entry, "{} {process} {} {text}", platform::Now::get(), std::process::id());
    let _ = (&*file).write_all(entry.as_bytes());
}

/// The host's start: logs it, and answers how the last run ended when it did not end cleanly
/// (its pid and start time, from its marker). Then marks this run as live.
pub fn begin_run(details: &str) -> Option<String> {
    let marker = live_marker()?;
    let previous = read_marker(&marker);
    line(&format!("started {} ({details}, loaded at {:#x})", env!("CARGO_PKG_VERSION"), platform::base()));
    if let Some(previous) = &previous {
        line(&format!("the previous run ({previous}) ended without a clean exit"));
    }
    let _ = fs::write(&marker, format!("pid {}, started {}", std::process::id(), platform::Now::get()));
    previous
}

/// What a marker says, trimmed. Only its start is read, as text, so a marker that is not one
/// (damaged, or another file) cannot flood the log.
fn read_marker(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(MARKER_MAX).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().to_string())
}

/// A clean exit of the host, and why: the marker goes, so the next start does not warn.
pub fn exit(reason: &str) {
    line(&format!("exiting: {reason}"));
    if let Some(marker) = live_marker() {
        let _ = fs::remove_file(marker);
    }
}

#[cfg(windows)]
mod platform {
    use std::fmt::Write as _;
    use std::io::Write as _;

    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_STACK_OVERFLOW};
    use windows::Win32::System::Console::{
        CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT, SetConsoleCtrlHandler,
    };
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, SetUnhandledExceptionFilter,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::core::BOOL;

    use super::LOG;

    /// The filter that was there before ours, which ours hands on to.
    static PREVIOUS: std::sync::OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = std::sync::OnceLock::new();

    /// The local time, shown as "2026-12-01 17:06:03.120". Formatting it needs no heap.
    pub struct Now(SYSTEMTIME);

    impl Now {
        pub fn get() -> Now {
            // SAFETY: plain call.
            Now(unsafe { GetLocalTime() })
        }
    }

    impl std::fmt::Display for Now {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            let t = &self.0;
            let (date, time) = ((t.wYear, t.wMonth, t.wDay), (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds));
            write!(f, "{}-{:02}-{:02} ", date.0, date.1, date.2)?;
            write!(f, "{:02}:{:02}:{:02}.{:03}", time.0, time.1, time.2, time.3)
        }
    }

    /// Where Hangar.exe is loaded, so a crash address in the log can be found in its symbols.
    pub fn base() -> usize {
        // SAFETY: plain call; the exe's own module handle is its load address.
        unsafe { GetModuleHandleW(None) }.map_or(0, |module| module.0 as usize)
    }

    pub fn install() {
        // SAFETY: both handlers are plain functions that live for the whole process.
        unsafe {
            let previous = SetUnhandledExceptionFilter(Some(fatal));
            let _ = PREVIOUS.set(previous);
            let _ = SetConsoleCtrlHandler(Some(console), true);
        }
    }

    /// A fixed buffer to format into without the heap, which a fatal exception may have broken.
    struct Fixed {
        bytes: [u8; 256],
        len: usize,
    }

    impl std::fmt::Write for Fixed {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            let room = self.bytes.len() - self.len;
            let take = text.len().min(room);
            self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
            self.len += take;
            Ok(())
        }
    }

    /// Records an exception nothing handled (an access violation, a stack overflow, ...) with its
    /// code and address, then lets Windows end the process as it would have.
    unsafe extern "system" fn fatal(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows passes valid exception pointers to the filter.
        let record = unsafe { info.as_ref().and_then(|info| info.ExceptionRecord.as_ref()) };
        if let (Some((file, process)), Some(record)) = (LOG.get(), record) {
            let mut text = Fixed { bytes: [0; 256], len: 0 };
            let code = record.ExceptionCode;
            let what = match code {
                EXCEPTION_ACCESS_VIOLATION => " (access violation)",
                EXCEPTION_STACK_OVERFLOW => " (stack overflow)",
                _ => "",
            };
            let _ = writeln!(
                text,
                "{} {process} {} fatal exception 0x{:08X}{what} at {:p} (loaded at {:#x})",
                Now::get(),
                std::process::id(),
                code.0 as u32,
                record.ExceptionAddress,
                base()
            );
            let _ = (&*file).write_all(&text.bytes[..text.len]);
        }
        match PREVIOUS.get().copied().flatten() {
            // SAFETY: the filter that was installed before ours, called as Windows would have.
            Some(previous) => unsafe { previous(info) },
            None => 0, // EXCEPTION_CONTINUE_SEARCH
        }
    }

    /// A console build's window closing, or the session ending under it, ends the process
    /// without any other trace; this records it.
    unsafe extern "system" fn console(event: u32) -> BOOL {
        let why = match event {
            CTRL_CLOSE_EVENT => "its console window closed",
            CTRL_LOGOFF_EVENT => "the user is signing out",
            CTRL_SHUTDOWN_EVENT => "Windows is shutting down",
            _ => return BOOL(0),
        };
        super::line(&format!("ending: {why}"));
        BOOL(0)
    }
}

/// macOS keeps no handler for faults: a crash there leaves Apple's own crash report, and the log
/// only shows that the run ended without a clean exit.
#[cfg(target_os = "macos")]
mod platform {
    /// The local time, shown as "2026-12-01 17:06:03.120". Formatting it needs no heap.
    pub struct Now(libc::tm, u32);

    impl Now {
        pub fn get() -> Now {
            let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let seconds = since.as_secs() as libc::time_t;
            // SAFETY: `tm` is plain data, so all zeroes is a valid value, and localtime_r fills it.
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            unsafe { libc::localtime_r(&seconds, &mut tm) };
            Now(tm, since.subsec_millis())
        }
    }

    impl std::fmt::Display for Now {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            let t = &self.0;
            write!(f, "{}-{:02}-{:02} ", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday)?;
            write!(f, "{:02}:{:02}:{:02}.{:03}", t.tm_hour, t.tm_min, t.tm_sec, self.1)
        }
    }

    /// Where the executable is loaded, so a crash address in the log can be found in its symbols.
    pub fn base() -> usize {
        // SAFETY: `info` is plain data, which dladdr fills for an address in this executable.
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::dladdr(base as *const std::ffi::c_void, &mut info) };
        if found == 0 { 0 } else { info.dli_fbase as usize }
    }

    pub fn install() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_that_is_not_one_is_read_only_in_part() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("hangar.live");
        fs::write(&marker, vec![0xFF; 1024 * 1024]).unwrap();
        let previous = read_marker(&marker).unwrap();
        assert_eq!(previous.chars().count(), MARKER_MAX as usize, "each byte that is not text is one character");
        fs::write(&marker, "pid 7, started 2026-12-01 17:06:03.120\n").unwrap();
        assert_eq!(read_marker(&marker).unwrap(), "pid 7, started 2026-12-01 17:06:03.120");
    }
}

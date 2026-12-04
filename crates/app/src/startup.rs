//! Starting at sign-in, straight to the tray with `--background`: on Windows a `Hangar` value in
//! HKCU's Run key starting this Hangar.exe, on macOS a LaunchAgent in ~/Library/LaunchAgents
//! (startup_macos.rs). That entry is the state; nothing is saved besides it.
//!
//! `HANGAR_RUN_KEY` names another key under HKCU to test with on Windows. An isolated profile
//! (`HANGAR_DATA_DIR`) without it has no entry at all: it would start the default profile, and a
//! test must never register itself.

use std::ffi::OsStr;
use std::io;

/// The flag a sign-in start passes: the host opens no window.
pub const BACKGROUND: &str = "--background";

/// What Settings calls it.
pub const LABEL: &str = if cfg!(windows) { "Start with Windows" } else { "Open at login" };

#[cfg(target_os = "macos")]
#[path = "startup_macos.rs"]
mod platform;

/// Whether this Hangar starts at sign-in; None when it can't (an isolated profile).
pub fn enabled() -> Option<bool> {
    let (target, exe) = (platform::target()?, std::env::current_exe().ok()?);
    Some(platform::read(&target).is_some_and(|stored| same(&stored, &platform::command(&exe))))
}

/// Turns starting at sign-in on (for this Hangar) or off.
pub fn set(on: bool) -> io::Result<()> {
    let target = platform::target()
        .ok_or_else(|| io::Error::other("an isolated profile (HANGAR_DATA_DIR) cannot start at sign-in"))?;
    match on {
        true => platform::write(&target, Some(&platform::command(&std::env::current_exe()?))),
        false => platform::write(&target, None),
    }
}

/// At the host's start: points an entry that starts another Hangar (this one moved) at this one,
/// and turns starting at sign-in on for a brand-new data folder. Existing users who never had the
/// entry stay unregistered. Answers what it did, for the log.
pub fn on_start(first_run: bool) -> Option<&'static str> {
    let (target, exe) = (platform::target()?, std::env::current_exe().ok()?);
    let ours = platform::command(&exe);
    let what = fix(platform::read(&target).as_deref(), &ours, first_run)?;
    match platform::write(&target, Some(&ours)) {
        Ok(()) => Some(what),
        Err(_) => Some("could not write the sign-in start"),
    }
}

/// What a host start does to the entry it found: re-point one that starts another exe, or add one
/// on the first run. None leaves it as it is.
fn fix(stored: Option<&OsStr>, ours: &OsStr, first_run: bool) -> Option<&'static str> {
    match stored {
        Some(stored) if same(stored, ours) => None,
        Some(_) => Some("pointed the sign-in start at this Hangar"),
        None if first_run => Some("turned the sign-in start on for a new data folder"),
        None => None,
    }
}

/// Windows paths ignore case, and so do macOS's usual volumes.
fn same(a: &OsStr, b: &OsStr) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// The Run key's value: the key it lives in, and how it is read and written.
#[cfg(windows)]
mod platform {
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows::core::PCWSTR;

    use super::BACKGROUND;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "Hangar";

    /// The key the value lives in; None when this profile cannot start with Windows.
    pub fn target() -> Option<String> {
        let set = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        match set("HANGAR_RUN_KEY") {
            Some(key) => Some(key),
            None if set("HANGAR_DATA_DIR").is_some() => None,
            None => Some(RUN_KEY.into()),
        }
    }

    /// `"<exe>" --background`, quoted for paths with spaces.
    pub fn command(exe: &Path) -> OsString {
        let mut command = OsString::from("\"");
        command.push(exe);
        command.push("\" ");
        command.push(BACKGROUND);
        command
    }

    pub fn read(key: &str) -> Option<OsString> {
        use std::os::windows::ffi::OsStringExt;
        let (key, name) = (wide(key), wide(VALUE));
        let mut data = [0u16; 1024];
        let mut size = (data.len() * 2) as u32;
        // SAFETY: both strings are NUL-terminated, and `size` is the byte size of `data`.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        (status == ERROR_SUCCESS).then(|| OsString::from_wide(&data[..(size as usize / 2).saturating_sub(1)]))
    }

    /// Writes `command` to the value, or deletes it when None.
    pub fn write(key: &str, command: Option<&OsStr>) -> io::Result<()> {
        let (key, name) = (wide(key), wide(VALUE));
        let status = match command {
            Some(command) => {
                let data = wide(command);
                // SAFETY: the strings are NUL-terminated and `data` holds the byte count passed.
                unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        PCWSTR(key.as_ptr()),
                        PCWSTR(name.as_ptr()),
                        REG_SZ.0,
                        Some(data.as_ptr().cast()),
                        (data.len() * 2) as u32,
                    )
                }
            }
            // SAFETY: both strings are NUL-terminated.
            None => {
                match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr())) } {
                    ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                    status => status,
                }
            }
        };
        check(status)
    }

    fn check(status: WIN32_ERROR) -> io::Result<()> {
        if status == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(status.0 as i32)) }
    }

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain([0]).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Registry::RegDeleteKeyW;

        #[test]
        fn the_command_quotes_the_exe_and_starts_in_the_background() {
            let exe = Path::new(r"C:\Program Files\Hangar\Hangar.exe");
            assert_eq!(command(exe), r#""C:\Program Files\Hangar\Hangar.exe" --background"#);
        }

        #[test]
        fn the_value_round_trips_in_a_scratch_key() {
            // A scratch key, so the real Run key is never touched.
            let key = format!(r"Software\HangarTest-{}\Run", std::process::id());
            let ours = command(Path::new(r"C:\Apps\Hangar\Hangar.exe"));
            assert_eq!(read(&key), None);
            write(&key, Some(&ours)).unwrap();
            assert_eq!(read(&key), Some(ours));
            write(&key, None).unwrap();
            assert_eq!(read(&key), None);
            write(&key, None).unwrap(); // already off
            for key in [key.clone(), key.trim_end_matches(r"\Run").to_string()] {
                // SAFETY: the key name is NUL-terminated.
                check(unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide(&key).as_ptr())) }).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn a_start_repoints_a_moved_exe_and_registers_only_a_new_data_folder() {
        let ours = OsString::from(r#""C:\Apps\Hangar\Hangar.exe" --background"#);
        let moved = OsString::from(r#""D:\Old\Hangar\Hangar.exe" --background"#);
        let shouted = OsString::from(r#""C:\APPS\Hangar\Hangar.exe" --background"#);
        assert_eq!(fix(Some(&ours), &ours, true), None);
        assert_eq!(fix(Some(&shouted), &ours, false), None, "paths ignore case");
        assert!(fix(Some(&moved), &ours, false).is_some(), "a moved exe is followed");
        assert!(fix(None, &ours, true).is_some(), "a new data folder starts at sign-in");
        assert_eq!(fix(None, &ours, false), None, "an existing user who turned it off stays off");
    }
}

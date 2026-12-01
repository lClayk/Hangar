//! Start with Windows: a `Hangar` value in HKCU's Run key starting this Hangar.exe with
//! `--background`, straight to the tray. The registry is the state; nothing is saved besides it.
//!
//! `HANGAR_RUN_KEY` names another key under HKCU to test with. An isolated profile
//! (`HANGAR_DATA_DIR`) without it has no Run key at all: its value would start the default profile,
//! and a test must never register itself.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::PCWSTR;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "Hangar";
/// The flag a sign-in start passes: the host opens no window.
pub const BACKGROUND: &str = "--background";

/// The key the value lives in; None when this profile cannot start with Windows.
fn key() -> Option<String> {
    let set = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    match set("HANGAR_RUN_KEY") {
        Some(key) => Some(key),
        None if set("HANGAR_DATA_DIR").is_some() => None,
        None => Some(RUN_KEY.into()),
    }
}

/// Whether this Hangar starts with Windows; None when it can't (an isolated profile).
pub fn enabled() -> Option<bool> {
    let (key, exe) = (key()?, std::env::current_exe().ok()?);
    Some(read(&key).is_some_and(|stored| same(&stored, &command(&exe))))
}

/// Turns starting with Windows on (for this Hangar.exe) or off.
pub fn set(on: bool) -> io::Result<()> {
    let key =
        key().ok_or_else(|| io::Error::other("an isolated profile (HANGAR_DATA_DIR) cannot start with Windows"))?;
    match on {
        true => write(&key, Some(&command(&std::env::current_exe()?))),
        false => write(&key, None),
    }
}

/// At the host's start: points a value that starts another Hangar.exe (this one moved) at this one,
/// and turns starting with Windows on for a brand-new data folder. Existing users who never had the
/// value stay unregistered. Answers what it did, for the log.
pub fn on_start(first_run: bool) -> Option<&'static str> {
    let (key, exe) = (key()?, std::env::current_exe().ok()?);
    let ours = command(&exe);
    let what = fix(read(&key).as_deref(), &ours, first_run)?;
    match write(&key, Some(&ours)) {
        Ok(()) => Some(what),
        Err(_) => Some("could not write the Run value"),
    }
}

/// What a host start does to the value it found: re-point one that starts another exe, or add one
/// on the first run. None leaves it as it is.
fn fix(stored: Option<&OsStr>, ours: &OsStr, first_run: bool) -> Option<&'static str> {
    match stored {
        Some(stored) if same(stored, ours) => None,
        Some(_) => Some("pointed Start with Windows at this Hangar.exe"),
        None if first_run => Some("turned Start with Windows on for a new data folder"),
        None => None,
    }
}

/// Windows paths ignore case.
fn same(a: &OsStr, b: &OsStr) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// `"<exe>" --background`, quoted for paths with spaces.
fn command(exe: &Path) -> OsString {
    let mut command = OsString::from("\"");
    command.push(exe);
    command.push("\" ");
    command.push(BACKGROUND);
    command
}

fn read(key: &str) -> Option<OsString> {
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
fn write(key: &str, command: Option<&OsStr>) -> io::Result<()> {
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
        None => match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr())) } {
            ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
            status => status,
        },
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
    fn a_start_repoints_a_moved_exe_and_registers_only_a_new_data_folder() {
        let ours = command(Path::new(r"C:\Apps\Hangar\Hangar.exe"));
        let moved = command(Path::new(r"D:\Old\Hangar\Hangar.exe"));
        let shouted = OsString::from(r#""C:\APPS\Hangar\Hangar.exe" --background"#);
        assert_eq!(fix(Some(&ours), &ours, true), None);
        assert_eq!(fix(Some(&shouted), &ours, false), None, "paths ignore case");
        assert!(fix(Some(&moved), &ours, false).is_some(), "a moved exe is followed");
        assert!(fix(None, &ours, true).is_some(), "a new data folder starts with Windows");
        assert_eq!(fix(None, &ours, false), None, "an existing user who turned it off stays off");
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

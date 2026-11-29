//! One Hangar host per data folder. The first launch holds a named mutex and waits on a named
//! event; a later launch sets that event (asking the first to show its window) and exits. The names
//! carry "Hangar" and a hash of the data folder, so isolated profiles (HANGAR_DATA_DIR) get their own
//! host and nothing is shared with Rojo Manager.

use crate::host::{self, Msg};

/// FNV-1a of the data folder.
fn hash() -> u64 {
    let dir = hangar_core::data_dir().unwrap_or_default().to_string_lossy().to_lowercase();
    dir.bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// True when this is the first instance; it then forwards show requests as `Msg::Show`.
pub fn claim() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::HSTRING;

    let hash = hash();
    let (mutex, event) = (format!(r"Local\HangarHost-{hash:016x}"), format!(r"Local\HangarHost-{hash:016x}-show"));
    // SAFETY: plain Win32 calls with owned strings; the handles live for the whole process.
    unsafe {
        let Ok(_mutex) = CreateMutexW(None, true, &HSTRING::from(mutex)) else { return true };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(event)) {
                // This launch came from the person, so it may hand the foreground to the window.
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(handle);
            }
            return false;
        }
        let Ok(handle) = CreateEventW(None, false, false, &HSTRING::from(event)) else { return true };
        let handle = handle.0 as usize;
        std::thread::spawn(move || {
            let handle = HANDLE(handle as *mut _);
            while WaitForSingleObject(handle, INFINITE).0 == 0 {
                host::post(Msg::Show(None));
            }
        });
    }
    true
}

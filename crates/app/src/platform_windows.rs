//! Windows: the host's plain Win32 message loop (the tray icon needs one), woken through a
//! message-only window, and a few process helpers.

use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, SetProcessShutdownParameters, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSW,
};
use windows::core::w;

/// The message window and what to call when it is woken.
static LOOP: OnceLock<(usize, fn())> = OnceLock::new();

/// Set up the loop on this thread; `wake()` then calls `on_wake` on it.
pub fn init(on_wake: fn()) {
    // SAFETY: registers and creates a message-only window owned by this thread.
    let hwnd = unsafe {
        let class = w!("HangarHostLoop");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: class, ..Default::default() });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    };
    let hwnd = hwnd.expect("the message window can be created");
    // As Windows shuts down or signs out, it ends the highest level first, and applications start at
    // 0x280: Hangar saves what lives only in its Studios while they still run (`host::end_session`).
    // SAFETY: a plain call.
    let _ = unsafe { SetProcessShutdownParameters(0x3FF, 0) };
    let _ = LOOP.set((hwnd.0 as usize, on_wake));
}

/// Callable from any thread.
pub fn wake() {
    if let Some((hwnd, _)) = LOOP.get() {
        // SAFETY: the message window lives for the whole process.
        unsafe {
            let _ = PostMessageW(Some(HWND(*hwnd as *mut _)), WM_APP, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg != WM_APP {
        // SAFETY: forwards this window's own message.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if let Some((_, on_wake)) = LOOP.get() {
        on_wake();
    }
    LRESULT(0)
}

/// Run the loop until `quit()`.
pub fn run() {
    let mut msg = MSG::default();
    // SAFETY: the standard message loop on the thread that owns the tray and message windows.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn quit() {
    // SAFETY: ends this thread's message loop.
    unsafe { PostQuitMessage(0) };
}

/// Let another process take the foreground, which this one has or was just given: the window's, or a
/// Studio's the host brings to the front.
pub fn allow_foreground() {
    // SAFETY: plain call.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Whether the window in front belongs to process `pid`.
pub fn in_front(pid: u32) -> bool {
    let mut owner = 0u32;
    // SAFETY: plain calls; a null foreground window gives owner 0.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut owner)) };
    owner == pid
}

/// Blocks until process `pid` exits; true then. False at once when it cannot be waited on (gone
/// already, or not ours to open), so a caller never mistakes a live process for an ended one.
pub fn wait_for_process(pid: u32) -> bool {
    // SAFETY: the handle is checked, waited on, and closed here.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return false };
        let ended = WaitForSingleObject(process, INFINITE) == WAIT_OBJECT_0;
        let _ = CloseHandle(process);
        ended
    }
}

/// Waits up to `timeout` for process `pid` to exit; at once when it is gone already.
pub fn wait_for_exit(pid: u32, timeout: std::time::Duration) {
    // SAFETY: the handle is checked, waited on, and closed here.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return };
        let _ = WaitForSingleObject(process, u32::try_from(timeout.as_millis()).unwrap_or(INFINITE));
        let _ = CloseHandle(process);
    }
}

/// This process's parent: its pid and exe name, for the log. A host started from an agent's
/// shell ends with that shell, which this makes visible.
pub fn parent() -> Option<(u32, String)> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let me = std::process::id();
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let name = |entry: &PROCESSENTRY32W| {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        String::from_utf16_lossy(&entry.szExeFile[..len])
    };
    // SAFETY: the snapshot handle is closed here, and `entry` carries its size.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut processes = Vec::new();
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            processes.push((entry.th32ProcessID, entry.th32ParentProcessID, name(&entry)));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        let parent = processes.iter().find(|(pid, ..)| *pid == me)?.1;
        let found = processes.iter().find(|(pid, ..)| *pid == parent).map(|(_, _, name)| name.clone());
        Some((parent, found.unwrap_or_else(|| "gone".into())))
    }
}

/// Whether Windows' animation effects are on (Settings > Accessibility > Visual effects), read once.
pub fn animations() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let mut on = windows::core::BOOL(1);
        // SAFETY: the call writes one BOOL into `on`.
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&raw mut on).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        read.is_err() || on.as_bool()
    })
}

/// Hands a link (`roblox-studio:...`) to the program registered for it, shown.
pub fn open_link(link: &str) -> std::io::Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::HSTRING;
    // SAFETY: the strings outlive the call, and no owner window is needed.
    let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(link), None, None, SW_SHOWNORMAL) };
    // Anything above 32 is success.
    match result.0 as usize > 32 {
        true => Ok(()),
        false => Err(std::io::Error::other(format!("Windows could not open the link (code {})", result.0 as usize))),
    }
}

/// An error dialog, for when the host cannot start.
pub fn show_error(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    // SAFETY: both strings outlive the call, and no owner window is needed.
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Hangar could not start"), MB_OK | MB_ICONERROR);
    }
}

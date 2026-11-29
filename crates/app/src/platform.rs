//! Windows: the host's plain Win32 message loop (the tray icon needs one), woken through a
//! message-only window, and a few process helpers.

use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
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

/// Let the window process take the foreground, which this process may have just been given.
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

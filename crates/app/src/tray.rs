//! The host's tray icon: Open Hangar and Quit, an "N waiting" entry while approvals wait, and
//! Windows notifications. A left click opens the window; clicking a notification or the waiting
//! entry opens it on the Inbox. The icon is Hangar's Gate glyph, white on a dark taskbar and black
//! on a light one.

use std::cell::Cell;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetSystemMetricsForDpi, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_GUID, NIF_INFO, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_DELETE,
    NIM_MODIFY, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, SetWindowSubclass, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{SM_CXSMICON, WM_SETTINGCHANGE};
use windows::core::{PCWSTR, w};

use crate::host::{self, Msg};

/// tray-icon's callback message for its icon, and what it carries when a notification is clicked.
const WM_TRAY_CALLBACK: u32 = 6002;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

pub struct Tray {
    icon: TrayIcon,
    menu: Menu,
    /// "N waiting", at the top of the menu while approvals wait.
    waiting: MenuItem,
    waiting_shown: Cell<bool>,
    guid: u128,
}

/// The icon's identity for Windows, from the executable's path (Windows ties a tray GUID to one
/// path) and Hangar's own seeds, so it never matches another app's.
fn guid() -> u128 {
    let path = std::env::current_exe().unwrap_or_default().to_string_lossy().to_lowercase();
    let fnv = |seed: u64| {
        format!("hangar-tray:{path}")
            .bytes()
            .fold(seed, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
    };
    (u128::from(fnv(0x6a09_e667_f3bc_c908)) << 64) | u128::from(fnv(0xbb67_ae85_84ca_a73b))
}

impl Tray {
    pub fn build() -> Result<Tray, Box<dyn std::error::Error>> {
        let guid = guid();
        // An icon left behind by a crashed run would make adding this GUID again fail.
        shell_notify(guid, None, NIM_DELETE, |_| {});
        let open = MenuItem::with_id("hangar-open", "Open Hangar", true, None);
        let waiting = MenuItem::with_id("hangar-waiting", "", true, None);
        let menu = Menu::new();
        menu.append(&open)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id("hangar-quit", "Quit", true, None))?;
        let icon = TrayIconBuilder::new()
            .with_id("hangar-tray")
            .with_guid(guid)
            .with_tooltip("Hangar")
            .with_menu(Box::new(menu.clone()))
            .with_icon(glyph()?)
            .build()?;
        // SAFETY: tray-icon's window belongs to this thread and outlives the subclass.
        unsafe {
            let _ = SetWindowSubclass(HWND(icon.window_handle() as *mut _), Some(clicks), 7, 0);
        }
        Ok(Tray { icon, menu, waiting, waiting_shown: Cell::new(false), guid })
    }

    /// Shows how many approvals wait, as a menu entry that opens the Inbox and in the tooltip.
    pub fn set_waiting(&self, waiting: usize) {
        let text = match waiting {
            0 => "Hangar".to_string(),
            count => format!("Hangar: {count} waiting"),
        };
        self.waiting.set_text(format!("{waiting} waiting"));
        if self.waiting_shown.get() != (waiting > 0) {
            let changed =
                if waiting > 0 { self.menu.insert(&self.waiting, 0) } else { self.menu.remove(&self.waiting) };
            match changed {
                Ok(()) => self.waiting_shown.set(waiting > 0),
                Err(error) => eprintln!("Could not update the tray menu: {error}"),
            }
        }
        // tray-icon's set_tooltip leaves out the GUID, which Windows needs to find this icon.
        shell_notify(self.guid, Some(&self.icon), NIM_MODIFY, |data| {
            data.uFlags |= NIF_TIP | NIF_SHOWTIP;
            copy_into(&mut data.szTip, &text);
        });
    }

    /// Loads the glyph again for the taskbar's theme, after it switched between light and dark.
    pub fn update_glyph(&self) {
        if let Err(error) = glyph().and_then(|icon| Ok(self.icon.set_icon(Some(icon))?)) {
            eprintln!("Could not update the tray icon: {error}");
        }
    }

    /// A Windows notification. Quiet hours and Focus are respected.
    pub fn notify(&self, title: &str, text: &str) {
        shell_notify(self.guid, Some(&self.icon), NIM_MODIFY, |data| {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
            copy_into(&mut data.szInfoTitle, title);
            copy_into(&mut data.szInfo, text);
        });
    }
}

/// Watches tray-icon's window for clicks on a notification, which it does not report itself, and
/// for the taskbar switching between light and dark.
unsafe extern "system" fn clicks(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if message == WM_TRAY_CALLBACK && lparam.0 as u32 == NIN_BALLOONUSERCLICK {
        host::post(Msg::NotificationClicked);
    }
    // SAFETY: WM_SETTINGCHANGE's lparam is null or a NUL-terminated string naming what changed.
    if message == WM_SETTINGCHANGE
        && lparam.0 != 0
        && unsafe { PCWSTR(lparam.0 as *const u16).to_string() }.is_ok_and(|area| area == "ImmersiveColorSet")
    {
        host::post(Msg::TaskbarTheme);
    }
    // SAFETY: passes the message on to tray-icon's own procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Routes tray clicks and menu picks to the host. Set once.
pub fn forward_events() {
    TrayIconEvent::set_event_handler(Some(|event| {
        if matches!(event, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) {
            host::post(Msg::Show(None));
        }
    }));
    MenuEvent::set_event_handler(Some(|event: MenuEvent| match event.id.as_ref() {
        "hangar-open" => host::post(Msg::Show(None)),
        "hangar-waiting" => host::post(Msg::ShowWaiting),
        "hangar-quit" => host::post(Msg::Quit),
        _ => {}
    }));
}

/// The glyph's icons in Hangar.exe (hangar.rc), each holding every tray size drawn on whole pixels.
const GLYPH_WHITE: u16 = 2;
const GLYPH_BLACK: u16 = 3;

/// The glyph for the taskbar's theme, at the size Windows draws tray icons: 16 px at 100% scale,
/// 24 at 150%, 32 at 200%.
fn glyph() -> Result<tray_icon::Icon, Box<dyn std::error::Error>> {
    let id = if light_taskbar() { GLYPH_BLACK } else { GLYPH_WHITE };
    // SAFETY: plain calls. The host is not DPI aware, so this thread asks as an aware one for a
    // moment, which gives the real system DPI instead of 96.
    let size = unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem());
        SetThreadDpiAwarenessContext(previous);
        u32::try_from(size).unwrap_or(16).max(16)
    };
    Ok(tray_icon::Icon::from_resource(id, Some((size, size)))?)
}

/// Whether the taskbar uses Windows' light theme. Dark when the setting is missing.
fn light_taskbar() -> bool {
    let mut light = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `light` and `size` outlive the call, and `size` holds the buffer's length.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    };
    read.is_ok() && light != 0
}

/// Shell_NotifyIconW on the icon with this GUID.
fn shell_notify(
    guid: u128,
    tray: Option<&TrayIcon>,
    message: NOTIFY_ICON_MESSAGE,
    fill: impl FnOnce(&mut NOTIFYICONDATAW),
) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(tray.map_or(std::ptr::null_mut(), |tray| tray.window_handle() as *mut _)),
        uFlags: NIF_GUID,
        guidItem: windows::core::GUID::from_u128(guid),
        ..Default::default()
    };
    fill(&mut data);
    // SAFETY: `data` is fully initialized and outlives the call.
    unsafe {
        let _ = Shell_NotifyIconW(message, &data);
    }
}

/// Copy `text` into a fixed UTF-16 buffer, cut to fit and NUL-terminated.
fn copy_into(buffer: &mut [u16], text: &str) {
    let units: Vec<u16> = text.encode_utf16().take(buffer.len() - 1).collect();
    buffer[..units.len()].copy_from_slice(&units);
    buffer[units.len()] = 0;
}

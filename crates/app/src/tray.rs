//! The host's tray icon: Open Hangar and Quit, an "N waiting" entry while approvals wait, and
//! Windows notifications. A left click opens the window; clicking a notification or the waiting
//! entry opens it on the Inbox.

use std::cell::Cell;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_GUID, NIF_INFO, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_DELETE,
    NIM_MODIFY, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, SetWindowSubclass, Shell_NotifyIconW,
};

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
            .with_icon(tray_icon::Icon::from_rgba(mark(), SIZE, SIZE)?)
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

/// Watches tray-icon's window for clicks on a notification, which it does not report itself.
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

const SIZE: u32 = 32;

/// Hangar's mark, drawn here so the host needs no image files: a white rounded square with a
/// hangar's arch cut out of it.
fn mark() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Rounded square from 2 to 30 with radius 7.
            let (cx, cy) = (fx.clamp(9., 23.), fy.clamp(9., 23.));
            let edge = 7. - ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let square = (edge + 0.5).clamp(0., 1.);
            // The arch: a half disc on a box, open at the bottom.
            let arch_edge =
                if fy >= 17. { 7.5 - (fx - 16.).abs() } else { 7.5 - ((fx - 16.).powi(2) + (fy - 17.).powi(2)).sqrt() };
            let arch = if fy > 26. { 0. } else { (arch_edge + 0.5).clamp(0., 1.) };
            let alpha = (square * (1. - arch) * 255.) as u8;
            pixels.extend_from_slice(&[255, 255, 255, alpha]);
        }
    }
    pixels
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

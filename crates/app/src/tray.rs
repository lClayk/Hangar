//! The host's tray icon (the menu bar icon on macOS): Open Hangar and Quit, an "N waiting" entry
//! while approvals wait, a "Hidden Studios (N)" submenu while lane Studios are hidden, and system
//! notifications. On Windows a left click opens the window and clicking a notification opens it on
//! the Inbox; on macOS any click opens the menu, as menu bar icons do. The waiting entry opens the
//! Inbox. The icon is Hangar's Gate glyph: on Windows white on a dark taskbar and black on a light
//! one, on macOS a template image the menu bar colors itself.

use std::cell::Cell;

use std::cell::RefCell;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::host::{self, Msg};

pub struct Tray {
    icon: TrayIcon,
    menu: Menu,
    /// "N waiting", at the top of the menu while approvals wait.
    waiting: MenuItem,
    waiting_shown: Cell<bool>,
    /// "Hidden Studios (N)", under Open Hangar while lane Studios are hidden, and what it lists.
    hidden: Submenu,
    hidden_shown: RefCell<Vec<String>>,
    #[cfg(windows)]
    guid: u128,
}

impl Tray {
    pub fn build() -> Result<Tray, Box<dyn std::error::Error>> {
        let open = MenuItem::with_id("hangar-open", "Open Hangar", true, None);
        let waiting = MenuItem::with_id("hangar-waiting", "", true, None);
        let menu = Menu::new();
        menu.append(&open)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id("hangar-quit", "Quit", true, None))?;
        let (hidden, hidden_shown) = (Submenu::with_id("hangar-hidden", "", true), RefCell::new(Vec::new()));
        let builder =
            TrayIconBuilder::new().with_id("hangar-tray").with_tooltip("Hangar").with_menu(Box::new(menu.clone()));
        #[cfg(windows)]
        {
            let guid = win::guid();
            // An icon left behind by a crashed run would make adding this GUID again fail.
            win::shell_notify(guid, None, windows::Win32::UI::Shell::NIM_DELETE, |_| {});
            let icon = builder.with_guid(guid).with_icon(win::glyph()?).build()?;
            win::watch(&icon);
            Ok(Tray { icon, menu, waiting, waiting_shown: Cell::new(false), hidden, hidden_shown, guid })
        }
        #[cfg(target_os = "macos")]
        {
            let icon = builder.with_icon_templated(glyph()?).build()?;
            Ok(Tray { icon, menu, waiting, waiting_shown: Cell::new(false), hidden, hidden_shown })
        }
    }

    /// Shows how many approvals wait, as a menu entry that opens the Inbox, and the hidden lane
    /// Studios (`hidden`, their labels), as a submenu that shows them; both counts go in the tooltip.
    pub fn set_status(&self, waiting: usize, hidden: &[String]) {
        let mut parts = Vec::new();
        if waiting > 0 {
            parts.push(format!("{waiting} waiting"));
        }
        if !hidden.is_empty() {
            parts.push(format!("{} hidden", hidden.len()));
        }
        let text = match parts.is_empty() {
            true => "Hangar".to_string(),
            false => format!("Hangar: {}", parts.join(", ")),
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
        if let Err(error) = self.set_hidden(hidden) {
            eprintln!("Could not update the tray menu: {error}");
        }
        // tray-icon's set_tooltip leaves out the GUID, which Windows needs to find this icon.
        #[cfg(windows)]
        win::shell_notify(self.guid, Some(&self.icon), windows::Win32::UI::Shell::NIM_MODIFY, |data| {
            use windows::Win32::UI::Shell::{NIF_SHOWTIP, NIF_TIP};
            data.uFlags |= NIF_TIP | NIF_SHOWTIP;
            win::copy_into(&mut data.szTip, &text);
        });
        #[cfg(target_os = "macos")]
        if let Err(error) = self.icon.set_tooltip(Some(text)) {
            eprintln!("Could not update the tray tooltip: {error}");
        }
    }

    /// Rebuilds the hidden Studio submenu when its list changed: a Studio each, then Show all.
    fn set_hidden(&self, hidden: &[String]) -> Result<(), tray_icon::menu::Error> {
        let mut shown = self.hidden_shown.borrow_mut();
        if shown.as_slice() == hidden {
            return Ok(());
        }
        while self.hidden.remove_at(0).is_some() {}
        if !hidden.is_empty() {
            self.hidden.set_text(format!("Hidden Studios ({})", hidden.len()));
            for (index, label) in hidden.iter().enumerate() {
                self.hidden.append(&MenuItem::with_id(format!("hangar-hidden-{index}"), label, true, None))?;
            }
            if hidden.len() > 1 {
                self.hidden.append(&PredefinedMenuItem::separator())?;
                self.hidden.append(&MenuItem::with_id("hangar-hidden-all", "Show all", true, None))?;
            }
        }
        // Under Open Hangar, which follows the waiting entry while that shows.
        let at = 1 + usize::from(self.waiting_shown.get());
        match (shown.is_empty(), hidden.is_empty()) {
            (true, false) => self.menu.insert(&self.hidden, at)?,
            (false, true) => self.menu.remove(&self.hidden)?,
            _ => {}
        }
        *shown = hidden.to_vec();
        Ok(())
    }

    /// Loads the glyph again for the taskbar's theme, after it switched between light and dark.
    /// The macOS menu bar recolors its template icon itself.
    pub fn update_glyph(&self) {
        #[cfg(windows)]
        if let Err(error) = win::glyph().and_then(|icon| Ok(self.icon.set_icon(Some(icon))?)) {
            eprintln!("Could not update the tray icon: {error}");
        }
    }

    /// A system notification. Quiet hours, Focus and Do Not Disturb are respected.
    pub fn notify(&self, title: &str, text: &str) {
        #[cfg(windows)]
        win::shell_notify(self.guid, Some(&self.icon), windows::Win32::UI::Shell::NIM_MODIFY, |data| {
            use windows::Win32::UI::Shell::{NIF_INFO, NIIF_INFO, NIIF_RESPECT_QUIET_TIME};
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
            win::copy_into(&mut data.szInfoTitle, title);
            win::copy_into(&mut data.szInfo, text);
        });
        #[cfg(target_os = "macos")]
        crate::platform::notify(title, text);
    }
}

/// Routes tray clicks and menu picks to the host. Set once.
pub fn forward_events() {
    TrayIconEvent::set_event_handler(Some(|event| {
        let left =
            matches!(event, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. });
        // On macOS a click opens the menu instead.
        if left && cfg!(windows) {
            host::post(Msg::Show(None));
        }
    }));
    MenuEvent::set_event_handler(Some(|event: MenuEvent| match event.id.as_ref() {
        "hangar-open" => host::post(Msg::Show(None)),
        "hangar-waiting" => host::post(Msg::ShowWaiting),
        "hangar-quit" => host::post(Msg::Quit("Quit")),
        "hangar-hidden-all" => host::post(Msg::ShowHidden(None)),
        id => {
            if let Some(index) = id.strip_prefix("hangar-hidden-").and_then(|index| index.parse().ok()) {
                host::post(Msg::ShowHidden(Some(index)));
            }
        }
    }));
}

/// The black glyph, drawn as a template: macOS keeps only its shape and colors it for the menu bar.
/// The largest size in the icon file, which AppKit scales to the menu bar's height.
#[cfg(target_os = "macos")]
fn glyph() -> Result<tray_icon::Icon, Box<dyn std::error::Error>> {
    let ico = include_bytes!("../assets/brand/tray-black.ico");
    let image = image::load_from_memory_with_format(ico, image::ImageFormat::Ico)?.into_rgba8();
    let (width, height) = image.dimensions();
    Ok(tray_icon::Icon::from_rgba(image.into_raw(), width, height)?)
}

#[cfg(windows)]
mod win {
    use tray_icon::TrayIcon;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    use windows::Win32::UI::Shell::{
        DefSubclassProc, NIF_GUID, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, SetWindowSubclass, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{SM_CXSMICON, WM_ENDSESSION, WM_SETTINGCHANGE};
    use windows::core::{PCWSTR, w};

    use crate::host::{self, Msg};

    /// tray-icon's callback message for its icon, and what it carries when a notification is clicked.
    const WM_TRAY_CALLBACK: u32 = 6002;
    const NIN_BALLOONUSERCLICK: u32 = 0x0405;

    /// The icon's identity for Windows, from the executable's path (Windows ties a tray GUID to one
    /// path) and Hangar's own seeds, so it never matches another app's.
    pub fn guid() -> u128 {
        let path = std::env::current_exe().unwrap_or_default().to_string_lossy().to_lowercase();
        let fnv = |seed: u64| {
            format!("hangar-tray:{path}")
                .bytes()
                .fold(seed, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
        };
        (u128::from(fnv(0x6a09_e667_f3bc_c908)) << 64) | u128::from(fnv(0xbb67_ae85_84ca_a73b))
    }

    /// Watches tray-icon's window for what it does not report itself (see `clicks`).
    pub fn watch(icon: &TrayIcon) {
        // SAFETY: tray-icon's window belongs to this thread and outlives the subclass.
        unsafe {
            let _ = SetWindowSubclass(HWND(icon.window_handle() as *mut _), Some(clicks), 7, 0);
        }
    }

    /// Watches tray-icon's window for clicks on a notification, which it does not report itself, for
    /// the taskbar switching between light and dark, and for Windows ending the session, which ends
    /// the process right after (logged as a clean exit).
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
        if message == WM_ENDSESSION && wparam.0 != 0 {
            crate::log::exit("Windows is ending the session");
        }
        // SAFETY: passes the message on to tray-icon's own procedure.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    /// The glyph's icons in Hangar.exe (hangar.rc), each holding every tray size drawn on whole pixels.
    const GLYPH_WHITE: u16 = 2;
    const GLYPH_BLACK: u16 = 3;

    /// The glyph for the taskbar's theme, at the size Windows draws tray icons: 16 px at 100% scale,
    /// 24 at 150%, 32 at 200%.
    pub fn glyph() -> Result<tray_icon::Icon, Box<dyn std::error::Error>> {
        let id = if light_taskbar() { GLYPH_BLACK } else { GLYPH_WHITE };
        // SAFETY: plain calls. Hangar.exe is per-monitor DPI aware (the manifest GPUI embeds), so
        // this is the real DPI, not 96.
        let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
        let size = u32::try_from(size).unwrap_or(16).max(16);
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
    pub fn shell_notify(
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
    pub fn copy_into(buffer: &mut [u16], text: &str) {
        let units: Vec<u16> = text.encode_utf16().take(buffer.len() - 1).collect();
        buffer[..units.len()].copy_from_slice(&units);
        buffer[units.len()] = 0;
    }
}

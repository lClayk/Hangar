//! The host's tray icon (the menu bar icon on macOS): Open Hangar and Quit, an "N waiting" entry
//! while approvals wait, a "Hidden Studios (N)" submenu while lane Studios are hidden, a "Sync"
//! submenu that starts and stops each place's sync, and system notifications. A dot on the icon
//! says a place's sync needs the user (red) or approvals wait (orange). On Windows a left click
//! opens the window and clicking a notification opens it on the Inbox; on macOS any click opens the
//! menu, as menu bar icons do. The waiting entry opens the Inbox. The icon is Hangar's Gate glyph:
//! on Windows white on a dark taskbar and black on a light one, on macOS a template image the menu
//! bar colors itself.

use std::cell::{Cell, RefCell};

use hangar_core::WorkspaceId;
use image::{Rgba, RgbaImage};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::host::{self, Msg};

/// One place in the Sync submenu.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TrayPlace {
    pub workspace: WorkspaceId,
    pub place: String,
    /// "Lobby", or "MyGame: Lobby" when several games have places.
    pub label: String,
    /// Its sync is not off.
    pub on: bool,
    /// Its sync needs the user: it failed, files did not load, or Studio and the files disagree.
    pub problem: bool,
}

/// What the dot on the icon says, the most urgent first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dot {
    Problem,
    Waiting,
}

impl Dot {
    fn of(waiting: usize, places: &[TrayPlace]) -> Option<Dot> {
        match (places.iter().any(|p| p.problem), waiting > 0) {
            (true, _) => Some(Dot::Problem),
            (false, true) => Some(Dot::Waiting),
            (false, false) => None,
        }
    }

    /// The theme's red and orange.
    fn color(self) -> u32 {
        match self {
            Dot::Problem => 0xeb636b,
            Dot::Waiting => 0xeb863b,
        }
    }
}

/// What the tray shows: the approvals waiting, the hidden lane Studios' labels, and the places.
type Status = (usize, Vec<String>, Vec<TrayPlace>);

pub struct Tray {
    icon: TrayIcon,
    menu: Menu,
    /// "N waiting", at the top of the menu while approvals wait.
    waiting: MenuItem,
    waiting_shown: Cell<bool>,
    /// "Hidden Studios (N)", under Open Hangar while lane Studios are hidden, and what it lists.
    hidden: Submenu,
    hidden_shown: RefCell<Vec<String>>,
    /// "Sync", under the hidden Studios while any game has places: a checked entry per place.
    sync: Submenu,
    sync_shown: RefCell<Vec<(TrayPlace, CheckMenuItem)>>,
    dot: Cell<Option<Dot>>,
    /// What `set_status` last showed, so a change that leaves it the same touches neither the menu
    /// nor the shell.
    status: RefCell<Option<Status>>,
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
        let (sync, sync_shown) = (Submenu::with_id("hangar-sync", "Sync", true), RefCell::new(Vec::new()));
        let builder =
            TrayIconBuilder::new().with_id("hangar-tray").with_tooltip("Hangar").with_menu(Box::new(menu.clone()));
        #[cfg(windows)]
        let (icon, guid) = {
            let guid = win::guid();
            // An icon left behind by a crashed run would make adding this GUID again fail.
            win::shell_notify(guid, None, windows::Win32::UI::Shell::NIM_DELETE, |_| {});
            let icon = builder.with_guid(guid).with_icon(glyph(None)?).build()?;
            win::watch(&icon);
            (icon, guid)
        };
        #[cfg(target_os = "macos")]
        let icon = builder.with_icon_templated(glyph(None)?).build()?;
        Ok(Tray {
            icon,
            menu,
            waiting,
            waiting_shown: Cell::new(false),
            hidden,
            hidden_shown,
            sync,
            sync_shown,
            dot: Cell::new(None),
            status: RefCell::new(None),
            #[cfg(windows)]
            guid,
        })
    }

    /// Shows how many approvals wait, as a menu entry that opens the Inbox; the hidden lane Studios
    /// (`hidden`, their labels), as a submenu that shows them; each place's sync, as a submenu that
    /// starts and stops it; the dot; and the counts in the tooltip.
    pub fn set_status(&self, waiting: usize, hidden: &[String], places: &[TrayPlace]) {
        let status = (waiting, hidden.to_vec(), places.to_vec());
        if self.status.borrow().as_ref() == Some(&status) {
            return;
        }
        *self.status.borrow_mut() = Some(status);
        let problems = places.iter().filter(|p| p.problem).count();
        let parts = [(waiting, "waiting"), (hidden.len(), "hidden"), (problems, "sync needs you")];
        let parts: Vec<String> =
            parts.iter().filter(|(count, _)| *count > 0).map(|(count, what)| format!("{count} {what}")).collect();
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
        if let Err(error) = self.set_hidden(hidden).and_then(|()| self.set_sync(places)) {
            eprintln!("Could not update the tray menu: {error}");
        }
        let dot = Dot::of(waiting, places);
        if self.dot.replace(dot) != dot {
            self.set_glyph();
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

    /// Updates the Sync submenu: its entries in place while the same places show, so a pick in an
    /// open menu still lands; rebuilt when places come or go.
    fn set_sync(&self, places: &[TrayPlace]) -> Result<(), tray_icon::menu::Error> {
        let mut shown = self.sync_shown.borrow_mut();
        let same = |(old, _): &(TrayPlace, CheckMenuItem), new: &TrayPlace| {
            (old.workspace, &old.place, &old.label) == (new.workspace, &new.place, &new.label)
        };
        if shown.len() == places.len() && shown.iter().zip(places).all(|(old, new)| same(old, new)) {
            for ((old, item), new) in shown.iter_mut().zip(places) {
                item.set_text(sync_text(new));
                item.set_checked(new.on);
                *old = new.clone();
            }
            return Ok(());
        }
        while self.sync.remove_at(0).is_some() {}
        let was_empty = shown.is_empty();
        shown.clear();
        for place in places {
            let id = format!("hangar-sync:{}:{}", place.workspace.0, place.place);
            let item = CheckMenuItem::with_id(id, sync_text(place), true, place.on, None);
            self.sync.append(&item)?;
            shown.push((place.clone(), item));
        }
        // Under the hidden Studios, which follow Open Hangar.
        let at = 1 + usize::from(self.waiting_shown.get()) + usize::from(!self.hidden_shown.borrow().is_empty());
        match (was_empty, places.is_empty()) {
            (true, false) => self.menu.insert(&self.sync, at)?,
            (false, true) => self.menu.remove(&self.sync)?,
            _ => {}
        }
        Ok(())
    }

    /// Loads the glyph again for the taskbar's theme, after it switched between light and dark.
    /// The macOS menu bar recolors its template icon itself.
    pub fn update_glyph(&self) {
        #[cfg(windows)]
        self.set_glyph();
    }

    /// Draws the glyph with the current dot.
    fn set_glyph(&self) {
        let icon = glyph(self.dot.get());
        #[cfg(windows)]
        let set = icon.and_then(|icon| Ok(self.icon.set_icon(Some(icon))?));
        #[cfg(target_os = "macos")]
        let set = icon.and_then(|icon| Ok(self.icon.set_icon_templated(Some(icon))?));
        if let Err(error) = set {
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

/// A place's Sync entry: its label, and what is wrong while something is. Menus take `&` as a
/// mnemonic marker, so a literal one doubles.
fn sync_text(place: &TrayPlace) -> String {
    let label = place.label.replace('&', "&&");
    match place.problem {
        true => format!("{label}  (needs you)"),
        false => label,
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
            } else if let Some((workspace, place)) =
                id.strip_prefix("hangar-sync:").and_then(|rest| rest.split_once(':'))
                && let Ok(workspace) = workspace.parse()
            {
                host::post(Msg::ToggleSync(WorkspaceId(workspace), place.to_string()));
            }
        }
    }));
}

/// The glyph at the size the tray draws it, with `dot` in its lower right corner. Windows picks the
/// white or black glyph for the taskbar; macOS keeps only the shapes of its template image.
fn glyph(dot: Option<Dot>) -> Result<tray_icon::Icon, Box<dyn std::error::Error>> {
    #[cfg(windows)]
    let (ico, size) = match win::light_taskbar() {
        true => (&include_bytes!("../assets/brand/tray-black.ico")[..], win::tray_size()),
        false => (&include_bytes!("../assets/brand/tray-white.ico")[..], win::tray_size()),
    };
    // The largest, which AppKit scales to the menu bar's height.
    #[cfg(target_os = "macos")]
    let (ico, size) = (&include_bytes!("../assets/brand/tray-black.ico")[..], 48);
    let mut image = ico_entry(ico, size).ok_or("the tray glyph is unreadable")?;
    if let Some(dot) = dot {
        badge(&mut image, dot.color());
    }
    let (width, height) = image.dimensions();
    Ok(tray_icon::Icon::from_rgba(image.into_raw(), width, height)?)
}

/// The entry of an icon file nearest `size` pixels. Reads the 32-bit bitmaps generate.py writes:
/// a header, then rows of BGRA from the bottom up.
fn ico_entry(ico: &[u8], size: u32) -> Option<RgbaImage> {
    let word = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?));
    let count = usize::from(u16::from_le_bytes(ico.get(4..6)?.try_into().ok()?));
    let entries = (0..count).filter_map(|index| {
        let at = 6 + 16 * index;
        let side = match *ico.get(at)? {
            0 => 256,
            side => u32::from(side),
        };
        let (len, offset) = (word(at + 8)? as usize, word(at + 12)? as usize);
        Some((side, ico.get(offset..offset + len)?))
    });
    let (side, bitmap) = entries.min_by_key(|(side, _)| side.abs_diff(size))?;
    let header = u32::from_le_bytes(bitmap.get(0..4)?.try_into().ok()?) as usize;
    if u16::from_le_bytes(bitmap.get(14..16)?.try_into().ok()?) != 32 {
        return None;
    }
    let pixels = bitmap.get(header..header + (side * side * 4) as usize)?;
    Some(RgbaImage::from_fn(side, side, |x, y| {
        let at = (((side - 1 - y) * side + x) * 4) as usize;
        Rgba([pixels[at + 2], pixels[at + 1], pixels[at], pixels[at + 3]])
    }))
}

/// Draws a dot of `color` in the lower right corner, with a clear ring cut around it so it reads
/// apart from the glyph. Edges are antialiased.
fn badge(image: &mut RgbaImage, color: u32) {
    let side = image.width() as f32;
    let (center, radius, ring) = (side * 0.765, side * 0.22, side * 0.0625);
    let [_, r, g, b] = color.to_be_bytes();
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let distance = ((x as f32 + 0.5 - center).powi(2) + (y as f32 + 0.5 - center).powi(2)).sqrt();
        let fill = (radius - distance + 0.5).clamp(0., 1.);
        let cut = (radius + ring - distance + 0.5).clamp(0., 1.);
        let [pr, pg, pb, pa] = pixel.0;
        // What the cut leaves of the glyph, with the dot over it.
        let left = f32::from(pa) / 255. * (1. - cut);
        let alpha = fill + left * (1. - fill);
        let mix = |glyph: u8, dot: u8| match alpha {
            0. => 0,
            _ => ((f32::from(dot) * fill + f32::from(glyph) * left * (1. - fill)) / alpha).round() as u8,
        };
        pixel.0 = [mix(pr, r), mix(pg, g), mix(pb, b), (alpha * 255.).round() as u8];
    }
}

#[cfg(windows)]
mod win {
    use tray_icon::TrayIcon;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::System::Shutdown::ShutdownBlockReasonCreate;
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
    /// the process right after (logged as a clean exit): its Studios are saved as on Quit first.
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
            // Windows waits for this to return, longer with a reason to show, and only then asks the
            // Studios to close (see `platform::init`).
            // SAFETY: a plain call for this thread's own window.
            let _ = unsafe { ShutdownBlockReasonCreate(hwnd, w!("Saving the Studios it has open")) };
            host::end_session();
            crate::log::exit("Windows is ending the session");
        }
        // SAFETY: passes the message on to tray-icon's own procedure.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    /// The size Windows draws tray icons at: 16 px at 100% scale, 24 at 150%, 32 at 200%. The glyph
    /// files hold each of these drawn on whole pixels.
    pub fn tray_size() -> u32 {
        // SAFETY: plain calls. Hangar.exe is per-monitor DPI aware (the manifest GPUI embeds), so
        // this is the real DPI, not 96.
        let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
        u32::try_from(size).unwrap_or(16).max(16)
    }

    /// Whether the taskbar uses Windows' light theme. Dark when the setting is missing.
    pub fn light_taskbar() -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glyph_reads_at_each_tray_size_and_takes_a_dot() {
        let ico = include_bytes!("../assets/brand/tray-white.ico");
        for size in [16, 20, 24, 32, 40, 48] {
            assert_eq!(ico_entry(ico, size).unwrap().dimensions(), (size, size));
        }
        let mut image = ico_entry(ico, 32).unwrap();
        assert!(image.pixels().any(|p| p.0[3] > 0), "the glyph has a shape");
        badge(&mut image, Dot::Problem.color());
        assert_eq!(image.get_pixel(24, 24).0, [0xeb, 0x63, 0x6b, 255], "the dot's center");
    }
}

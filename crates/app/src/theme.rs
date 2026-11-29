//! Hangar's dark palette: neutral grays where depth comes from slightly lighter layers, never glow.
//! Color shows only status. Colors are 0xRRGGBB; use them as `rgb(theme::PANEL)`.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, px, rgb, rgba};

/// The window, under the sidebar.
pub const FRAME: u32 = 0x141516;
/// The main panel.
pub const PANEL: u32 = 0x171819;
/// Cards on the panel.
pub const CARD: u32 = 0x1b1b1d;
/// Floating panels and menus.
pub const POP: u32 = 0x1b1c1e;
pub const INPUT: u32 = 0x232425;
pub const NAV_ON: u32 = 0x1f2022;
pub const HOVER: u32 = 0x1c1d1f;
pub const BORDER: u32 = 0x252627;
pub const BORDER_2: u32 = 0x2c2d2e;
/// The lighter edge of floating panels.
pub const EDGE: u32 = 0x353638;

pub const TITLE: u32 = 0xe2e4e9;
pub const TEXT: u32 = 0xd0d2d8;
pub const NAV: u32 = 0xc2c4cb;
pub const MUTED: u32 = 0x7d828a;
pub const FAINT: u32 = 0x5d6068;

pub const YELLOW: u32 = 0xf2c94c;
pub const ORANGE: u32 = 0xf2994a;
pub const GREEN: u32 = 0x4cb782;
pub const RED: u32 = 0xeb5757;
pub const VIOLET: u32 = 0x5e6ad2;

pub const FONT: &str = "Segoe UI Variable Text";
pub const MONO: &str = "Cascadia Mono";
pub const TEXT_SM: Pixels = px(12.);
pub const TEXT_BASE: Pixels = px(13.);

/// Dark mode, then the component colors (title bar, window controls, scrollbars) from the tokens.
pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    theme.font_family = FONT.into();
    theme.font_size = TEXT_BASE;
    theme.mono_font_family = MONO.into();
    theme.mono_font_size = TEXT_SM;
    theme.radius = px(6.);
    theme.shadow = false;
    let hsla = |color: u32| -> Hsla { rgb(color).into() };
    let c = &mut theme.colors;
    c.background = hsla(FRAME);
    c.foreground = hsla(MUTED);
    c.border = hsla(BORDER);
    c.title_bar = hsla(FRAME);
    c.title_bar_border = hsla(FRAME);
    c.window_border = hsla(BORDER);
    c.secondary_hover = hsla(INPUT);
    c.secondary_active = hsla(BORDER_2);
    c.secondary_foreground = hsla(TITLE);
    c.danger = hsla(0xc42b1c);
    c.danger_active = hsla(0xa52517);
    c.danger_foreground = hsla(0xffffff);
    c.popover = hsla(POP);
    c.popover_foreground = hsla(TEXT);
    c.scrollbar = Hsla::transparent_black();
    c.scrollbar_thumb = hsla(BORDER_2);
    c.scrollbar_thumb_hover = hsla(EDGE);
    c.selection = rgba(0x5e6ad266).into();
}

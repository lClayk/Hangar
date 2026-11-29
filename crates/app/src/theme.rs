//! Hangar's palettes. Depth comes from layers a shade apart, never glow; color shows only status.
//! Draw with the current palette, `c()`: `rgb(c().panel)`. Colors are 0xRRGGBB.

use std::cell::Cell;

use gpui_kit::component::input::CursorBlink;
use gpui_kit::component::{Theme as ComponentTheme, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, px, rgb, rgba};
use hangar_core::Theme;

pub struct Palette {
    /// The window, under the sidebar.
    pub frame: u32,
    /// The main panel.
    pub panel: u32,
    /// Cards on the panel.
    pub card: u32,
    /// Floating panels and menus.
    pub pop: u32,
    pub input: u32,
    pub nav_on: u32,
    pub hover: u32,
    pub border: u32,
    pub border_2: u32,
    /// The lighter edge of floating panels.
    pub edge: u32,
    pub title: u32,
    pub text: u32,
    pub nav: u32,
    pub muted: u32,
    pub faint: u32,
    pub yellow: u32,
    pub orange: u32,
    pub green: u32,
    pub red: u32,
    pub violet: u32,
}

/// True black and white, with grays only between them.
pub static OBSIDIAN: Palette = Palette {
    frame: 0x000000,
    panel: 0x0a0a0a,
    card: 0x111111,
    pop: 0x141414,
    input: 0x1f1f1f,
    nav_on: 0x1a1a1a,
    hover: 0x141414,
    border: 0x1f1f1f,
    border_2: 0x2a2a2a,
    edge: 0x333333,
    title: 0xffffff,
    text: 0xededed,
    nav: 0xe4e4e4,
    muted: 0xa0a0a0,
    faint: 0x6e6e6e,
    yellow: 0xf5c94c,
    orange: 0xff9f4d,
    green: 0x4fc98a,
    red: 0xf26363,
    violet: 0x7a84f0,
};

/// Soft neutral grays, after Linear's dark theme.
pub static GRAPHITE: Palette = Palette {
    frame: 0x141516,
    panel: 0x171819,
    card: 0x1b1b1d,
    pop: 0x1b1c1e,
    input: 0x232425,
    nav_on: 0x1f2022,
    hover: 0x1c1d1f,
    border: 0x252627,
    border_2: 0x2c2d2e,
    edge: 0x353638,
    title: 0xe2e4e9,
    text: 0xd0d2d8,
    nav: 0xc2c4cb,
    muted: 0x7d828a,
    faint: 0x5d6068,
    yellow: 0xf2c94c,
    orange: 0xf2994a,
    green: 0x4cb782,
    red: 0xeb5757,
    violet: 0x5e6ad2,
};

pub fn palette(theme: Theme) -> &'static Palette {
    match theme {
        Theme::Obsidian => &OBSIDIAN,
        Theme::Graphite => &GRAPHITE,
    }
}

thread_local! {
    static CURRENT: Cell<&'static Palette> = const { Cell::new(&OBSIDIAN) };
}

/// The current palette.
pub fn c() -> &'static Palette {
    CURRENT.get()
}

pub const FONT: &str = "Segoe UI Variable Text";
pub const MONO: &str = "Cascadia Mono";
pub const TEXT_SM: Pixels = px(12.);
pub const TEXT_BASE: Pixels = px(13.);

/// Switches to `theme`, including the component colors (title bar, window controls, scrollbars).
/// The caller redraws.
pub fn apply(theme: Theme, cx: &mut App) {
    let p = palette(theme);
    CURRENT.set(p);
    ComponentTheme::change(ThemeMode::Dark, None, cx);
    let component = ComponentTheme::global_mut(cx);
    component.font_family = FONT.into();
    component.font_size = TEXT_BASE;
    component.mono_font_family = MONO.into();
    component.mono_font_size = TEXT_SM;
    component.radius = px(6.);
    component.shadow = false;
    let hsla = |color: u32| -> Hsla { rgb(color).into() };
    // Inputs draw their text in `foreground` and placeholders in `muted_foreground`; a thin
    // border that lightens a shade on focus, never a glow ring.
    component.focus_ring = false;
    component.cursor_blink = CursorBlink::steady();
    let colors = &mut component.colors;
    colors.background = hsla(p.frame);
    colors.foreground = hsla(p.text);
    colors.muted_foreground = hsla(p.faint);
    colors.input = hsla(p.border_2);
    colors.ring = hsla(p.edge);
    colors.caret = hsla(p.title);
    colors.border = hsla(p.border);
    colors.title_bar = hsla(p.frame);
    colors.title_bar_border = hsla(p.frame);
    colors.window_border = hsla(p.border);
    colors.secondary_hover = hsla(p.input);
    colors.secondary_active = hsla(p.border_2);
    colors.secondary_foreground = hsla(p.title);
    colors.danger = hsla(0xc42b1c);
    colors.danger_active = hsla(0xa52517);
    colors.danger_foreground = hsla(0xffffff);
    colors.popover = hsla(p.pop);
    colors.popover_foreground = hsla(p.text);
    colors.scrollbar = Hsla::transparent_black();
    colors.scrollbar_thumb = hsla(p.border_2);
    colors.scrollbar_thumb_hover = hsla(p.edge);
    colors.selection = rgba(0x7a84f066).into();
}

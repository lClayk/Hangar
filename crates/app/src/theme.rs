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
    /// Raised controls on a surface: the active segment, a focused or hovered pill, menu hover.
    pub input: u32,
    /// The current sidebar row.
    pub nav_on: u32,
    /// Hairlines between rows inside a card; `border` is for outer edges.
    pub divider: u32,
    pub border: u32,
    pub border_2: u32,
    /// The lighter edge of floating panels.
    pub edge: u32,
    /// The border of a focused field or a keyboard-focused control.
    pub focus: u32,
    /// Secondary buttons, keycaps and chips, 0xRRGGBBAA: a light wash that lifts any surface one
    /// step, so one token works on the panel, a card or a dialog. `lift_hover` is a step higher,
    /// `lift_press` a step lower, and `lift_edge` their low-contrast border.
    pub lift: u32,
    pub lift_hover: u32,
    pub lift_press: u32,
    pub lift_edge: u32,
    /// The recessed well of a text field, 0xRRGGBBAA: a shade below any surface.
    pub well: u32,
    pub title: u32,
    pub text: u32,
    pub nav: u32,
    pub muted: u32,
    /// Hints and timestamps only, never something to click.
    pub faint: u32,
    pub yellow: u32,
    pub orange: u32,
    pub green: u32,
    pub red: u32,
    pub violet: u32,
    /// Behind dialogs: true black at this alpha, 0xRRGGBBAA.
    pub scrim: u32,
    /// Selected text, 0xRRGGBBAA.
    pub selection: u32,
}

/// True black and white, with grays only between them.
pub static OBSIDIAN: Palette = Palette {
    frame: 0x000000,
    panel: 0x0b0b0b,
    card: 0x131313,
    pop: 0x1b1b1b,
    input: 0x262626,
    nav_on: 0x1c1c1c,
    divider: 0x1a1a1a,
    border: 0x1f1f1f,
    border_2: 0x2e2e2e,
    edge: 0x3c3c3c,
    focus: 0x5e5e5e,
    lift: 0xffffff0d,
    lift_hover: 0xffffff17,
    lift_press: 0xffffff08,
    lift_edge: 0xffffff14,
    well: 0x00000066,
    title: 0xffffff,
    text: 0xe5e5e5,
    nav: 0xb8b8b8,
    muted: 0x9e9e9e,
    faint: 0x838383,
    yellow: 0xedd15a,
    orange: 0xeb863b,
    green: 0x42c48c,
    red: 0xeb636b,
    violet: 0x8a93f5,
    scrim: 0x000000a6,
    selection: 0xffffff2e,
};

/// Soft neutral grays, after Linear's dark theme.
pub static GRAPHITE: Palette = Palette {
    frame: 0x121315,
    panel: 0x181a1d,
    card: 0x1f2125,
    pop: 0x26292e,
    input: 0x30343b,
    nav_on: 0x23262b,
    divider: 0x25282d,
    border: 0x292c32,
    border_2: 0x373b44,
    edge: 0x484d59,
    focus: 0x6f7687,
    lift: 0xe6e9f00f,
    lift_hover: 0xe6e9f01a,
    lift_press: 0xe6e9f009,
    lift_edge: 0xe6e9f017,
    well: 0x00000040,
    title: 0xf0f1f4,
    text: 0xd8dbe1,
    nav: 0xb4b8c2,
    muted: 0x9ca1ad,
    faint: 0x8a8f9b,
    yellow: 0xebd058,
    orange: 0xea853a,
    green: 0x46c28b,
    red: 0xee6971,
    violet: 0x8c95f5,
    scrim: 0x0000008c,
    selection: 0xd8dbe130,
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

/// Inter, embedded (assets/fonts, SIL OFL; see `load_fonts`), in 400, 500 and 600.
pub const FONT: &str = "Inter";
pub const MONO: &str = "Cascadia Mono";
pub const TEXT_SM: Pixels = px(12.);
pub const TEXT_BASE: Pixels = px(13.);

/// Registers the embedded Inter weights with the text system, once at startup.
pub fn load_fonts(cx: &App) {
    let fonts = [
        include_bytes!("../assets/fonts/Inter-Regular.ttf").as_slice(),
        include_bytes!("../assets/fonts/Inter-Medium.ttf").as_slice(),
        include_bytes!("../assets/fonts/Inter-SemiBold.ttf").as_slice(),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts.map(std::borrow::Cow::Borrowed).to_vec()) {
        eprintln!("Could not load Inter: {error}");
    }
}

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
    colors.ring = hsla(p.focus);
    colors.caret = hsla(p.title);
    colors.border = hsla(p.border);
    colors.title_bar = hsla(p.frame);
    colors.title_bar_border = hsla(p.frame);
    colors.window_border = hsla(p.border);
    colors.secondary_hover = hsla(p.input);
    colors.secondary_active = hsla(p.border_2);
    colors.secondary_foreground = hsla(p.title);
    colors.danger = hsla(p.red);
    colors.danger_active = hsla(p.red);
    colors.danger_foreground = hsla(p.title);
    colors.popover = hsla(p.pop);
    colors.popover_foreground = hsla(p.text);
    colors.scrollbar = Hsla::transparent_black();
    colors.scrollbar_thumb = hsla(p.border_2);
    colors.scrollbar_thumb_hover = hsla(p.edge);
    colors.selection = rgba(p.selection).into();
}

//! Hangar's palettes. Depth comes from layers a shade apart, never glow; color shows only status.
//! Draw with the current palette, `c()`: `rgb(c().panel)`. Colors are 0xRRGGBB, opaque. Themes
//! with a backdrop (`Look`) derive their palette from it, with translucent surfaces: those colors
//! carry a transparency in the top byte (`alpha`), which this module's `rgb` reads. Files that
//! draw import it by name, `use crate::theme::rgb;`, over GPUI's.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use gpui_kit::component::input::CursorBlink;
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::{Theme as ComponentTheme, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, Rgba, WindowAppearance, px, rgba};
use hangar_core::{ColorMode, Settings, Theme};

use crate::backdrop::{self, Backdrop, Picture};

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
    /// The light along a raised surface's top edge (`ui::lit`), 0xRRGGBBAA: cards and the current
    /// segment read as lit from above instead of outlined.
    pub rim: u32,
    /// The recessed well of a text field, 0xRRGGBBAA: a shade below any surface.
    pub well: u32,
    /// A dialog footer's surface, 0xRRGGBBAA: a half step below the dialog.
    pub sunk: u32,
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
    rim: 0xffffff17,
    well: 0x00000066,
    sunk: 0x00000033,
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
    rim: 0xe6e9f01a,
    well: 0x00000040,
    sunk: 0x00000026,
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

/// Graphite's steps in deep blue.
pub static MIDNIGHT: Palette = Palette {
    frame: 0x0e1219,
    panel: 0x131822,
    card: 0x181f2c,
    pop: 0x1d2737,
    input: 0x253146,
    nav_on: 0x1b2433,
    divider: 0x1d2635,
    border: 0x202a3b,
    border_2: 0x2b3950,
    edge: 0x384a69,
    focus: 0x5671a0,
    lift: 0xe8eaee0f,
    lift_hover: 0xe8eaee1a,
    lift_press: 0xe8eaee09,
    lift_edge: 0xe8eaee17,
    rim: 0xe8eaee1a,
    well: 0x00000040,
    sunk: 0x00000026,
    title: 0xf0f1f4,
    text: 0xd7dbe2,
    nav: 0xb0b8c6,
    muted: 0x96a1b3,
    faint: 0x818ea4,
    yellow: 0xebd058,
    orange: 0xea853a,
    green: 0x46c28b,
    red: 0xee6971,
    violet: 0x8c95f5,
    scrim: 0x0000008c,
    selection: 0xd7dbe230,
};

/// Graphite's steps in warm brown.
pub static ESPRESSO: Palette = Palette {
    frame: 0x171310,
    panel: 0x1f1a16,
    card: 0x27221d,
    pop: 0x312a23,
    input: 0x3e352d,
    nav_on: 0x2d2721,
    divider: 0x302922,
    border: 0x352d26,
    border_2: 0x473d34,
    edge: 0x5d5044,
    focus: 0x8f7a67,
    lift: 0xedebe90f,
    lift_hover: 0xedebe91a,
    lift_press: 0xedebe909,
    lift_edge: 0xedebe917,
    rim: 0xedebe91a,
    well: 0x00000040,
    sunk: 0x00000026,
    title: 0xf4f2f0,
    text: 0xe1dcd8,
    nav: 0xc3bab3,
    muted: 0xafa49a,
    faint: 0xa09285,
    yellow: 0xebd058,
    orange: 0xea853a,
    green: 0x46c28b,
    red: 0xee6971,
    violet: 0x8c95f5,
    scrim: 0x0000008c,
    selection: 0xe1dcd830,
};

/// Obsidian in light: neutral grays, near black text.
pub static OBSIDIAN_LIGHT: Palette = Palette {
    frame: 0xdbdbdb,
    panel: 0xe7e7e7,
    card: 0xf2f2f2,
    pop: 0xf9f9f9,
    input: 0xe5e5e5,
    nav_on: 0xcbcbcb,
    divider: 0xe3e3e3,
    border: 0xdedede,
    border_2: 0xd1d1d1,
    edge: 0xbfbfbf,
    focus: 0x808080,
    lift: 0x1f1f1f0f,
    lift_hover: 0x1f1f1f1a,
    lift_press: 0x1f1f1f0a,
    lift_edge: 0x1f1f1f1f,
    rim: 0xffffff73,
    well: 0x00000012,
    sunk: 0x0000000a,
    title: 0x121212,
    text: 0x212121,
    nav: 0x383838,
    muted: 0x525252,
    faint: 0x616161,
    yellow: 0x8a6700,
    orange: 0xae4c08,
    green: 0x11774f,
    red: 0xb92f3a,
    violet: 0x4a54c9,
    scrim: 0x00000059,
    selection: 0x21212126,
};

/// Graphite in light: cool slate.
pub static GRAPHITE_LIGHT: Palette = Palette {
    frame: 0xced3dc,
    panel: 0xdcdfe5,
    card: 0xe9ebef,
    pop: 0xf2f3f5,
    input: 0xdadee4,
    nav_on: 0xbbc2ce,
    divider: 0xd7dbe2,
    border: 0xd1d6de,
    border_2: 0xc2c8d3,
    edge: 0xaeb6c4,
    focus: 0x63789c,
    lift: 0x1a1d230f,
    lift_hover: 0x1a1d231a,
    lift_press: 0x1a1d230a,
    lift_edge: 0x1a1d231f,
    rim: 0xffffff73,
    well: 0x00000012,
    sunk: 0x0000000a,
    title: 0x0f1114,
    text: 0x1d2026,
    nav: 0x303640,
    muted: 0x464f5d,
    faint: 0x535d6e,
    yellow: 0x8a6700,
    orange: 0xae4c08,
    green: 0x11774f,
    red: 0xb92f3a,
    violet: 0x4a54c9,
    scrim: 0x00000059,
    selection: 0x1d202626,
};

/// Midnight in light: pale blue, deep blue text.
pub static MIDNIGHT_LIGHT: Palette = Palette {
    frame: 0xc3d1e7,
    panel: 0xd4deed,
    card: 0xe4eaf4,
    pop: 0xeff3f8,
    input: 0xd2dced,
    nav_on: 0xacbfdd,
    divider: 0xcedaeb,
    border: 0xc7d4e8,
    border_2: 0xb5c6e1,
    edge: 0x9bb3d6,
    focus: 0x3571ca,
    lift: 0x121c2b0f,
    lift_hover: 0x121c2b1a,
    lift_press: 0x121c2b0a,
    lift_edge: 0x121c2b1f,
    rim: 0xffffff73,
    well: 0x00000012,
    sunk: 0x0000000a,
    title: 0x0b1019,
    text: 0x141e2e,
    nav: 0x22344f,
    muted: 0x314b72,
    faint: 0x3a5988,
    yellow: 0x8a6700,
    orange: 0xae4c08,
    green: 0x11774f,
    red: 0xb92f3a,
    violet: 0x4a54c9,
    scrim: 0x00000059,
    selection: 0x141e2e26,
};

/// Espresso in light: warm latte, dark brown text.
pub static ESPRESSO_LIGHT: Palette = Palette {
    frame: 0xe4d5c6,
    panel: 0xebe0d5,
    card: 0xf3ece5,
    pop: 0xf8f4ef,
    input: 0xebdfd4,
    nav_on: 0xd9c4af,
    divider: 0xe9ddd0,
    border: 0xe6d7c9,
    border_2: 0xdecbb8,
    edge: 0xd2b9a0,
    focus: 0xc0803f,
    lift: 0x281f150f,
    lift_hover: 0x281f151a,
    lift_press: 0x281f150a,
    lift_edge: 0x281f151f,
    rim: 0xffffff73,
    well: 0x00000012,
    sunk: 0x0000000a,
    title: 0x18120c,
    text: 0x2c2117,
    nav: 0x4a3826,
    muted: 0x6c5237,
    faint: 0x806142,
    yellow: 0x8a6700,
    orange: 0xae4c08,
    green: 0x11774f,
    red: 0xb92f3a,
    violet: 0x4a54c9,
    scrim: 0x00000059,
    selection: 0x2c211726,
};

/// What a theme draws behind the window.
#[derive(Clone, Copy)]
pub enum Look {
    /// Dark and light, indexed by `shade`.
    Solid([&'static Palette; 2]),
    /// Five colors, top to bottom.
    Gradient([u32; 5]),
    /// A built-in picture, assets/halftone/<name>.jpg (see `backdrop::builtin`).
    Halftone(&'static str),
    /// The user's picture, `Settings::background`.
    Custom,
}

/// Which of a solid theme's palettes `mode` draws now: 0 dark, 1 light. System follows the
/// system's light or dark setting.
pub fn shade(mode: ColorMode, cx: &App) -> usize {
    let light = match mode {
        ColorMode::Dark => false,
        ColorMode::Light => true,
        ColorMode::System => {
            matches!(cx.window_appearance(), WindowAppearance::Light | WindowAppearance::VibrantLight)
        }
    };
    light as usize
}

pub fn look(theme: Theme) -> Look {
    match theme {
        Theme::Obsidian => Look::Solid([&OBSIDIAN, &OBSIDIAN_LIGHT]),
        Theme::Graphite => Look::Solid([&GRAPHITE, &GRAPHITE_LIGHT]),
        Theme::Midnight => Look::Solid([&MIDNIGHT, &MIDNIGHT_LIGHT]),
        Theme::Espresso => Look::Solid([&ESPRESSO, &ESPRESSO_LIGHT]),
        Theme::VioletDaybreak => Look::Gradient([0x1b0d5a, 0x4e27b2, 0xc469cc, 0xf19d9c, 0xb22f68]),
        Theme::PeachSunrise => Look::Gradient([0xc637a0, 0xfb81a2, 0xffdab0, 0xf79d67, 0xc6382a]),
        Theme::LagoonMorning => Look::Gradient([0x256bce, 0x6ccced, 0xcbfaf0, 0x39cdc2, 0x004c8d]),
        Theme::StarRiver => Look::Gradient([0x091131, 0x2c2c84, 0xaca0e5, 0x3b4895, 0x091741]),
        Theme::EmberDusk => Look::Gradient([0x2a0a12, 0x7a1f2b, 0xf2a65a, 0xd9542c, 0x4a0d0d]),
        Theme::SeafoamNoon => Look::Gradient([0x053b3a, 0x1f8f7a, 0xc9f7dc, 0x4cc9a0, 0x08504a]),
        Theme::DuneAfternoon => Look::Gradient([0x6b2a0f, 0xc9672a, 0xfbe3b5, 0xe59a4e, 0x8a3a12]),
        Theme::GlacierMorning => Look::Gradient([0x1c2e4a, 0x5f86b5, 0xe6f1fa, 0x9db8d6, 0x2a3e5c]),
        Theme::OrchidEvening => Look::Gradient([0x3b0a45, 0x9b2c9e, 0xf7c6ec, 0xd167b8, 0x5a0f57]),
        Theme::ForestDawn => Look::Gradient([0x0d2416, 0x2f6b3f, 0xcfe8b0, 0xf2c77a, 0x3a2a12]),
        Theme::AuroraNight => Look::Gradient([0x06121f, 0x0e3b4a, 0x2fbf8f, 0x8a5fd6, 0x140a2e]),
        Theme::CoralTwilight => Look::Gradient([0x0b3b5c, 0x1f8fb0, 0xffd6c2, 0xff7f66, 0x8a1f3a]),
        Theme::Paris => Look::Halftone("paris"),
        Theme::GreatWall => Look::Halftone("great-wall"),
        Theme::Rome => Look::Halftone("rome"),
        Theme::Liberty => Look::Halftone("liberty"),
        Theme::Fuji => Look::Halftone("fuji"),
        Theme::London => Look::Halftone("london"),
        Theme::Dubai => Look::Halftone("dubai"),
        Theme::Berlin => Look::Halftone("berlin"),
        Theme::Custom => Look::Custom,
    }
}

/// `color` (0xRRGGBB) at `opacity`, as a palette color.
pub const fn alpha(color: u32, opacity: f32) -> u32 {
    ((255 - (opacity * 255.) as u32) << 24) | (color & 0xffffff)
}

/// A palette color as GPUI draws it: 0xRRGGBB with an optional transparency in the top byte.
pub fn rgb(color: u32) -> Rgba {
    gpui_kit::rgb(color & 0xffffff).opacity(1. - (color >> 24) as f32 / 255.)
}

fn channels(color: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((color >> shift) & 0xff) as f32)
}

fn pack([r, g, b]: [f32; 3]) -> u32 {
    let byte = |v: f32| v.round().clamp(0., 255.) as u32;
    (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

/// `from` blended toward `to` by `t`, as the GPU blends a layer over another.
pub fn blend(from: u32, to: u32, t: f32) -> u32 {
    let (a, b) = (channels(from), channels(to));
    pack([0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t))
}

/// WCAG relative luminance.
fn luminance(color: u32) -> f32 {
    let linear = |v: f32| {
        let v = v / 255.;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let [r, g, b] = channels(color).map(linear);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG contrast ratio, 1 to 21.
fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The least opacity of `layer` over `under` at which `text` on it reads at `ratio`.
fn cover(layer: u32, under: u32, text: u32, ratio: f32) -> f32 {
    (0..=100).map(|step| step as f32 / 100.).find(|&t| contrast(text, blend(under, layer, t)) >= ratio).unwrap_or(1.)
}

/// The colors a backdrop's palette comes from: its most common vivid hue, at full strength, and
/// its brightest and darkest colors, which text over it must still read against (light text over
/// the brightest in dark mode, dark text over the darkest in light mode).
#[derive(Clone, Copy, Debug)]
pub struct Tint {
    pub hue: u32,
    pub bright: u32,
    pub dark: u32,
}

impl Tint {
    /// Reads `colors`, a backdrop's pixels or gradient, sampled evenly.
    pub fn of(colors: &[u32]) -> Tint {
        // Twelve hue buckets weighted by chroma; the heaviest bucket's average is the hue.
        let mut buckets = [([0f32; 3], 0f32); 12];
        let mut chroma_sum = 0.;
        for &color in colors {
            let [r, g, b] = channels(color);
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            let chroma = (max - min) / 255.;
            chroma_sum += chroma;
            if chroma < 0.08 {
                continue;
            }
            let d = max - min;
            let hue = match () {
                _ if max == r => ((g - b) / d).rem_euclid(6.),
                _ if max == g => (b - r) / d + 2.,
                _ => (r - g) / d + 4.,
            };
            let bucket = &mut buckets[((hue * 2.) as usize).min(11)];
            for (sum, v) in bucket.0.iter_mut().zip([r, g, b]) {
                *sum += v * chroma;
            }
            bucket.1 += chroma;
        }
        let (sum, weight) = buckets.into_iter().fold(([0.; 3], 0.), |best, b| if b.1 > best.1 { b } else { best });
        // A mostly gray backdrop gets a neutral palette.
        let hue = match chroma_sum / colors.len().max(1) as f32 {
            vivid if vivid >= 0.06 && weight > 0. => sum.map(|v| v / weight),
            _ => [128.; 3],
        };
        // Full strength: the brightest channel at 224, keeping hue and saturation.
        let top = hue[0].max(hue[1]).max(hue[2]).max(1.);
        let hue = pack(hue.map(|v| v * 224. / top));
        let mut by_light = colors.to_vec();
        by_light.sort_by(|a, b| luminance(*a).total_cmp(&luminance(*b)));
        let bright = by_light.get(by_light.len() * 19 / 20).copied().unwrap_or(0xffffff);
        let dark = by_light.get(by_light.len() / 20).copied().unwrap_or(0x000000);
        Tint { hue, bright, dark }
    }

    /// The palette over this backdrop, and the veil laid over the backdrop itself. The veil darkens
    /// the backdrop under the sidebar and title bar; the page is a light layer over it and cards a
    /// second one, so the page reads lighter than the frame around it and cards stand out on it.
    /// The veil is dark enough that muted text on a card reads at AA over the backdrop's brightest
    /// part. `light` gives the light variant instead (`light_palette`).
    pub fn palette(self, light: bool) -> (Palette, u32) {
        if light {
            return self.light_palette();
        }
        let hue = self.hue;
        let text = blend(0xededed, hue, 0.06);
        let nav = blend(0xdcdcdc, hue, 0.08);
        let muted = blend(0xbababa, hue, 0.1);
        let faint = blend(0xa0a0a0, hue, 0.12);
        let veil = blend(0x000000, hue, 0.1);
        let on_card = |t: f32| blend(blend(blend(self.bright, veil, t), 0xffffff, PAGE), 0xffffff, CARD);
        let veil_alpha = cover(veil, self.bright, faint, 3.)
            .max((0..=100).map(|step| step as f32 / 100.).find(|&t| contrast(muted, on_card(t)) >= 4.8).unwrap_or(1.))
            .max(0.6);
        let white = |opacity| alpha(0xffffff, opacity);
        let palette = Palette {
            // Ink: the switch knob, text on the primary pill, the check in a checkbox.
            frame: blend(0x000000, hue, 0.07),
            panel: white(PAGE),
            card: white(CARD),
            // Dialogs and menus stay nearly opaque, so the picture never muddies a form.
            pop: alpha(blend(0x000000, hue, 0.16), 0.985),
            input: white(0.1),
            nav_on: white(0.1),
            divider: white(0.08),
            border: white(0.12),
            border_2: white(0.18),
            edge: white(0.22),
            rim: 0xffffff24,
            focus: blend(hue, 0xffffff, 0.45),
            title: 0xffffff,
            text,
            nav,
            muted,
            faint,
            scrim: (blend(0x000000, hue, 0.08) << 8) | 0xb3,
            selection: (blend(hue, 0xffffff, 0.25) << 8) | 0x5c,
            ..OBSIDIAN
        };
        (palette, alpha(veil, veil_alpha))
    }

    /// The light variant of `palette`: a pale veil over the backdrop and dark text, with the page
    /// and cards as white layers. The veil is light enough that muted text on a card, and the
    /// sidebar's text on the frame, read at AA over the backdrop's darkest part.
    fn light_palette(self) -> (Palette, u32) {
        let hue = self.hue;
        let title = blend(0x0f0f0f, hue, 0.08);
        let text = blend(0x1c1c1c, hue, 0.1);
        let nav = blend(0x2e2e2e, hue, 0.12);
        let muted = blend(0x474747, hue, 0.14);
        let faint = blend(0x545454, hue, 0.16);
        let veil = blend(0xffffff, hue, 0.1);
        let on_card = |t: f32| blend(blend(blend(self.dark, veil, t), 0xffffff, LIGHT_PAGE), 0xffffff, LIGHT_CARD);
        let veil_alpha = cover(veil, self.dark, nav, 4.6)
            .max(cover(veil, self.dark, faint, 3.))
            .max((0..=100).map(|step| step as f32 / 100.).find(|&t| contrast(muted, on_card(t)) >= 4.8).unwrap_or(1.))
            .max(0.6);
        let white = |opacity| alpha(0xffffff, opacity);
        let black = |opacity| alpha(0x000000, opacity);
        let palette = Palette {
            frame: blend(0xffffff, hue, 0.12),
            panel: white(LIGHT_PAGE),
            card: white(LIGHT_CARD),
            pop: alpha(blend(0xffffff, hue, 0.05), 0.985),
            input: black(0.06),
            nav_on: black(0.08),
            divider: black(0.07),
            border: black(0.1),
            border_2: black(0.15),
            edge: black(0.2),
            rim: 0xffffff73,
            focus: blend(hue, 0x000000, 0.35),
            title,
            text,
            nav,
            muted,
            faint,
            scrim: (blend(0x000000, hue, 0.08) << 8) | 0x59,
            selection: (blend(hue, 0x000000, 0.2) << 8) | 0x40,
            ..OBSIDIAN_LIGHT
        };
        (palette, alpha(veil, veil_alpha))
    }
}

/// How much lighter than the frame a backdrop theme's page is, and a card on it: white layers.
const PAGE: f32 = 0.06;
const CARD: f32 = 0.06;
/// The same in a light backdrop theme, where the layers lift the page off the pale veil.
const LIGHT_PAGE: f32 = 0.3;
const LIGHT_CARD: f32 = 0.4;

thread_local! {
    static CURRENT: Cell<&'static Palette> = const { Cell::new(&OBSIDIAN) };
    /// Palettes derived for built-in backdrops, made once each per dark or light.
    static DERIVED: RefCell<HashMap<(Theme, bool), &'static Palette>> = RefCell::default();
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

/// A backdrop's palette, dark or `light`, kept for the life of the window: made once per built-in
/// theme and mode, and once per picture the user picks for Custom.
fn derive(theme: Theme, colors: &[u32], light: bool) -> (&'static Palette, u32) {
    let (palette, veil) = Tint::of(colors).palette(light);
    let leak = || -> &'static Palette { Box::leak(Box::new(palette)) };
    let palette = match theme {
        Theme::Custom => leak(),
        _ => DERIVED.with_borrow_mut(|kept| *kept.entry((theme, light)).or_insert_with(leak)),
    };
    (palette, veil)
}

/// Decodes the picture the settings' theme draws, for `apply`; None for other themes, or when it
/// can't be read. Runs on any thread.
pub fn picture(settings: &Settings) -> Option<Picture> {
    match look(settings.theme) {
        Look::Halftone(name) => backdrop::builtin(name),
        Look::Custom => backdrop::custom(settings.background.as_deref()?),
        Look::Solid(_) | Look::Gradient(_) => None,
    }
}

/// Switches to the settings' theme: its palette, its backdrop (Custom's comes from
/// `picture`), and the component colors (title bar, window controls, scrollbars). Without its
/// picture it falls back to Obsidian. The caller redraws.
pub fn apply(settings: &Settings, picture: Option<Picture>, cx: &mut App) {
    let theme = settings.theme;
    // Solid and gradient themes follow the Dark/Light/System switch; pictures always draw dark.
    let light = matches!(look(theme), Look::Solid(_) | Look::Gradient(_)) && shade(settings.mode, cx) == 1;
    let (p, shown) = match look(theme) {
        Look::Solid(modes) => (modes[light as usize], None),
        Look::Gradient(stops) => {
            let (p, veil) = derive(theme, &backdrop::gradient_colors(stops), light);
            (p, Some((Backdrop::Gradient(stops), veil)))
        }
        Look::Halftone(_) | Look::Custom => match picture {
            Some(picture) => {
                let (p, veil) = derive(theme, &picture.colors, false);
                (p, Some((Backdrop::Image(picture.image), veil)))
            }
            None => (&OBSIDIAN, None),
        },
    };
    let backdrop = shown.is_some();
    backdrop::show(shown);
    CURRENT.set(p);
    ComponentTheme::change(if light { ThemeMode::Light } else { ThemeMode::Dark }, None, cx);
    let component = ComponentTheme::global_mut(cx);
    component.font_family = FONT.into();
    component.font_size = TEXT_BASE;
    component.mono_font_family = MONO.into();
    component.mono_font_size = TEXT_SM;
    component.radius = px(6.);
    component.shadow = false;
    let hsla = |color: u32| -> Hsla { rgb(color).into() };
    let clear = Hsla::transparent_black();
    // Inputs draw their text in `foreground` and placeholders in `muted_foreground`; a thin
    // border that lightens a shade on focus, never a glow ring.
    component.focus_ring = false;
    component.cursor_blink = CursorBlink::steady();
    // Long lists (a timeline, Activity, Output) show their scrollbar while the pointer is over them,
    // to drag, not only while they scroll.
    component.scrollbar_mode = ScrollbarMode::Hover;
    let colors = &mut component.colors;
    colors.background = hsla(p.frame);
    colors.foreground = hsla(p.text);
    colors.muted_foreground = hsla(p.faint);
    colors.input = hsla(p.border_2);
    colors.ring = hsla(p.focus);
    colors.caret = hsla(p.title);
    colors.border = hsla(p.border);
    // Over a backdrop the title bar is frame the backdrop shows through.
    colors.title_bar = if backdrop { clear } else { hsla(p.frame) };
    colors.title_bar_border = colors.title_bar;
    colors.window_border = hsla(p.border);
    colors.secondary_hover = hsla(p.input);
    colors.secondary_active = hsla(p.border_2);
    colors.secondary_foreground = hsla(p.title);
    colors.danger = hsla(p.red);
    colors.danger_active = hsla(p.red);
    colors.danger_foreground = hsla(p.title);
    colors.popover = hsla(p.pop);
    colors.popover_foreground = hsla(p.text);
    colors.scrollbar = clear;
    colors.scrollbar_thumb = hsla(p.border_2);
    colors.scrollbar_thumb_hover = hsla(p.edge);
    colors.selection = rgba(p.selection).into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_core::Choice;

    /// Text keeps WCAG AA over the brightest backdrops: on the veiled frame and on a card.
    #[test]
    fn text_reads_over_bright_backdrops() {
        for bright in [0xffffff, 0xffdab0, 0xcbfaf0, 0xf2e6c8] {
            let tint = Tint { hue: 0xe07040, bright, dark: 0x000000 };
            let (p, veil) = tint.palette(false);
            let opacity = |color: u32| 1. - (color >> 24) as f32 / 255.;
            let frame = blend(bright, veil & 0xffffff, opacity(veil));
            assert!(contrast(p.nav, frame) >= 4.5, "nav on {bright:06x}");
            let panel = blend(frame, p.panel & 0xffffff, opacity(p.panel));
            assert!(luminance(panel) > luminance(frame), "the page is lighter than the frame");
            let card = blend(panel, 0xffffff, opacity(p.card));
            assert!(contrast(p.muted, card) >= 4.5, "muted on a card over {bright:06x}");
        }
    }

    /// In light mode, dark text keeps WCAG AA over the darkest backdrops: on the veiled frame and on
    /// a card.
    #[test]
    fn light_text_reads_over_dark_backdrops() {
        for dark in [0x000000, 0x1b0d5a, 0x091131, 0x2a0a12, 0x06121f] {
            let (p, veil) = Tint { hue: 0x6040e0, bright: 0xffffff, dark }.palette(true);
            let opacity = |color: u32| 1. - (color >> 24) as f32 / 255.;
            let frame = blend(dark, veil & 0xffffff, opacity(veil));
            assert!(contrast(p.nav, frame) >= 4.5, "nav on {dark:06x}");
            let panel = blend(frame, 0xffffff, opacity(p.panel));
            let card = blend(panel, 0xffffff, opacity(p.card));
            assert!(contrast(p.muted, card) >= 4.5, "muted on a card over {dark:06x}");
            assert!(luminance(card) > luminance(frame), "cards are lighter than the frame");
        }
    }

    /// Muted text and hints keep AA on the surfaces they sit on, in every solid theme, dark or light.
    #[test]
    fn solid_themes_keep_text_readable() {
        for &theme in Theme::ALL {
            let Look::Solid(modes) = look(theme) else { continue };
            for p in modes {
                for (name, surface) in [("frame", p.frame), ("panel", p.panel), ("card", p.card)] {
                    assert!(contrast(p.muted, surface) >= 4.5, "muted on {name} in {theme:?}");
                }
                assert!(contrast(p.faint, p.card) >= 4.5, "faint on a card in {theme:?}");
                assert!(contrast(p.nav, p.frame) >= 4.5, "sidebar text in {theme:?}");
            }
        }
    }

    #[test]
    fn a_gray_picture_gets_a_neutral_hue() {
        let grays: Vec<u32> = (0..64).map(|v| v * 0x040404).collect();
        let hue = Tint::of(&grays).hue;
        assert_eq!(hue >> 16, hue & 0xff);
    }
}

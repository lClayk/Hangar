//! Hangar's palettes. Depth comes from layers a shade apart, never glow; color shows only status.
//! Draw with the current palette, `c()`: `rgb(c().panel)`. Colors are 0xRRGGBB, opaque. Themes
//! with a backdrop (`Look`) derive their palette from it, with translucent surfaces: those colors
//! carry a transparency in the top byte (`alpha`), which this module's `rgb` reads. Files that
//! draw import it by name, `use crate::theme::rgb;`, over GPUI's.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use gpui_kit::component::input::CursorBlink;
use gpui_kit::component::{Theme as ComponentTheme, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, Rgba, px, rgba};
use hangar_core::{Settings, Theme};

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

/// What a theme draws behind the window.
#[derive(Clone, Copy)]
pub enum Look {
    Solid(&'static Palette),
    /// Five colors, top to bottom.
    Gradient([u32; 5]),
    /// A picture in assets/backgrounds, by name, and where its subject sits (0 to 1 across and
    /// down), which stays in view when the window crops it.
    Image(&'static str, (f32, f32)),
    /// The user's picture, `Settings::background`.
    Custom,
}

pub fn look(theme: Theme) -> Look {
    match theme {
        Theme::Obsidian => Look::Solid(&OBSIDIAN),
        Theme::Graphite => Look::Solid(&GRAPHITE),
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
        Theme::Laurel => Look::Image("laurel", (0.8, 0.2)),
        Theme::Aqueduct => Look::Image("aqueduct", (0.7, 0.8)),
        Theme::Athena => Look::Image("athena", (0., 0.3)),
        Theme::Frieze => Look::Image("frieze", (0.5, 0.8)),
        Theme::Temple => Look::Image("temple", (0.3, 0.6)),
        Theme::Colosseum => Look::Image("colosseum", (1., 0.5)),
        Theme::Nocturne => Look::Image("nocturne", (0.4, 0.6)),
        Theme::Redshift => Look::Image("redshift", (0.5, 0.5)),
        Theme::Ultraviolet => Look::Image("ultraviolet", (0.5, 0.6)),
        Theme::Seal => Look::Image("seal", (0.8, 0.4)),
        Theme::Bridge => Look::Image("bridge", (0.8, 0.4)),
        Theme::Liberty => Look::Image("liberty", (0.1, 0.4)),
        Theme::Gorgon => Look::Image("gorgon", (0.7, 0.4)),
        Theme::SunTemple => Look::Image("sun_temple", (0.25, 0.5)),
        Theme::GreatWave => Look::Image("great_wave", (0.5, 0.6)),
        Theme::HazeRange => Look::Image("haze_range", (0.7, 0.4)),
        Theme::JoshuaTree => Look::Image("joshua_tree", (0.3, 0.6)),
        Theme::Dune => Look::Image("dune", (0.5, 0.5)),
        Theme::Breach => Look::Image("breach", (0.6, 0.5)),
        Theme::GreyWolf => Look::Image("grey_wolf", (0.75, 0.4)),
        Theme::BullElk => Look::Image("bull_elk", (0.6, 0.6)),
        Theme::Earthrise => Look::Image("earthrise", (0.6, 0.4)),
        Theme::FreeFlight => Look::Image("free_flight", (0.7, 0.4)),
        Theme::DeepSpaceDish => Look::Image("deep_space_dish", (0.8, 0.6)),
        Theme::Saturn => Look::Image("saturn", (0.45, 0.35)),
        Theme::Liftoff => Look::Image("liftoff", (0.85, 0.4)),
        Theme::Herakles => Look::Image("herakles", (0.65, 0.4)),
        Theme::Jellyfish => Look::Image("jellyfish", (0.85, 0.35)),
        Theme::SynthGrid => Look::Image("synth_grid", (0.65, 0.5)),
        Theme::Circuit => Look::Image("circuit", (0.7, 0.5)),
        Theme::Nebula => Look::Image("nebula", (0.7, 0.5)),
        Theme::Aurora => Look::Image("aurora", (0.7, 0.5)),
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
/// its brightest color, which text over it must still read against.
#[derive(Clone, Copy, Debug)]
pub struct Tint {
    pub hue: u32,
    pub bright: u32,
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
        Tint { hue, bright }
    }

    /// The palette over this backdrop, and the veil laid over the backdrop itself. The veil keeps
    /// sidebar text at WCAG AA (faint labels at 3:1) on the backdrop's brightest part; panels sit
    /// over it, translucent enough to show the backdrop faintly, opaque enough that muted text
    /// reads at AA.
    pub fn palette(self) -> (Palette, u32) {
        let hue = self.hue;
        let text = blend(0xededed, hue, 0.06);
        let nav = blend(0xdcdcdc, hue, 0.08);
        let muted = blend(0xbababa, hue, 0.1);
        let faint = blend(0xa0a0a0, hue, 0.12);
        let veil = blend(0x000000, hue, 0.1);
        let veil_alpha = cover(veil, self.bright, nav, 4.5).max(cover(veil, self.bright, faint, 3.)).max(0.12);
        let veiled = blend(self.bright, veil, veil_alpha);
        let panel = blend(0x000000, hue, 0.12);
        // Cards add a light layer on the panel, so muted text gets a margin.
        let panel_alpha = cover(panel, veiled, muted, 5.).clamp(0.8, 0.96);
        let white = |opacity| alpha(0xffffff, opacity);
        let palette = Palette {
            // Ink: the switch knob, text on the primary pill, the check in a checkbox.
            frame: blend(0x000000, hue, 0.07),
            panel: alpha(panel, panel_alpha),
            card: white(0.045),
            // Dialogs and menus stay nearly opaque, so the picture never muddies a form.
            pop: alpha(blend(0x000000, hue, 0.16), panel_alpha.max(0.985)),
            input: white(0.1),
            nav_on: white(0.12),
            divider: white(0.07),
            border: white(0.1),
            border_2: white(0.16),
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
}

thread_local! {
    static CURRENT: Cell<&'static Palette> = const { Cell::new(&OBSIDIAN) };
    /// Palettes derived for built-in backdrops, made once each.
    static DERIVED: RefCell<HashMap<Theme, &'static Palette>> = RefCell::default();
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

/// A backdrop's palette, kept for the life of the window: made once per built-in theme, and once
/// per picture the user picks for Custom.
fn derive(theme: Theme, colors: &[u32]) -> (&'static Palette, u32) {
    let (palette, veil) = Tint::of(colors).palette();
    let leak = || -> &'static Palette { Box::leak(Box::new(palette)) };
    let palette = match theme {
        Theme::Custom => leak(),
        _ => DERIVED.with_borrow_mut(|kept| *kept.entry(theme).or_insert_with(leak)),
    };
    (palette, veil)
}

/// Decodes the picture the settings' theme draws, for `apply`; None for other themes, or when it
/// can't be read. Runs on any thread.
pub fn picture(settings: &Settings) -> Option<Picture> {
    match look(settings.theme) {
        Look::Image(name, _) => backdrop::builtin(name),
        Look::Custom => backdrop::custom(settings.background.as_deref()?),
        Look::Solid(_) | Look::Gradient(_) => None,
    }
}

/// Switches to the settings' theme: its palette, its backdrop (a picture theme's comes from
/// `picture`), and the component colors (title bar, window controls, scrollbars). Without its
/// picture it falls back to Obsidian. The caller redraws.
pub fn apply(settings: &Settings, picture: Option<Picture>, cx: &mut App) {
    let theme = settings.theme;
    let pictured = |focus| match picture {
        Some(picture) => {
            backdrop::keep_thumb(&picture);
            let (p, veil) = derive(theme, &picture.colors);
            (p, Some((Backdrop::Image(picture.image, focus), veil)))
        }
        None => (&OBSIDIAN, None),
    };
    let (p, shown) = match look(theme) {
        Look::Solid(p) => (p, None),
        Look::Gradient(stops) => {
            let (p, veil) = derive(theme, &backdrop::gradient_colors(stops));
            (p, Some((Backdrop::Gradient(stops), veil)))
        }
        Look::Image(_, focus) => pictured(focus),
        Look::Custom => pictured((0.5, 0.5)),
    };
    let backdrop = shown.is_some();
    backdrop::show(shown);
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
    let clear = Hsla::transparent_black();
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

    /// Text keeps WCAG AA over the brightest backdrops: on the veiled frame and on a card.
    #[test]
    fn text_reads_over_bright_backdrops() {
        for bright in [0xffffff, 0xffdab0, 0xcbfaf0, 0xf2e6c8] {
            let tint = Tint { hue: 0xe07040, bright };
            let (p, veil) = tint.palette();
            let opacity = |color: u32| 1. - (color >> 24) as f32 / 255.;
            let frame = blend(bright, veil & 0xffffff, opacity(veil));
            assert!(contrast(p.nav, frame) >= 4.5, "nav on {bright:06x}");
            let panel = blend(frame, p.panel & 0xffffff, opacity(p.panel));
            let card = blend(panel, 0xffffff, opacity(p.card));
            assert!(contrast(p.muted, card) >= 4.5, "muted on a card over {bright:06x}");
        }
    }

    #[test]
    fn a_gray_picture_gets_a_neutral_hue() {
        let grays: Vec<u32> = (0..64).map(|v| v * 0x040404).collect();
        let hue = Tint::of(&grays).hue;
        assert_eq!(hue >> 16, hue & 0xff);
    }
}

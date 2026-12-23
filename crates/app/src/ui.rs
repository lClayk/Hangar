//! Hangar's design system: icons, buttons, keycaps, cards and lists, the type scale,
//! fields, toasts and empty states. Pages and overlays build from these, so the look stays in one
//! place.
//!
//! The scale: text 13 (secondary 12, keycaps and tags 11, page titles 24); weights 400 body, 500
//! row titles, buttons and page titles, 600 section headings. Controls are 28 tall (compact 24,
//! fields 32) with radius 6; cards radius 8; floating panels radius 12. Spacing sits on a 4px grid.
//! Hover and press ease (`hot`), never pop. Raised surfaces are a fill step with a `lit` top edge,
//! never an outline; borders are for fields, buttons and floating panels.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{Skill, Status, SyncMode, SyncState, SyncStatus};

use crate::theme::rgb;
use crate::theme::*;
use crate::tips::{Tip, Tipped};

pub fn column_stack() -> Div {
    div().flex().flex_col()
}

pub fn centered_row() -> Div {
    div().flex().items_center()
}

pub fn row_with_gap(gap: f32) -> Div {
    centered_row().gap(px(gap))
}

pub fn column_with_gap(gap: f32) -> Div {
    column_stack().gap(px(gap))
}

/// A child that takes the remaining width and can shrink below its content size.
pub fn flex_cell() -> Div {
    div().flex_1().min_w_0()
}

/// A short eased-out transition, as Linear uses for things appearing. It plays once when its
/// element first renders under a new id, then nothing repaints.
pub fn ease(ms: u64) -> Animation {
    ease_after(0, ms)
}

/// `ease(ms)` starting `delay` ms after its element appears, for parts that follow one another.
pub fn ease_after(delay: u64, ms: u64) -> Animation {
    let start = delay as f32 / (delay + ms) as f32;
    let ease = ease_out_quint();
    Animation::new(span(delay + ms)).with_easing(move |t| ease(((t - start) / (1. - start)).clamp(0., 1.)))
}

/// How long an animation of `ms` takes: no time at all when Windows' animation effects are off.
pub fn span(ms: u64) -> Duration {
    Duration::from_millis(if crate::platform::animations() { ms } else { 1 })
}

// Eased hover and press. Each control the pointer is on, or just left, has a tween of its level
// (0 at rest, 1 hovered, 2 pressed) keyed by its element id. Hover and press events retarget the
// tween and refresh the window; while any tween moves, `end_frame` asks for one more frame, and once
// all have settled nothing repaints. A control that stops rendering drops its tween. Controls in a
// `list` render after `end_frame`, while the window lays out, so a tween lives until a whole frame
// has passed without its control.

/// One control's level, moving from `from` to `to` since `start`.
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    /// The last frame its control rendered in, or it was retargeted.
    seen: u64,
}

impl Tween {
    /// Rising (hover, press) takes 100 ms, settling back 150 ms.
    fn seconds(&self) -> f32 {
        if self.to > self.from { 0.10 } else { 0.15 }
    }

    /// The level now, eased out, and whether it is still moving.
    fn at(&self, now: Instant) -> (f32, bool) {
        let t = now.duration_since(self.start).as_secs_f32() / self.seconds();
        if t >= 1. {
            return (self.to, false);
        }
        let eased = 1. - (1. - t).powi(3);
        (self.from + (self.to - self.from) * eased, true)
    }
}

#[derive(Default)]
struct Hot {
    tweens: HashMap<ElementId, Tween>,
    /// Counts `end_frame` calls.
    frame: u64,
}

thread_local! {
    static HOT: RefCell<Hot> = RefCell::new(Hot::default());
}

/// Starts control `key` easing from where it is toward level `to`.
fn retarget(key: &ElementId, to: f32) {
    HOT.with_borrow_mut(|hot| {
        let now = Instant::now();
        let current = hot.tweens.get(key).map(|t| (t.at(now).0, t.to));
        if current.is_none_or(|(_, target)| target != to) {
            let from = current.map_or(0., |(at, _)| at);
            hot.tweens.insert(key.clone(), Tween { from, to, start: now, seen: hot.frame });
        }
    });
}

/// The eased level of control `key` this frame: 0 at rest, 1 hovered, 2 pressed.
fn level(key: &ElementId) -> f32 {
    HOT.with_borrow_mut(|hot| {
        let frame = hot.frame;
        let Some(tween) = hot.tweens.get_mut(key) else { return 0. };
        tween.seen = frame;
        tween.at(Instant::now()).0
    })
}

/// Call after the window's render: drops tweens of controls that settled at rest or no longer
/// render, and asks for another frame while any still moves.
pub fn end_frame(window: &Window) {
    let moving = HOT.with_borrow_mut(|hot| {
        let now = Instant::now();
        let frame = hot.frame;
        hot.tweens.retain(|_, tween| tween.seen + 1 >= frame && !(tween.to == 0. && !tween.at(now).1));
        hot.frame += 1;
        hot.tweens.values().any(|tween| tween.at(now).1)
    });
    if moving {
        window.request_animation_frame();
    }
}

/// Gives `el` (which has an id) eased hover and press, and returns its level this frame for the
/// caller to color it with `mix`.
pub fn hot(mut el: Stateful<Div>) -> (Stateful<Div>, f32) {
    let Some(key) = el.interactivity().element_id.clone() else { return (el, 0.) };
    let now = level(&key);
    let (hover, down, up, out) = (key.clone(), key.clone(), key.clone(), key);
    let el = el
        .on_hover(move |on, window, _| {
            retarget(&hover, if *on { 1. } else { 0. });
            window.refresh();
        })
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            retarget(&down, 2.);
            window.refresh();
        })
        .on_mouse_up(MouseButton::Left, move |_, window, _| {
            retarget(&up, 1.);
            window.refresh();
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, _| {
            retarget(&out, 0.);
            window.refresh();
        });
    (el, now)
}

/// A color for `level` between its rest, hover and press colors.
pub fn mix(level: f32, [rest, hover, press]: [Rgba; 3]) -> Hsla {
    let lerp = |a: Rgba, b: Rgba, t: f32| Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    };
    if level <= 1. { lerp(rest, hover, level.max(0.)) } else { lerp(hover, press, (level - 1.).min(1.)) }.into()
}

/// `color` (0xRRGGBBAA) with no alpha: the rest state of a fill that fades in.
fn clear(color: u32) -> Rgba {
    Rgba { a: 0., ..rgba(color) }
}

/// A row or control that fades in `fill` (0xRRGGBBAA, a `lift` token) under the pointer and turns
/// `press` while pressed. For clickable list rows and sidebar rows.
pub fn hover_fill(el: Stateful<Div>, fill: u32, press: u32) -> Stateful<Div> {
    let (el, level) = hot(el);
    el.bg(mix(level, [clear(fill), rgba(fill), rgba(press)]))
}

/// A one-line tooltip for `.tip(...)` (see `tips`): `button.tip(tip("Copy"))`. Line breaks in
/// `text` start new lines.
pub fn tip(text: impl Into<SharedString>) -> Tip {
    let text: SharedString = text.into();
    Tip::new(move || div().whitespace_nowrap().child(text.clone()))
}

/// A tooltip for a note of a sentence or two, wrapped at 280 pixels.
pub fn tip_note(text: &'static str) -> Tip {
    Tip::new(move || div().w(px(280.)).py(px(2.)).line_height(px(18.)).child(text))
}

/// A tooltip naming an action on a command line, with the command under it in small monospace.
pub fn tip_command(label: &'static str, command: impl Into<SharedString>) -> Tip {
    let command: SharedString = command.into();
    Tip::new(move || {
        let line = div().font_family(MONO).text_size(px(11.)).text_color(rgb(c().muted)).child(command.clone());
        column_with_gap(2.).max_w(px(420.)).py(px(2.)).child(label).child(line)
    })
}

/// A tooltip with its shortcut as keycaps after the label: `.tip(tip_keys("Search", "Ctrl K"))`.
pub fn tip_keys(label: &'static str, combo: &'static str) -> Tip {
    Tip::new(move || row_with_gap(8.).whitespace_nowrap().child(label).child(keycaps(combo)))
}

/// One key as a keycap, 18 tall with radius 4: "Esc", "K".
pub fn kbd(key: impl Into<SharedString>) -> Div {
    div()
        .h(px(18.))
        .min_w(px(18.))
        .px(px(5.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(rgba(c().lift_edge))
        .bg(rgba(c().lift))
        .font_family(FONT)
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().muted))
        .child(key.into())
}

/// A shortcut as keycaps, one per space-separated key: `keycaps("Ctrl Shift A")`, `keycaps("G O")`.
pub fn keycaps(combo: &str) -> Div {
    row_with_gap(3.).flex_shrink_0().children(combo.split_whitespace().map(|key| kbd(key.to_string())))
}

/// An icon from assets/icons, drawn in `color`: 14 in buttons and rows, 16 in the sidebar and top
/// bars.
pub fn icon(name: &'static str, size: f32, color: u32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_shrink_0().text_color(rgb(color))
}

/// A skill's name, or a stand-in while it has none.
pub fn skill_name(skill: &Skill) -> String {
    if skill.name.is_empty() { "Untitled skill".into() } else { skill.name.clone() }
}

pub fn status_label(status: Status) -> &'static str {
    match status {
        Status::Running => "Running",
        Status::Waiting => "Waiting on you",
        Status::Done => "Done",
        Status::Failed => "Failed",
        Status::Ended => "Ended",
    }
}

/// A segmented control, 28 tall, with no track of its own: only the current option is raised,
/// so a table of them reads as the choices made. Prefer `segmented`, which also slides; fill this
/// one with `segment`s for a control that never needs to.
pub fn segments() -> Div {
    div().relative().flex().flex_shrink_0().p(px(2.)).gap(px(2.)).rounded(px(7.))
}

/// A raised surface's edge: a `rim` hairline inside its top, so it reads as lit from above
/// instead of outlined. Cards and the current segment are a fill step plus this, never a border.
pub fn lit() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(c().rim).into(),
        offset: point(px(0.), px(1.)),
        blur_radius: px(0.),
        spread_radius: px(0.),
        inset: true,
    }]
}

/// One option of a segmented control, raised while it is the current one.
pub fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let (el, level) = hot(div().id(id));
    el.min_w(px(52.))
        .h(px(22.))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(transparent_black())
        .text_size(TEXT_SM)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(on, |d| d.text_color(rgb(c().title)).bg(rgb(c().input)).shadow(lit()))
        .when(!on, |d| {
            d.text_color(mix(level, [rgb(c().muted), rgb(c().text), rgb(c().text)]))
                .bg(mix(level, [clear(c().lift), rgba(c().lift), rgba(c().lift_press)]))
        })
        .child(label.into())
}

thread_local! {
    /// Where each sliding control's segments sat at the last paint, as (left, width) from its
    /// first segment, by control key. Positions don't depend on which one is on, so a click can
    /// slide between them on the next frame.
    static TRACKS: RefCell<HashMap<SharedString, Vec<(f32, f32)>>> = RefCell::new(HashMap::new());
}

/// A segmented control named `key` (unique on the page) holding `items`, each a `segment`, with
/// item `on` current. `slide` is `Hangar::slid(key)`: the item the user just moved from and a
/// sequence number; then the raised thumb slides across (180 ms) instead of jumping. The caller's
/// click handlers call `Hangar::slide_from(key, on)` before making the change.
pub fn segmented(
    key: impl Into<SharedString>,
    items: impl IntoIterator<Item = Stateful<Div>>,
    on: Option<usize>,
    slide: Option<(usize, usize)>,
) -> Div {
    let key: SharedString = key.into();
    let spots = TRACKS.with(|t| t.borrow().get(&key).cloned());
    let moving = slide
        .zip(on)
        .zip(spots)
        .and_then(|(((from, seq), to), spots)| (from != to).then_some((seq, *spots.get(from)?, *spots.get(to)?)));
    let mut row = div().flex().gap(px(2.));
    for (index, item) in items.into_iter().enumerate() {
        // While the thumb slides, the current item stays flat under it.
        let flat = moving.is_some() && on == Some(index);
        row = row
            .child(item.when(flat, |d| d.bg(transparent_black()).border_color(transparent_black()).shadow(Vec::new())));
    }
    let measure = key.clone();
    let row = row.on_children_prepainted(move |bounds, _, _| {
        let Some(first) = bounds.first() else { return };
        let spots: Vec<(f32, f32)> =
            bounds.iter().map(|b| (f32::from(b.origin.x - first.origin.x), f32::from(b.size.width))).collect();
        TRACKS.with(|t| {
            let mut tracks = t.borrow_mut();
            if tracks.get(&measure) != Some(&spots) {
                tracks.insert(measure.clone(), spots);
            }
        });
    });
    segments()
        .gap_0()
        .when_some(moving, |d, (seq, (from_x, from_w), (to_x, to_w))| {
            let thumb = div().absolute().top(px(2.)).h(px(22.)).rounded(px(5.)).bg(rgb(c().input)).shadow(lit());
            d.child(thumb.with_animation(ElementId::NamedInteger(key.clone(), seq as u64), ease(180), move |el, t| {
                el.left(px(2. + from_x + (to_x - from_x) * t)).w(px(from_w + (to_w - from_w) * t))
            }))
        })
        .child(row)
}

/// An on/off switch; when `slide` is set (the user just flipped it) the knob slides across.
pub fn switch(on: bool, slide: Option<ElementId>) -> Div {
    let (width, knob, inset) = (28., 12., 3.);
    let (off_x, on_x) = (inset, width - knob - inset);
    let dot = div()
        .absolute()
        .top(px(inset))
        .left(px(if on { on_x } else { off_x }))
        .size(px(knob))
        .rounded_full()
        .bg(rgb(if on { c().frame } else { c().muted }));
    let track = div().relative().flex_shrink_0().w(px(width)).h(px(knob + inset * 2.)).rounded_full().bg(if on {
        rgb(c().title)
    } else {
        rgba(c().lift_hover)
    });
    match slide {
        Some(id) => {
            let (from, to) = if on { (off_x, on_x) } else { (on_x, off_x) };
            track.child(dot.with_animation(id, ease(220), move |el, t| el.left(px(from + (to - from) * t))))
        }
        None => track.child(dot),
    }
}

/// A settings row: the label and an optional hint on the left, the control on the right.
pub fn setting(label: impl Into<SharedString>, hint: Option<&str>, control: impl IntoElement) -> Div {
    card_row()
        .gap(px(16.))
        .py(px(12.))
        .min_h(px(56.))
        .child(
            column_stack()
                .flex_1()
                .min_w(px(220.))
                .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().text)).child(label.into()))
                .when_some(hint, |d, hint| d.child(meta(hint.to_string()).mt(px(2.)))),
        )
        .child(control)
}

/// A radio circle for picking one of a few rows.
pub fn radio(on: bool) -> Div {
    div()
        .size(px(16.))
        .flex_shrink_0()
        .rounded_full()
        .border(px(1.5))
        .border_color(rgb(if on { c().title } else { c().faint }))
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| d.child(div().size(px(6.)).rounded_full().bg(rgb(c().title))))
}

/// A small dot for a sync's state: a hollow ring while starting, filled once serving (yellow),
/// synced (green) or failing (red). `Hangar::sync_dot` fades it in when the state just changed.
pub fn sync_dot(sync: SyncState) -> Div {
    let dot = div().size(px(7.)).rounded_full();
    let dot = match sync {
        SyncState::Off => dot.bg(rgb(c().faint)),
        SyncState::Starting => dot.border(px(1.5)).border_color(rgb(c().yellow)),
        SyncState::Serving => dot.bg(rgb(c().yellow)),
        SyncState::Connected => dot.bg(rgb(c().green)),
        SyncState::Error => dot.bg(rgb(c().red)),
    };
    centered_row().size(px(16.)).flex_shrink_0().justify_center().child(dot)
}

/// A sync's state in a few words, for its place's mode.
pub fn sync_label(sync: &SyncStatus, mode: &SyncMode) -> String {
    match (sync.state, mode) {
        (_, SyncMode::None) => "No sync".into(),
        (SyncState::Off, _) => "Off".into(),
        (SyncState::Starting, _) => "Starting".into(),
        (SyncState::Serving, SyncMode::Hangar) => "Watching, no Studio synced".into(),
        (SyncState::Serving, _) => match sync.port {
            Some(port) => format!("{} on port {port}", mode.label()),
            None => format!("{} running", mode.label()),
        },
        (SyncState::Connected, SyncMode::Hangar) => format!("Synced, revision {}", sync.revision),
        (SyncState::Connected, _) => match sync.port {
            Some(port) => format!("{} connected on port {port}", mode.label()),
            None => format!("{} connected", mode.label()),
        },
        (SyncState::Error, _) => "Studio cannot sync".into(),
    }
}

/// What a button looks like.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The one light button on a surface: the action you most likely want.
    Primary,
    /// The default: a filled surface a step above its background with a low-contrast border.
    Secondary,
    /// No fill or border until hovered, for toolbars and row actions.
    Ghost,
    /// Something destructive (Delete, Remove, Reset, End session, Deny): secondary, in red.
    Danger,
    /// Can't be clicked right now: sunk into its surface with faint text; give it a tooltip saying why.
    Off,
}

/// A button's fill, border, text and icon colors at rest, hovered and pressed.
struct Look {
    bg: [Rgba; 3],
    border: [Rgba; 3],
    text: [Rgba; 3],
    icon: [Rgba; 3],
}

fn look(tone: Tone) -> Look {
    let p = c();
    let same = |color: Rgba| [color; 3];
    let lift = [rgba(p.lift), rgba(p.lift_hover), rgba(p.lift_press)];
    let edge = [rgba(p.lift_edge), rgba(p.lift_hover), rgba(p.lift_edge)];
    match tone {
        Tone::Primary => Look {
            bg: [rgb(p.title), rgb(p.text), rgb(p.nav)],
            border: [rgb(p.title), rgb(p.text), rgb(p.nav)],
            text: same(rgb(p.frame)),
            icon: same(rgb(p.frame)),
        },
        Tone::Secondary => {
            Look { bg: lift, border: edge, text: same(rgb(p.text)), icon: [rgb(p.muted), rgb(p.text), rgb(p.text)] }
        }
        Tone::Ghost => Look {
            bg: [clear(p.lift_hover), rgba(p.lift_hover), rgba(p.lift)],
            border: same(clear(p.lift_edge)),
            text: [rgb(p.muted), rgb(p.text), rgb(p.text)],
            icon: [rgb(p.muted), rgb(p.title), rgb(p.title)],
        },
        Tone::Danger => Look { bg: lift, border: edge, text: same(rgb(p.red)), icon: same(rgb(p.red)) },
        Tone::Off => Look {
            bg: same(rgba(p.well)),
            border: same(rgba(p.lift_edge)),
            text: same(rgb(p.faint)),
            icon: same(rgb(p.faint)),
        },
    }
}

/// A button, 28 tall with radius 6, in `tone`, with an optional 14px leading icon. Hover lifts it
/// and press dips it, each eased. Inside dialogs, `tab_stop` lets Tab reach it, and it shows
/// keyboard focus with the `focus` border. It never shrinks; give one with a name in its label a
/// `max_w` and the label truncates.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    lead: Option<&'static str>,
) -> Stateful<Div> {
    button_in(id, label, tone, lead, false)
}

/// A compact button, 24 tall with 12px text, for property and table rows (Show, Keep files).
pub fn button_sm(id: impl Into<ElementId>, label: impl Into<SharedString>, tone: Tone) -> Stateful<Div> {
    button_in(id, label, tone, None, true)
}

fn button_in(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    lead: Option<&'static str>,
    compact: bool,
) -> Stateful<Div> {
    let look = look(tone);
    let el = div().id(id);
    let (el, level) = if tone == Tone::Off { (el, 0.) } else { hot(el) };
    let focus = rgb(c().focus);
    let has_lead = lead.is_some();
    let lead = lead.map(|name| {
        svg().path(format!("icons/{name}.svg")).size(px(14.)).flex_shrink_0().text_color(mix(level, look.icon))
    });
    el.flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(if compact { 24. } else { 28. }))
        .px(px(if compact { 8. } else { 10. }))
        .when(has_lead && !compact, |d| d.pl(px(8.)))
        .rounded(px(6.))
        .border_1()
        .border_color(mix(level, look.border))
        .bg(mix(level, look.bg))
        .text_size(if compact { TEXT_SM } else { TEXT_BASE })
        .font_weight(FontWeight::MEDIUM)
        .text_color(mix(level, look.text))
        .when(tone != Tone::Off, |d| d.cursor_pointer())
        .focus_visible(move |s| s.border_color(focus))
        .children(lead)
        .child(div().min_w_0().truncate().child(label.into()))
}

/// Makes a control reachable with Tab, for buttons in dialogs (see `Hangar::on_key`). Enter or
/// Space clicks it while it has focus.
pub fn tab_stop(el: Stateful<Div>) -> Stateful<Div> {
    el.tab_index(0)
}

/// A square ghost button holding an icon of `icon_size` that brightens to `lit` on hover.
pub fn ghost_icon(id: impl Into<ElementId>, name: &'static str, size: f32, icon_size: f32, lit: u32) -> Stateful<Div> {
    let (el, level) = hot(div().id(id));
    el.size(px(size))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .bg(mix(level, [clear(c().lift_hover), rgba(c().lift_hover), rgba(c().lift)]))
        .child(
            svg()
                .path(format!("icons/{name}.svg"))
                .size(px(icon_size))
                .flex_shrink_0()
                .text_color(mix(level, [rgb(c().muted), rgb(lit), rgb(lit)])),
        )
}

/// A 26px square ghost button with a 14px icon and a tooltip, for row and sheet actions. Its glyph
/// brightens on hover, to red for a trash can.
pub fn icon_button(id: impl Into<ElementId>, name: &'static str, hint: impl Into<SharedString>) -> Stateful<Div> {
    let lit = if name == "trash" { c().red } else { c().title };
    ghost_icon(id, name, 26., 14., lit).tip(tip(hint))
}

/// The close button of a sheet (diff, sync, shortcuts): an `icon_button` whose tooltip names Esc.
pub fn close_button(id: impl Into<ElementId>) -> Stateful<Div> {
    ghost_icon(id, "x", 26., 14., c().title).tip(tip_keys("Close", "Esc"))
}

/// A 28px square ghost button with a 16px icon, for the title bar and top bars.
pub fn tool_button(id: impl Into<ElementId>, name: &'static str) -> Stateful<Div> {
    ghost_icon(id, name, 28., 16., c().title)
}

/// A checkbox square for picking several rows.
pub fn check(on: bool) -> Div {
    centered_row()
        .size(px(16.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(4.))
        .border(px(1.5))
        .border_color(rgb(if on { c().title } else { c().faint }))
        .when(on, |d| d.bg(rgb(c().title)).child(icon("check", 12., c().frame)))
}

/// A single-line text field, 32 tall: a well a shade below its surface, with a border that turns
/// `focus` while it has the caret.
pub fn field(state: &Entity<InputState>) -> Input {
    Input::new(state).h(px(32.)).bg(rgba(c().well)).text_size(TEXT_BASE).rounded(px(6.))
}

/// What the line under a dialog field says.
pub enum Note {
    Empty,
    /// Help, in faint.
    Hint(SharedString),
    /// What is wrong with the field, in red, fading in under the failed submit's number.
    Problem(SharedString, usize),
}

/// A dialog field: its label, the control, then one 16px line for a hint or a problem. The line is
/// there even when empty, so a problem appearing never moves the form.
pub fn form_field(label: impl Into<SharedString>, control: impl IntoElement, note: Note) -> Div {
    let line = div().mt(px(4.)).h(px(16.)).min_w_0().truncate().text_size(TEXT_SM).line_height(px(16.));
    let line = match note {
        Note::Empty => line.into_any_element(),
        Note::Hint(text) => line.text_color(rgb(c().faint)).child(text).into_any_element(),
        Note::Problem(text, seq) => line
            .text_color(rgb(c().red))
            .child(text)
            .with_animation(ElementId::NamedInteger("field-problem".into(), seq as u64), ease(140), |el, t| {
                el.opacity(t)
            })
            .into_any_element(),
    };
    column_stack()
        .min_w_0()
        .pb(px(4.))
        .child(meta(label.into()).font_weight(FontWeight::MEDIUM).mb(px(6.)))
        .child(control)
        .child(line)
}

/// The soft, large shadow under floating panels: menus, dialogs, sheets, toasts.
pub fn float_shadow() -> Vec<BoxShadow> {
    vec![drop_shadow(0.28, 2., 6.), drop_shadow(0.42, 12., 40.)]
}

/// A floating surface: a shade above the page with a 1px border and the soft shadow. Radius 12;
/// menus and toasts round to 10.
pub fn floating_surface(el: Div) -> Div {
    el.rounded(px(12.)).border_1().border_color(rgb(c().border_2)).bg(rgb(c().pop)).shadow(float_shadow())
}

/// The deeper shadow under dialogs and sheets, which sit over a dimmed window.
pub fn dialog_shadow() -> Vec<BoxShadow> {
    vec![drop_shadow(0.3, 2., 8.), drop_shadow(0.5, 24., 64.)]
}

/// A black shadow `alpha` opaque, `y` below its element, blurred by `blur`.
fn drop_shadow(alpha: f32, y: f32, blur: f32) -> BoxShadow {
    BoxShadow {
        color: hsla(0., 0., 0., alpha),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// A card one shade lighter than the panel, radius 8, with no border, only its `lit` top edge,
/// for tables and settings: rows are split by `divider` hairlines. Lists of things to click use `list_card` instead.
pub fn card(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    let mut card = card_shell();
    for (index, row) in rows.into_iter().enumerate() {
        card = card.child(div().when(index > 0, |d| d.border_t_1().border_color(rgb(c().divider))).child(row));
    }
    card
}

fn card_shell() -> Div {
    column_stack().rounded(px(8.)).bg(rgb(c().card)).shadow(lit())
}

/// A card row: content laid out left to right with 16px sides.
pub fn card_row() -> Div {
    row_with_gap(10.).px(px(16.)).py(px(10.)).min_h(px(44.))
}

/// A card of rows without hairlines: each row (a `list_row`) is inset 4px from the card's edge and
/// hovers in its own rounded fill.
pub fn list_card(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    card_shell().p(px(4.)).children(rows)
}

/// A row of a `list_card`: 36 tall, radius 6, its content 16px from the card's edge.
pub fn list_row(id: impl Into<ElementId>) -> Stateful<Div> {
    div().id(id).flex().flex_shrink_0().items_center().gap(px(10.)).h(px(36.)).px(px(12.)).rounded(px(6.))
}

/// A `list_row` that does something when clicked: its fill fades in under the pointer.
pub fn link_row(id: impl Into<ElementId>) -> Stateful<Div> {
    hover_fill(list_row(id), c().lift, c().lift_press).cursor_pointer()
}

// The type scale. Page title `h1` 24/500, section `h2` 15/600, row title 13/500, secondary text
// `meta` 12/400 muted, timestamps `time` 12/400 faint. Body text is 13/400 in `text`. The page
// title is the one large text, so it is medium: at its size, semibold would shout.

/// A page heading, only on single-item pages (an agent, a skill, the game).
pub fn h1(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(24.))
        .line_height(px(32.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().title))
        .child(text.into())
}

/// A section heading in the panel.
pub fn h2(text: impl Into<SharedString>) -> Div {
    h2_text(text).mt(px(32.)).mb(px(12.))
}

/// `h2`'s type without its margins: a dialog's or sheet's title.
pub fn h2_text(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(15.))
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c().title))
        .child(text.into())
}

/// A section heading with a faint count after it: "Agents 3".
pub fn h2_count(text: impl Into<SharedString>, count: usize) -> Div {
    h2(text).flex().items_baseline().gap(px(8.)).child(
        div().text_size(TEXT_BASE).font_weight(FontWeight::MEDIUM).text_color(rgb(c().faint)).child(count.to_string()),
    )
}

/// The title of a list row: 13px medium.
pub fn row_title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().text)).child(text.into())
}

/// Secondary text under or beside a row title: 12px muted.
pub fn meta(text: impl Into<SharedString>) -> Div {
    div().text_size(TEXT_SM).text_color(rgb(c().muted)).child(text.into())
}

/// A timestamp ("14 min ago"): 12px faint with tabular figures, so columns of times line up.
pub fn time(text: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .text_size(TEXT_SM)
        .text_color(rgb(c().faint))
        .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
        .child(text.into())
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(c().muted)).child(text.into())
}

/// Monospace text, such as file paths.
pub fn mono(text: impl Into<SharedString>) -> Div {
    div().font_family(MONO).text_size(TEXT_SM).child(text.into())
}

/// A small chip, 20 tall with radius 4 and 11px text, such as a place's sync mode: a wash with no
/// border. Status shows as a dot or text color inside it, never as a fill.
pub fn tag(text: impl Into<SharedString>) -> Div {
    row_with_gap(4.)
        .flex_shrink_0()
        .h(px(20.))
        .px(px(6.))
        .rounded(px(4.))
        .bg(rgba(c().lift_hover))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().muted))
        .child(text.into())
}

/// An empty list's stand-in: one muted line, and the page's one primary action under it when
/// there is one. `empty("No places yet.", Some(button("add", "Add place", Tone::Primary, None)))`.
pub fn empty(line: impl Into<SharedString>, action: Option<Stateful<Div>>) -> Div {
    column_stack().items_start().gap(px(12.)).py(px(4.)).child(muted(line)).children(action)
}

/// The toast `Hangar::toast` shows: a short success note floating bottom center, `bottom` px up
/// (clear of the notice banner while one shows). A long note wraps at 520 px. It rises in once
/// under `seq`, and fades out once `leaving` (its timer ran out); a new one replaces it.
pub fn toast(text: SharedString, seq: usize, leaving: bool, bottom: f32) -> AnyElement {
    let note = floating_surface(div())
        .relative()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_h(px(36.))
        .max_w(px(520.))
        .px(px(12.))
        .py(px(8.))
        .rounded(px(10.))
        .text_color(rgb(c().text))
        .child(icon("check", 14., c().green))
        .child(div().min_w_0().child(text));
    let note = if leaving {
        note.with_animation(ElementId::NamedInteger("toast-out".into(), seq as u64), ease(180), |el, t| {
            el.opacity(1. - t)
        })
        .into_any_element()
    } else {
        note.with_animation(ElementId::NamedInteger("toast-in".into(), seq as u64), ease(160), |el, t| {
            el.opacity(t).top(px(6. * (1. - t)))
        })
        .into_any_element()
    };
    div()
        .absolute()
        .bottom(px(bottom))
        .left_0()
        .right_0()
        .px(px(16.))
        .flex()
        .justify_center()
        .child(note)
        .into_any_element()
}

/// The state of a list that starts with `items` items. It measures every item before it draws, so
/// its scrollbar has the right size from the start. Give such a list no top or bottom padding,
/// which its scrollbar leaves out and so stops short of the end: make the space items, or part of
/// one. Change its items with `splice_list`, so new ones are measured too.
pub fn list_state(items: usize) -> ListState {
    ListState::new(items, ListAlignment::Top, px(300.)).measure_all()
}

/// Replaces `list`'s items in `range` with `count` new ones.
pub fn splice_list(list: &ListState, range: Range<usize>, count: usize) {
    list.splice(range, count);
    // A splice alone leaves new items unmeasured, at no height, until they scroll into view. This
    // forgets no item's height; it makes the next layout measure those that have none.
    list.remeasure_items(0..0);
}

/// Brings a GPUI list's items from `old` to `new`, by key, from item `offset` on (the items
/// before it are the caller's). Long lists draw through `list`, which draws only the rows in
/// view; this keeps its scroll place and measured heights across states. Rows that stay keep their
/// place under the pointer, rows new above the first go in above it, rows that left the front
/// go, and from the first row that differs after them the rest is measured anew.
pub fn sync_list<K: PartialEq>(list: &ListState, offset: usize, old: &[K], new: &[K]) {
    if old == new {
        return;
    }
    let (dropped, added) = match old.first().and_then(|first| new.iter().position(|key| key == first)) {
        Some(added) => (0, added),
        None => match new.first().and_then(|first| old.iter().position(|key| key == first)) {
            Some(dropped) => (dropped, 0),
            // Nothing in common: in one splice, so a pointer on a row goes to the first new one.
            None => return splice_list(list, offset..offset + old.len(), new.len()),
        },
    };
    splice_list(list, offset..offset + dropped, added);
    // The list holds new[..added], then old[dropped..].
    let (old, new) = (&old[dropped..], &new[added..]);
    let same = old.iter().zip(new).take_while(|(old, new)| old == new).count();
    let at = offset + added + same;
    splice_list(list, at..at + old.len() - same, new.len() - same);
}

#[cfg(test)]
mod tests {
    use gpui_kit::{ListAlignment, ListOffset, ListState, px};

    use super::sync_list;

    #[test]
    fn synced_lists_keep_the_row_under_the_pointer() {
        let at = |list: &ListState| list.logical_scroll_top().item_ix;
        // A header item, then rows 0 to 9, scrolled to row 5.
        let list = ListState::new(11, ListAlignment::Top, px(0.));
        let old: Vec<u32> = (0..10).collect();
        list.scroll_to(ListOffset { item_ix: 6, offset_in_item: px(0.) });

        // Two rows left the front and one came at the end: row 5 is still the one in view.
        let new: Vec<u32> = (2..11).collect();
        sync_list(&list, 1, &old, &new);
        assert_eq!((list.item_count(), at(&list)), (10, 4));

        // Two come on top, as Activity's newest events do.
        let newer: Vec<u32> = [20, 21].into_iter().chain(2..11).collect();
        sync_list(&list, 1, &new, &newer);
        assert_eq!((list.item_count(), at(&list)), (12, 6));

        // Nothing in common: the rows start over, from the first.
        sync_list(&list, 1, &newer, &[30, 31, 32]);
        assert_eq!((list.item_count(), at(&list)), (4, 1));
    }
}

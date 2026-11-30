//! Small shared pieces: icons, status glyphs, pill buttons, cards, property rows, the type scale,
//! toasts and empty states. Pages and overlays build from these, so the look stays in one place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{Skill, Status, SyncMode, SyncState, SyncStatus};

use crate::theme::*;

/// A short eased-out transition, as Linear uses for things appearing. It plays once when its
/// element first renders under a new id, then nothing repaints.
pub fn ease(ms: u64) -> Animation {
    Animation::new(Duration::from_millis(ms)).with_easing(ease_out_quint())
}

/// A tooltip builder for `.tooltip(...)`.
pub fn tip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| Tooltip::new(text).build(window, cx)
}

/// A tooltip for text built at render time, such as a key's raw scopes.
pub fn tip_text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// A tooltip with its shortcut after the label, in faint: `.tooltip(tip_keys("Search", "Ctrl K"))`.
pub fn tip_keys(label: &'static str, keys: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| {
        Tooltip::element(move |_, _| {
            div().flex().gap(px(8.)).child(label).child(div().text_color(rgb(c().faint)).child(keys))
        })
        .build(window, cx)
    }
}

/// An icon from assets/icons, drawn in `color`.
pub fn icon(name: &'static str, size: f32, color: u32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_shrink_0().text_color(rgb(color))
}

/// Linear-style status circles: a ring while live, filled once finished.
pub fn status_glyph(status: Status, size: f32) -> Div {
    div().relative().flex_shrink_0().size(px(size)).child(status_fill(status, size))
}

/// A status glyph that fills its parent, drawn for `size`; `View::glyph` scales its parent to
/// swap one status for another.
pub fn status_fill(status: Status, size: f32) -> Div {
    let (color, filled, mark) = match status {
        // Queued is an empty dashed ring: the task exists, no agent has it yet.
        Status::Queued => {
            return div().absolute().inset_0().child(icon("status-queued", size, c().faint).size_full());
        }
        // Running is a ring half filled; Waiting is solid with an alert mark, so it stands out.
        Status::Running => (c().yellow, false, "status-half"),
        Status::Waiting => (c().orange, true, "status-alert"),
        Status::Done => (c().violet, true, "status-check"),
        Status::Failed => (c().red, true, "status-x"),
        Status::Ended => (c().faint, true, "status-x"),
    };
    let inset = relative(1.25 / 16.);
    let shape = div().absolute().top(inset).left(inset).size(relative(13.5 / 16.)).rounded_full();
    div()
        .absolute()
        .inset_0()
        .child(if filled { shape.bg(rgb(color)) } else { shape.border(px(1.75 * size / 16.)).border_color(rgb(color)) })
        .child(icon(mark, size, if filled { c().panel } else { color }).absolute().inset_0().size_full())
}

/// A skill's name, or a stand-in while it has none.
pub fn skill_name(skill: &Skill) -> String {
    if skill.name.is_empty() { "Untitled skill".into() } else { skill.name.clone() }
}

pub fn status_label(status: Status) -> &'static str {
    match status {
        Status::Queued => "Waiting for an agent",
        Status::Running => "Running",
        Status::Waiting => "Waiting on you",
        Status::Done => "Done",
        Status::Failed => "Failed",
        Status::Ended => "Ended",
    }
}

/// The recessed track of a segmented control. Prefer `segmented`, which also slides; fill this
/// one with `segment`s for a control that never needs to.
pub fn segments() -> Div {
    div()
        .relative()
        .flex()
        .flex_shrink_0()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(7.))
        .bg(rgb(c().panel))
        .border_1()
        .border_color(rgb(c().border))
}

/// One option of a segmented control, raised while it is the current one.
pub fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .min_w(px(52.))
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
        .text_color(rgb(if on { c().title } else { c().muted }))
        .when(on, |d| d.bg(rgb(c().input)).border_color(rgb(c().border_2)))
        .when(!on, |d| d.hover(|s| s.text_color(rgb(c().text))).active(|s| s.bg(rgb(c().nav_on))))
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
        row = row.child(item.when(flat, |d| d.bg(transparent_black()).border_color(transparent_black())));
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
            let thumb = div()
                .absolute()
                .top(px(2.))
                .h(px(22.))
                .rounded(px(5.))
                .bg(rgb(c().input))
                .border_1()
                .border_color(rgb(c().border_2));
            d.child(thumb.with_animation(ElementId::NamedInteger(key.clone(), seq as u64), ease(180), move |el, t| {
                el.left(px(2. + from_x + (to_x - from_x) * t)).w(px(from_w + (to_w - from_w) * t))
            }))
        })
        .child(row)
}

/// An on/off switch; when `slide` is set (the user just flipped it) the knob slides across.
pub fn switch(on: bool, slide: Option<ElementId>) -> Div {
    let (width, knob, inset) = (30., 14., 3.);
    let (off_x, on_x) = (inset, width - knob - inset);
    let dot = div()
        .absolute()
        .top(px(inset))
        .left(px(if on { on_x } else { off_x }))
        .size(px(knob))
        .rounded_full()
        .bg(rgb(if on { c().frame } else { c().muted }));
    let track = div().relative().flex_shrink_0().w(px(width)).h(px(knob + inset * 2.)).rounded_full().bg(rgb(if on {
        c().title
    } else {
        c().border_2
    }));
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
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(220.))
                .child(div().text_color(rgb(c().text)).child(label.into()))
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
        .border_color(rgb(if on { c().title } else { c().muted }))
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
    div().size(px(16.)).flex_shrink_0().flex().items_center().justify_center().child(dot)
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
        (SyncState::Connected, _) => format!("Synced, revision {}", sync.revision),
        (SyncState::Error, _) => "Studio cannot sync".into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pill {
    Outline,
    /// The one light button on a surface: the action you most likely want.
    Primary,
    /// Something destructive (Delete, Remove, Reset, End session, Deny): outlined, red text.
    Danger,
}

/// A round button, outlined, light or red, with an optional leading icon. Hover lightens it,
/// press sinks it a shade; `disabled` dims it. Inside dialogs, `tab_stop` lets Tab reach it, and
/// it shows keyboard focus with the `focus` border.
pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Pill,
    lead: Option<&'static str>,
) -> Stateful<Div> {
    let lead_color = match kind {
        Pill::Outline => c().muted,
        Pill::Primary => c().frame,
        Pill::Danger => c().red,
    };
    pill_with(id, label, kind, lead.map(|name| icon(name, 14., lead_color).into_any_element()))
}

/// A `pill` led by any element, such as an icon that swaps in with a fade.
pub fn pill_with(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Pill,
    lead: Option<AnyElement>,
) -> Stateful<Div> {
    let p = c();
    // (background, border, text, hover background, hover border, pressed background)
    let (bg, border, fg, hover, hover_border, press) = match kind {
        Pill::Outline => (None, p.border_2, p.text, p.input, p.edge, p.border_2),
        Pill::Primary => (Some(p.title), p.title, p.frame, p.text, p.text, p.nav),
        Pill::Danger => (None, p.border_2, p.red, p.input, p.edge, p.border_2),
    };
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(6.))
        .h(px(28.))
        .px(px(11.))
        .rounded_full()
        .border_1()
        .border_color(rgb(border))
        .text_size(TEXT_BASE)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(fg))
        .cursor_pointer()
        .when_some(bg, |d, bg| d.bg(rgb(bg)))
        .hover(move |s| s.bg(rgb(hover)).border_color(rgb(hover_border)))
        .active(move |s| s.bg(rgb(press)))
        .focus_visible(move |s| s.border_color(rgb(p.focus)).bg(rgb(if bg.is_some() { p.text } else { p.input })))
        .children(lead)
        .child(label.into())
}

/// A pill that can't be clicked: sunk into the panel with faint text; give it a tooltip saying why.
pub fn disabled(pill: Stateful<Div>) -> Stateful<Div> {
    let p = c();
    pill.bg(rgb(p.panel))
        .border_color(rgb(p.border))
        .text_color(rgb(p.faint))
        .cursor_default()
        .hover(move |s| s.bg(rgb(p.panel)).border_color(rgb(p.border)))
        .active(move |s| s.bg(rgb(p.panel)))
}

/// Makes a control reachable with Tab, for buttons in dialogs (see `Hangar::on_key`). Enter or
/// Space clicks it while it has focus.
pub fn tab_stop(el: Stateful<Div>) -> Stateful<Div> {
    el.tab_index(0)
}

/// A small square icon button for row actions, with a tooltip. Its glyph brightens on hover, to
/// red for a trash can.
pub fn icon_button(id: impl Into<ElementId>, name: &'static str, hint: &'static str) -> Stateful<Div> {
    let lit = if name == "trash" { c().red } else { c().title };
    div()
        .id(id)
        .group("icon-button")
        .flex_shrink_0()
        .p(px(5.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(c().input)))
        .active(|s| s.bg(rgb(c().border_2)))
        .tooltip(tip(hint))
        .child(icon(name, 14., c().muted).group_hover("icon-button", move |s| s.text_color(rgb(lit))))
}

/// A checkbox square for picking several rows.
pub fn check(on: bool) -> Div {
    div()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border(px(1.5))
        .border_color(rgb(if on { c().title } else { c().muted }))
        .when(on, |d| d.bg(rgb(c().title)).child(icon("check", 12., c().frame)))
}

/// A single-line text field: a well a shade below its surface, with a border that turns `focus`
/// while it has the caret.
pub fn field(state: &Entity<InputState>) -> Input {
    Input::new(state).bg(rgb(c().panel)).text_size(TEXT_BASE).rounded(px(6.))
}

/// A multi-line text field, `height` tall: `px(110.)`, or `relative(1.)` to fill its parent.
pub fn text_area(state: &Entity<TextareaState>, height: impl Into<DefiniteLength>) -> Textarea {
    Textarea::new(state).h(height).bg(rgb(c().panel)).text_size(TEXT_BASE).rounded(px(6.))
}

/// A muted label over a form control.
pub fn labeled(label: &'static str, control: impl IntoElement) -> Div {
    div().flex().flex_col().gap(px(6.)).child(meta(label)).child(control)
}

/// A plain round icon button, as the title bar's search and compose.
pub fn round(id: impl Into<ElementId>, name: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(30.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(c().hover)))
        .active(|s| s.bg(rgb(c().border_2)))
        .child(icon(name, 16., c().nav))
}

/// A bordered card one shade lighter than the panel; rows are split by `divider` hairlines.
/// Clickable rows hover in `card_hover`.
pub fn card(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    let mut card = div().flex().flex_col().rounded(px(8.)).border_1().border_color(rgb(c().border)).bg(rgb(c().card));
    for (index, row) in rows.into_iter().enumerate() {
        card = card.child(div().when(index > 0, |d| d.border_t_1().border_color(rgb(c().divider))).child(row));
    }
    card
}

/// A card row: content laid out left to right with Linear's padding.
pub fn card_row() -> Div {
    div().flex().items_center().gap(px(10.)).px(px(16.)).py(px(11.)).min_h(px(44.))
}

// The type scale. Page title `h1` 20/600, section `h2` 14/600, row title 13/500, secondary text
// `meta` 12/400 muted, timestamps `time` 12/400 faint. Body text is 13/400 in `text`.

/// A page heading, only on single-item pages (an agent, a skill, the game).
pub fn h1(text: impl Into<SharedString>) -> Div {
    div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(c().title)).child(text.into())
}

/// A section heading in the panel.
pub fn h2(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(28.))
        .mb(px(10.))
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c().title))
        .child(text.into())
}

/// A section heading with a faint count after it: "Agents 3".
pub fn h2_count(text: impl Into<SharedString>, count: usize) -> Div {
    h2(text)
        .flex()
        .gap(px(6.))
        .child(div().font_weight(FontWeight::NORMAL).text_color(rgb(c().faint)).child(count.to_string()))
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

/// A muted label over a property value, as in the agent page's right column.
pub fn prop(label: &'static str, values: impl IntoIterator<Item = AnyElement>) -> Div {
    div().flex().flex_col().gap(px(8.)).mb(px(22.)).child(meta(label)).children(values)
}

/// A property value with a leading icon or glyph.
pub fn prop_value(lead: impl IntoElement, text: impl Into<SharedString>) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().text))
        .child(lead)
        .child(text.into())
        .into_any_element()
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(c().muted)).child(text.into())
}

/// Monospace text, such as file paths.
pub fn mono(text: impl Into<SharedString>) -> Div {
    div().font_family(MONO).text_size(TEXT_SM).child(text.into())
}

/// A small outlined tag, such as the lane on the Output panel.
pub fn tag(text: impl Into<SharedString>) -> Div {
    div()
        .px(px(5.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(c().border_2))
        .text_size(px(11.))
        .text_color(rgb(c().muted))
        .child(text.into())
}

/// An empty list's stand-in: one muted line, and the page's one primary action under it when
/// there is one. `empty("No places yet.", Some(pill("add", "Add place", Pill::Primary, None)))`.
pub fn empty(line: impl Into<SharedString>, action: Option<Stateful<Div>>) -> Div {
    div().flex().flex_col().items_start().gap(px(12.)).mt(px(12.)).child(muted(line)).children(action)
}

/// The toast `Hangar::toast` shows: a one-line success note floating bottom center. It rises in
/// once under `seq`, and fades out once `leaving` (its timer ran out); a new one replaces it.
pub fn toast(text: SharedString, seq: usize, leaving: bool) -> AnyElement {
    let note = div()
        .relative()
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(32.))
        .px(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(c().edge))
        .bg(rgb(c().pop))
        .shadow_lg()
        .text_size(TEXT_SM)
        .text_color(rgb(c().text))
        .child(icon("check", 14., c().muted))
        .child(text);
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
    div().absolute().bottom(px(16.)).left_0().right_0().flex().justify_center().child(note).into_any_element()
}

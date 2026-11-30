//! Small shared pieces: icons, status glyphs, pill buttons, cards and property rows.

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

/// An icon from assets/icons, drawn in `color`.
pub fn icon(name: &'static str, size: f32, color: u32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_shrink_0().text_color(rgb(color))
}

/// Linear-style status circles: a ring while live, filled once finished.
pub fn status_glyph(status: Status, size: f32) -> Div {
    let (color, filled, mark) = match status {
        // Queued is an empty dashed ring: the task exists, no agent has it yet.
        Status::Queued => {
            return div().flex_shrink_0().size(px(size)).child(icon("status-queued", size, c().faint));
        }
        // Running is a ring half filled; Waiting is solid with an alert mark, so it stands out.
        Status::Running => (c().yellow, false, "status-half"),
        Status::Waiting => (c().orange, true, "status-alert"),
        Status::Done => (c().violet, true, "status-check"),
        Status::Failed => (c().red, true, "status-x"),
        Status::Ended => (c().faint, true, "status-x"),
    };
    let scale = size / 16.;
    let shape = div().absolute().top(px(1.25 * scale)).left(px(1.25 * scale)).size(px(13.5 * scale)).rounded_full();
    div()
        .relative()
        .flex_shrink_0()
        .size(px(size))
        .child(if filled { shape.bg(rgb(color)) } else { shape.border(px(1.75 * scale)).border_color(rgb(color)) })
        .child(icon(mark, size, if filled { c().panel } else { color }).absolute().top_0().left_0())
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

/// The track of a segmented control; fill it with `segment`s.
pub fn segments() -> Div {
    div()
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
        .text_size(TEXT_SM)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .text_color(rgb(if on { c().title } else { c().faint }))
        .when(on, |d| d.bg(rgb(c().input)))
        .when(!on, |d| d.hover(|s| s.text_color(rgb(c().text))).active(|s| s.bg(rgb(c().nav_on))))
        .child(label.into())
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
                .when_some(hint, |d, hint| {
                    d.child(div().mt(px(2.)).text_size(TEXT_SM).text_color(rgb(c().muted)).child(hint.to_string()))
                }),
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

/// A small dot for a place's sync state.
pub fn sync_dot(sync: SyncState) -> Div {
    let color = match sync {
        SyncState::Off => c().faint,
        SyncState::Starting | SyncState::Serving => c().yellow,
        SyncState::Connected => c().green,
        SyncState::Error => c().red,
    };
    div()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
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
}

/// A round button, outlined or light, with an optional leading icon.
pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Pill,
    lead: Option<&'static str>,
) -> Stateful<Div> {
    let (bg, hover, fg) = match kind {
        Pill::Outline => (None, c().input, c().text),
        Pill::Primary => (Some(c().title), c().text, c().frame),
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
        .text_size(TEXT_BASE)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(fg))
        .cursor_pointer()
        .map(|d| match bg {
            Some(bg) => d.bg(rgb(bg)),
            None => d.border_1().border_color(rgb(c().border_2)),
        })
        .hover(move |s| s.bg(rgb(hover)))
        .active(|s| s.opacity(0.75))
        .when_some(lead, |d, name| d.child(icon(name, 14., c().muted)))
        .child(label.into())
}

/// A pill that can't be clicked, dimmed; give it a tooltip saying why.
pub fn disabled(pill: Stateful<Div>) -> Stateful<Div> {
    pill.opacity(0.4).cursor_default()
}

/// A small square icon button for row actions, with a tooltip.
pub fn icon_button(id: impl Into<ElementId>, name: &'static str, hint: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .p(px(5.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(c().input)))
        .active(|s| s.bg(rgb(c().border_2)))
        .tooltip(tip(hint))
        .child(icon(name, 14., c().muted))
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
        .border_color(rgb(if on { c().title } else { c().faint }))
        .when(on, |d| d.bg(rgb(c().title)).child(icon("check", 12., c().frame)))
}

/// A single-line text field in the palette: a thin border that lightens on focus.
pub fn field(state: &Entity<InputState>) -> Input {
    Input::new(state).bg(rgb(c().card)).text_size(TEXT_BASE).rounded(px(6.))
}

/// A multi-line text field, `height` tall.
pub fn text_area(state: &Entity<TextareaState>, height: f32) -> Textarea {
    Textarea::new(state).h(px(height)).bg(rgb(c().card)).text_size(TEXT_BASE).rounded(px(6.))
}

/// A muted label over a form control.
pub fn labeled(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().text_size(TEXT_SM).text_color(rgb(c().muted)).child(label))
        .child(control)
}

/// A round icon button, optionally outlined (the compose button).
pub fn round(id: impl Into<ElementId>, name: &'static str, outlined: bool) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(30.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .when(outlined, |d| d.border_1().border_color(rgb(c().border_2)))
        .hover(|s| s.bg(rgb(c().input)))
        .active(|s| s.bg(rgb(c().border_2)))
        .child(icon(name, 16., c().nav))
}

/// A bordered card one shade lighter than the panel; rows are split by hairlines.
pub fn card(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    let mut card = div().flex().flex_col().rounded(px(8.)).border_1().border_color(rgb(c().border)).bg(rgb(c().card));
    for (index, row) in rows.into_iter().enumerate() {
        card = card.child(div().when(index > 0, |d| d.border_t_1().border_color(rgb(c().border))).child(row));
    }
    card
}

/// A card row: content laid out left to right with Linear's padding.
pub fn card_row() -> Div {
    div().flex().items_center().gap(px(10.)).px(px(16.)).py(px(11.)).min_h(px(44.))
}

/// A page heading in the panel.
pub fn h1(text: impl Into<SharedString>) -> Div {
    div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(c().title)).child(text.into())
}

/// A section heading in the panel.
pub fn h2(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(30.))
        .mb(px(12.))
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c().title))
        .child(text.into())
}

/// A muted label over a property value, as in the agent page's right column.
pub fn prop(label: &'static str, values: impl IntoIterator<Item = AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .mb(px(22.))
        .child(div().text_size(TEXT_SM).text_color(rgb(c().muted)).child(label))
        .children(values)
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

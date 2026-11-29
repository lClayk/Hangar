//! Small shared pieces: icons, status glyphs, pill buttons, cards and property rows.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{Status, Sync};

use crate::theme::*;

/// An icon from assets/icons, drawn in `color`.
pub fn icon(name: &'static str, size: f32, color: u32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_shrink_0().text_color(rgb(color))
}

/// Linear-style status circles: a ring while live, filled once finished.
pub fn status_glyph(status: Status, size: f32) -> Div {
    let (color, filled, mark) = match status {
        Status::Running => (c().yellow, false, "status-half"),
        Status::Waiting => (c().orange, false, "status-pause"),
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
        .child(if filled { shape.bg(rgb(color)) } else { shape.border(px(1.5)).border_color(rgb(color)) })
        .child(icon(mark, size, if filled { c().panel } else { color }).absolute().top_0().left_0())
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
pub fn sync_dot(sync: Sync) -> Div {
    let color = match sync {
        Sync::Off => c().faint,
        Sync::Serving => c().yellow,
        Sync::Connected => c().green,
    };
    div()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
}

pub fn sync_label(sync: Sync) -> &'static str {
    match sync {
        Sync::Off => "Off",
        Sync::Serving => "Serving, no Studio",
        Sync::Connected => "Synced",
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
        .when_some(lead, |d, name| d.child(icon(name, 14., c().muted)))
        .child(label.into())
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

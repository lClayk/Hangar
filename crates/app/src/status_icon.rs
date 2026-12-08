//! Agent status icons: each agent's status as a flat mark in its status color, in the sidebar,
//! lists, menus and its page title. Every status has its own form, so it reads without its color:
//! an agent at work is a ring (Running half filled, Ended dashed), and one that wants you or has
//! finished a solid disc with its mark cut out (Waiting an alert, Done a check, Failed a cross).
//!
//! A status change plays `arrive` once; otherwise icons never move.

use std::time::Duration;

use gpui_kit::*;
use hangar_core::Status;

use crate::theme::c;

/// `status`'s icon file and color.
fn look(status: Status) -> (&'static str, u32) {
    let p = c();
    match status {
        Status::Running => ("icons/agent-running.svg", p.yellow),
        Status::Waiting => ("icons/agent-waiting.svg", p.orange),
        Status::Done => ("icons/agent-done.svg", p.violet),
        Status::Failed => ("icons/agent-failed.svg", p.red),
        Status::Ended => ("icons/agent-ended.svg", p.faint),
    }
}

fn mark(status: Status) -> Svg {
    let (path, color) = look(status);
    svg().path(path).text_color(rgb(color))
}

/// `status`'s icon, `size` px square, still.
pub fn icon(status: Status, size: f32) -> Div {
    div().flex_shrink_0().size(px(size)).child(mark(status).size_full())
}

/// `status`'s icon arriving, once per `seq`: it grows in from 60% as it brightens (its color's
/// alpha, since an icon draws in one color), 260 ms, then it is the still icon.
pub fn arrive(status: Status, size: f32, seq: usize) -> Div {
    let color = look(status).1;
    let icon = mark(status).absolute().with_animation(
        ElementId::NamedInteger("status-in".into(), seq as u64),
        Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
        move |el, t| {
            let s = 0.6 + 0.4 * t;
            let inset = px(size * (1. - s) / 2.);
            let alpha = ((0.15 + 0.85 * t) * 255.).round() as u32;
            el.size(px(size * s)).top(inset).left(inset).text_color(rgba(color << 8 | alpha))
        },
    );
    div().relative().flex_shrink_0().size(px(size)).child(icon)
}

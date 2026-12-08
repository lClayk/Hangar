//! The window's side of app updates and crash notices: the update button at the bottom of the
//! sidebar (only while an update is ready), the popover it opens with each newer release's notes
//! and Restart to update, Settings' Version, Beta updates and Logs rows, and the banner saying the
//! last run or window ended without a clean exit. The host does the checking and installing
//! (`updates.rs`) and sends `UpdateState`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::ago;

use crate::ipc::{ToHost, Unclean};
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::updates::{self, Offer, Phase, UpdateState};
use crate::view::{Hangar, eid};

/// The window's update and crash-notice state, a field of `Hangar`.
#[derive(Default)]
pub struct Updates {
    pub state: UpdateState,
    /// The popover is open; its number, so each opening grows in once.
    pub open: bool,
    seq: usize,
    /// Shown as a banner until dismissed.
    pub unclean: Option<Unclean>,
}

const POPOVER_WIDTH: f32 = 400.;
/// Shown after the version in Settings > About while Hangar is in beta. Empty once it is not.
const STAGE: &str = "beta";

impl Hangar {
    pub fn toggle_updates(&mut self, cx: &mut Context<Self>) {
        self.updates.open = !self.updates.open;
        self.updates.seq += 1;
        cx.notify();
    }

    pub fn close_updates(&mut self, cx: &mut Context<Self>) {
        self.updates.open = false;
        cx.notify();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        self.updates.state.phase = Phase::Installing("Downloading".into());
        self.link.send(&ToHost::InstallUpdate);
        cx.notify();
    }
}

/// The sidebar's update button, an arrow in a circle, while an update is ready.
pub fn sidebar_button(view: &Hangar, cx: &mut Context<Hangar>) -> Option<AnyElement> {
    let newest = view.updates.state.offers.first()?;
    let hint = format!("Hangar {} is ready", newest.version);
    Some(
        ghost_icon("update-button", "update", 28., 16., c().title)
            .when(view.updates.open, |d| d.bg(rgba(c().lift_press)))
            .tip(tip(hint))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_updates(cx)))
            .into_any_element(),
    )
}

/// The update popover over a scrim that closes it, rising from the sidebar's button.
pub fn popover(view: &Hangar, cx: &mut Context<Hangar>) -> Option<AnyElement> {
    let updates = &view.updates;
    if !updates.open || updates.state.offers.is_empty() {
        return None;
    }
    let now = SystemTime::now();
    let mut releases = div().flex().flex_col().gap(px(18.));
    for (index, offer) in updates.state.offers.iter().enumerate() {
        releases = releases.child(release(index, offer, now));
    }
    let panel = floating_surface(div())
        .id("updates")
        .w(px(POPOVER_WIDTH))
        .max_h(view.height * 0.7)
        .flex()
        .flex_col()
        .occlude()
        .child(
            div()
                .px(px(16.))
                .pt(px(14.))
                .pb(px(10.))
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(c().title))
                .child("Update ready"),
        )
        .child(div().id("update-notes").flex_1().min_h_0().overflow_y_scroll().px(px(16.)).pb(px(14.)).child(releases))
        .child(footer(&updates.state.phase, cx))
        .with_animation(eid("updates-in", updates.seq), ease(180), |el, t| el.opacity(t).top(px(8. * (1. - t))));
    // Just above the sidebar's bottom row, where the button is.
    let at = point(px(10.), view.height - px(52.));
    Some(
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("updates-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_updates(cx))),
            )
            .child(anchored().position(at).anchor(Anchor::BottomLeft).snap_to_window_with_margin(px(8.)).child(panel))
            .into_any_element(),
    )
}

/// One release: "0.3.0 · 3 h ago", its notes, and the link comparing it with the one before.
fn release(index: usize, offer: &Offer, now: SystemTime) -> Div {
    let when = offer.published.map(|secs| ago(UNIX_EPOCH + Duration::from_secs(secs), now));
    let mut notes = div().flex().flex_col().gap(px(6.)).mt(px(8.));
    for note in updates::notes(&offer.notes) {
        let mut text = note.bold.clone();
        if !note.bold.is_empty() && !note.text.is_empty() {
            text.push(' ');
        }
        text.push_str(&note.text);
        let bold = HighlightStyle {
            color: Some(rgb(c().title).into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let line = StyledText::new(text).with_highlights([(0..note.bold.len(), bold)]);
        notes = notes.child(
            div()
                .flex()
                .gap(px(8.))
                .text_color(rgb(c().text))
                .line_height(px(19.))
                .when(note.bullet, |d| d.child(div().flex_shrink_0().text_color(rgb(c().faint)).child("•")))
                .child(div().flex_1().min_w_0().child(line)),
        );
    }
    let url = offer.compare.clone();
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child(offer.version.clone()))
                .when(offer.beta, |d| d.child(tag("Beta")))
                .when_some(when, |d, when| d.child(time(format!("· {when}")))),
        )
        .child(notes)
        // As wide as its text, so the empty space beside it opens nothing.
        .child(
            div()
                .id(eid("update-compare", index))
                .self_start()
                .mt(px(8.))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_size(TEXT_SM)
                .text_color(rgb(c().faint))
                .hover(|s| s.text_color(rgb(c().text)))
                .child(format!("Changes since {}", offer.since))
                .child(icon("link", 12., c().faint))
                .on_click(move |_, _, cx| cx.open_url(&url)),
        )
}

/// Restart to update, with how far installing got or why it failed.
fn footer(phase: &Phase, cx: &mut Context<Hangar>) -> Div {
    let (line, failed, busy) = match phase {
        Phase::Installing(progress) => (Some(progress.clone()), false, true),
        Phase::Restarting => (Some("Restarting".to_string()), false, true),
        Phase::Failed(error) => (Some(error.clone()), true, false),
        Phase::Idle | Phase::Checking => (None, false, false),
    };
    let label = if failed { "Retry" } else { "Restart to update" };
    let action = if busy {
        button("update-install", label, Tone::Off, None)
    } else {
        button("update-install", label, Tone::Primary, None)
            .on_click(cx.listener(|this, _, _, cx| this.install_update(cx)))
    };
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(16.))
        .py(px(12.))
        .border_t_1()
        .border_color(rgb(c().divider))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(TEXT_SM)
                .text_color(rgb(if failed { c().red } else { c().muted }))
                .children(line),
        )
        .child(action)
}

/// The banner saying the last run or the window ended without a clean exit, with Open log.
pub fn unclean_banner(view: &Hangar, cx: &mut Context<Hangar>) -> Option<Div> {
    let text = match view.updates.unclean? {
        Unclean::Host => "Hangar closed unexpectedly last time.",
        Unclean::Window => "Hangar's window closed unexpectedly.",
    };
    Some(
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(10.))
            .min_h(px(40.))
            .pl(px(20.))
            .pr(px(12.))
            .border_b_1()
            .border_color(rgb(c().border))
            .child(icon("status-alert", 14., c().orange))
            .child(div().flex_1().min_w_0().py(px(8.)).text_color(rgb(c().text)).child(text))
            .child(button_sm("open-log", "Open log", Tone::Secondary).on_click(|_, _, cx| open_logs(cx, true)))
            .child(icon_button("dismiss-unclean", "x", "Dismiss").on_click(cx.listener(|this, _, _, cx| {
                this.updates.unclean = None;
                cx.notify();
            }))),
    )
}

/// Opens the log file, or with `file` false its folder.
fn open_logs(cx: &mut App, file: bool) {
    if let Some(dir) = crate::log::dir() {
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("hangar.log");
        cx.open_with_system(if file && log.is_file() { &log } else { &dir });
    }
}

/// Settings > About: the version and where updates stand, Check for updates, Automatic update
/// checks, Beta updates, and
/// the logs folder.
pub fn settings_rows(view: &Hangar, cx: &mut Context<Hangar>) -> [AnyElement; 4] {
    let state = &view.updates.state;
    let now = SystemTime::now();
    let checking = state.phase == Phase::Checking;
    let status = match (&state.phase, state.offers.first(), &state.problem) {
        (Phase::Checking, ..) => "Checking for updates".to_string(),
        (Phase::Installing(progress), ..) => progress.clone(),
        (Phase::Restarting, ..) => "Restarting".into(),
        (Phase::Failed(error), ..) => error.clone(),
        (_, Some(newest), _) => format!("Hangar {} is ready to install.", newest.version),
        (_, None, Some(problem)) if view.settings.update_checks_off => format!("{}.", problem.trim_end_matches('.')),
        (_, None, Some(problem)) => format!("{}. Updates are checked again later.", problem.trim_end_matches('.')),
        (_, None, None) => match state.checked {
            Some(secs) => format!("Up to date. Checked {}.", ago(UNIX_EPOCH + Duration::from_secs(secs), now)),
            None => "Up to date.".into(),
        },
    };
    let check = if checking {
        button("check-updates", "Check for updates", Tone::Off, None)
    } else {
        button("check-updates", "Check for updates", Tone::Secondary, None).on_click(cx.listener(|this, _, _, cx| {
            this.updates.state.phase = Phase::Checking;
            this.link.send(&ToHost::CheckUpdates);
            cx.notify();
        }))
    };
    let ready = !state.offers.is_empty() && matches!(state.phase, Phase::Idle | Phase::Failed(_));
    let version = setting(
        format!("Version {} {STAGE}", env!("CARGO_PKG_VERSION")).trim_end().to_string(),
        Some(&status),
        div().flex().gap(px(8.)).child(check).when(ready, |d| {
            d.child(
                button("settings-install", "Restart to update", Tone::Primary, None)
                    .on_click(cx.listener(|this, _, _, cx| this.install_update(cx))),
            )
        }),
    );
    let beta = view.settings.beta_updates;
    let flipped = view.flipped.as_deref() == Some("beta-updates");
    let beta_row = setting(
        "Beta updates",
        Some("Also offer pre-releases, to try what's next."),
        div()
            .id("beta-updates")
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.flipped = Some("beta-updates".into());
                this.update_settings(|s| s.beta_updates = !beta, cx);
                this.updates.state.phase = Phase::Checking;
                this.link.send(&ToHost::CheckUpdates);
            }))
            .child(switch(beta, flipped.then(|| eid("switch-slide", beta as usize)))),
    );
    let auto = !view.settings.update_checks_off;
    let flipped = view.flipped.as_deref() == Some("auto-updates");
    let auto_row = setting(
        "Automatic update checks",
        Some("Ask GitHub for a newer Hangar on start and every six hours. Off: only when you click Check for updates."),
        div()
            .id("auto-updates")
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.flipped = Some("auto-updates".into());
                this.update_settings(|s| s.update_checks_off = auto, cx);
                // Turned back on, it checks at once instead of in up to six hours.
                if !auto {
                    this.updates.state.phase = Phase::Checking;
                    this.link.send(&ToHost::CheckUpdates);
                }
            }))
            .child(switch(auto, flipped.then(|| eid("switch-slide", auto as usize)))),
    );
    let logs = setting(
        "Logs",
        Some("Starts, exits and crashes, for when something goes wrong."),
        button("open-logs", "Open", Tone::Secondary, None).on_click(|_, _, cx| open_logs(cx, false)),
    );
    [version.into_any_element(), auto_row.into_any_element(), beta_row.into_any_element(), logs.into_any_element()]
}

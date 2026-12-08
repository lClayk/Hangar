//! What the window does with Rojo in a Rojo-synced place: its buttons on the place's warning, the pull
//! dialog and the backups dialog. The host does the work (`Engine::rojo`) and answers each request.

use std::time::{Duration, SystemTime};

use gpui_kit::*;
use hangar_core::{Pulled, RojoAction, RojoDone, RojoState, SyncState, SyncStatus, ago};

use crate::forms::{DEFAULT, Dialog, Overlay, section};
use crate::ipc::ToHost;
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, eid};

/// The pull dialog: what a pull of the place would do to its files, once Studio was read.
pub struct PullSheet {
    pub place: String,
    /// The preview request the dialog waits on, so a late answer is dropped.
    request: u64,
    found: Option<Result<Pulled, String>>,
}

impl PullSheet {
    /// Whether there is something to pull.
    fn ready(&self) -> bool {
        matches!(&self.found, Some(Ok(pulled)) if !pulled.written.is_empty() || !pulled.removed.is_empty())
    }
}

/// What can be done about Rojo's state in a Studio, on the warning that names it: answer its first
/// sync, or connect it. They wait while one of them is on its way.
pub fn buttons(
    view: &Hangar,
    key: usize,
    place: &str,
    lane: u8,
    sync: &SyncStatus,
    cx: &mut Context<Hangar>,
) -> Vec<Stateful<Div>> {
    let workspace = view.workspace_id();
    let busy = view.rojo_busy.values().any(|(w, p, l)| *w == workspace && p == place && *l == lane);
    let state = sync.rojo.as_ref().and_then(|rojo| rojo.state).filter(|_| sync.state != SyncState::Off);
    let actions = match state {
        Some(RojoState::Confirming) => {
            vec![("rojo-accept", "Accept", RojoAction::Accept), ("rojo-abort", "Abort", RojoAction::Abort)]
        }
        Some(RojoState::NotConnected) => vec![("rojo-connect", "Connect", RojoAction::Connect)],
        _ => Vec::new(),
    };
    let button = |(id, label, action): (&'static str, &'static str, RojoAction)| {
        if busy {
            return button_sm(eid(id, key), label, Tone::Off);
        }
        let place = place.to_string();
        button_sm(eid(id, key), label, Tone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
            let request = this.rojo(place.clone(), lane, action.clone());
            this.rojo_busy.insert(request, (this.workspace_id(), place.clone(), lane));
            cx.notify();
        }))
    };
    actions.into_iter().map(button).collect()
}

impl Hangar {
    /// Asks the host for `action` on place `place` (lane 0) or one of its lanes, and answers the
    /// request's id. The host's answer shows as a toast, or as a notice when it failed.
    pub fn rojo(&mut self, place: String, lane: u8, action: RojoAction) -> u64 {
        self.diff_seq += 1;
        let (id, workspace) = (self.diff_seq, self.workspace_id());
        self.link.send(&ToHost::Rojo { id, workspace, place, lane, action });
        id
    }

    /// The host's answer to Rojo request `id`.
    pub fn rojo_answer(&mut self, id: u64, result: Result<RojoDone, String>, cx: &mut Context<Self>) {
        self.rojo_busy.remove(&id);
        match (&mut self.overlay, result) {
            (Some(Overlay::Pull(sheet)), result) if sheet.request == id => {
                sheet.found = Some(result.map(|done| done.pulled.unwrap_or_default()));
            }
            // A preview whose dialog closed.
            (_, Ok(RojoDone { pulled: Some(pulled), .. })) if pulled.preview => {}
            (_, Ok(done)) => self.toast(done.message, cx),
            (_, Err(why)) => self.show_notice(why),
        }
        cx.notify();
    }

    /// Opens the pull dialog for `place`, which reads its Studio first.
    pub fn open_pull(&mut self, place: String, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.rojo(place.clone(), 0, RojoAction::Pull { preview: true });
        self.show(Overlay::Pull(PullSheet { place, request, found: None }), None, window, cx);
    }

    /// The pull dialog's Pull.
    pub fn submit_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Pull(sheet)) = &self.overlay else { return };
        if !sheet.ready() {
            return;
        }
        let place = sheet.place.clone();
        self.close_overlay(window, cx);
        self.rojo(place, 0, RojoAction::Pull { preview: false });
        self.toast("Pulling from Studio", cx);
    }

    /// What place `index`'s project needs installed, from its files.
    pub fn tool_files(&self, index: usize) -> Option<crate::rojo::ToolFiles> {
        let place = self.workspace().places.get(index)?;
        crate::rojo::tool_files(&place.folder, self.workspace().folder.as_deref())
    }

    /// Says whether an install's console opened.
    pub fn console(&mut self, opened: Result<(), String>, cx: &mut Context<Self>) {
        match opened {
            Ok(()) => self.toast("Installing in a console", cx),
            Err(why) => self.show_notice(why),
        }
    }

    pub fn pull_dialog(&self, sheet: &PullSheet, cx: &mut Context<Self>) -> AnyElement {
        let body = match &sheet.found {
            None => meta("Reading Studio and comparing it with the files").into_any_element(),
            Some(Err(why)) => meta(why.clone()).text_color(rgb(c().red)).line_height(px(18.)).into_any_element(),
            Some(Ok(_)) if !sheet.ready() => meta("Studio and the files already match.").into_any_element(),
            Some(Ok(pulled)) => {
                let list = |label: &'static str, color: u32, files: &[String]| {
                    (!files.is_empty()).then(|| {
                        let rows = files.iter().map(|file| mono(file.clone()).truncate().text_color(rgb(color)));
                        // In the scrolling list, a group keeps its height instead of being squeezed.
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .gap(px(2.))
                            .child(section(label, Some(files.len().to_string())))
                            .children(rows)
                    })
                };
                div()
                    .id("pulled")
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .children(list("Removed", c().red, &pulled.removed))
                    .children(list("Written", c().text, &pulled.written))
                    .children(list("Not in Studio, left alone", c().muted, &pulled.missing))
                    .into_any_element()
            }
        };
        // One label throughout, so Cancel beside it never moves while Studio is read.
        let tone = if sheet.ready() { Tone::Primary } else { Tone::Off };
        let dialog = Dialog::new(format!("Pull {} from Studio", sheet.place), "Pull")
            .describe("Writes what Studio has into the place's files. Studio wins, so commit first.")
            .width(DEFAULT)
            .body(body);
        self.dialog(Dialog { submit: Some(("Pull".into(), tone)), ..dialog }, cx)
    }

    /// The backups of `place`, each with Restore.
    pub fn backups_dialog(&self, place: &str, cx: &mut Context<Self>) -> AnyElement {
        let backups = self.sync_of(place, 0).and_then(|s| s.rojo.as_ref()).map(|r| r.backups.clone());
        let backups = backups.unwrap_or_default();
        let none = backups.is_empty().then(|| meta("No backups left to restore."));
        let rows = backups.into_iter().enumerate().map(|(i, backup)| {
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(backup.time);
            let (place, id) = (place.to_string(), backup.id.clone());
            let restore = backup.restorable().then(|| {
                button_sm(eid("restore", i), "Restore", Tone::Secondary).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.close_overlay(window, cx);
                        this.rojo(place.clone(), 0, RojoAction::Restore { backup: Some(id.clone()) });
                    },
                ))
            });
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(10.))
                .min_h(px(34.))
                .child(time(ago(at, SystemTime::now())).w(px(64.)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(if backup.restorable() { c().text } else { c().muted }))
                        .child(backup.summary()),
                )
                .children(restore)
        });
        let body =
            div().id("backups").flex().flex_col().max_h(px(360.)).overflow_y_scroll().children(none).children(rows);
        let dialog = Dialog::new(format!("{place} backups"), "")
            .describe("Instances Rojo removed that were only in Studio. Restore puts them back in the open Studio.")
            .width(DEFAULT)
            .body(body);
        self.dialog(Dialog { submit: None, ..dialog }, cx)
    }
}

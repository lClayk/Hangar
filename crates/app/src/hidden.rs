//! Studios: every open Studio, across every game, behind the Studios button in the title bar
//! (shown while one is open). Lane Studios come first, shown or hidden, with the memory each uses,
//! read once when the list opens, never polled; then the user's own Studios, which Hangar hides only
//! when it opened them for a place. Closing one Hangar opened asks first, saying what is lost or, for
//! a lane, saved first; any other closes as with its own close button, so Studio asks.

use std::collections::HashMap;

use gpui_kit::*;
use hangar_core::{Command, LaneStudio, OpenStudio, PlaceStudio, Studio, SyncState, WorkspaceId};

use crate::forms::{Confirm, Overlay, sheet_header};
use crate::ipc::ToHost;
use crate::overview::link;
use crate::platform::allow_foreground;
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, Page, eid};

/// One lane Studio, by game, place (its index in the game's places) and lane number, 0 for the
/// place's own Studio; `Copy`, so a confirm can carry it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LaneRef {
    pub workspace: WorkspaceId,
    pub place: usize,
    pub lane: u8,
}

/// The memory each lane Studio used when the list last opened, by game, place name and lane.
pub type LaneMemory = HashMap<(WorkspaceId, String, u8), u64>;

/// "850 MB" under a gigabyte, else "1.4 GB".
pub fn memory_text(bytes: u64) -> String {
    match bytes / (1024 * 1024) {
        mb @ 0..1024 => format!("{mb} MB"),
        mb => format!("{:.1} GB", mb as f64 / 1024.),
    }
}

impl Hangar {
    /// The open lane Studios, shown or hidden, in the order of their games.
    pub fn lane_studios(&self) -> Vec<&LaneStudio> {
        let order = |s: &&LaneStudio| self.account.workspaces.iter().position(|w| w.id == s.workspace);
        let mut lanes: Vec<&LaneStudio> = self.studios.iter().filter(|s| self.lane_ref(s).is_some()).collect();
        lanes.sort_by_key(|s| (order(s), s.place.clone(), s.lane));
        lanes
    }

    /// The hidden lane Studios, in the order of their games.
    pub fn hidden_studios(&self) -> Vec<&LaneStudio> {
        self.lane_studios().into_iter().filter(|s| s.studio == Studio::Hidden).collect()
    }

    /// The open Studios that are no lane's: the user's own, as "Lobby" syncs or none does. A lane
    /// Studio syncs "Lobby lane 2". By name, since the host lists the last heard from first, which
    /// would move a row under a click on Close.
    pub fn own_studios(&self) -> Vec<&OpenStudio> {
        let lanes: Vec<String> = self.studios.iter().map(|s| format!("{} lane {}", s.place, s.lane)).collect();
        let own = self.open.iter().filter(|s| !s.syncs.as_ref().is_some_and(|syncs| lanes.contains(syncs)));
        let mut own: Vec<&OpenStudio> = own.collect();
        own.sort_by_key(|s| (s.name.as_str(), s.bridge));
        own
    }

    /// Opens the Studio list and asks the host what each lane Studio uses now.
    pub fn open_hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.memory_seq += 1;
        self.link.send(&ToHost::LaneMemory { id: self.memory_seq });
        self.show(Overlay::Hidden, None, window, cx);
    }

    /// The host's answer to `open_hidden`; a late one is dropped.
    pub fn lane_memory_answer(&mut self, id: u64, memory: Vec<crate::ipc::LaneMemory>, cx: &mut Context<Self>) {
        if id == self.memory_seq {
            self.lane_memory = memory.into_iter().map(|m| ((m.workspace, m.place, m.lane), m.bytes)).collect();
            cx.notify();
        }
    }

    fn lane_ref(&self, studio: &LaneStudio) -> Option<LaneRef> {
        self.place_ref(studio.workspace, &studio.place, studio.lane)
    }

    pub fn place_ref(&self, workspace: WorkspaceId, place: &str, lane: u8) -> Option<LaneRef> {
        let game = self.account.workspaces.iter().find(|w| w.id == workspace)?;
        let place = game.places.iter().position(|p| p.name == place)?;
        Some(LaneRef { workspace, place, lane })
    }

    /// What Hangar knows of an own Studio that syncs a place itself.
    fn place_studio(&self, studio: &OpenStudio) -> Option<&PlaceStudio> {
        self.place_studios.iter().find(|p| p.bridge == studio.bridge)
    }

    /// Shows, hides or closes a lane Studio of any game. `confirmed`: see `Command::Studio`.
    pub fn set_lane_studio(&mut self, lane: LaneRef, studio: Studio, confirmed: bool, cx: &mut Context<Self>) {
        let game = self.account.workspaces.iter().find(|w| w.id == lane.workspace);
        let Some(place) = game.and_then(|g| g.places.get(lane.place)).map(|p| p.name.clone()) else { return };
        self.studio_to(lane.workspace, place, lane.lane, studio, confirmed, cx);
    }

    /// The open lane Studio numbered `lane` of a game's place.
    pub fn studio_at(&self, workspace: WorkspaceId, place: &str, lane: u8) -> Option<&LaneStudio> {
        self.studios.iter().find(|s| s.workspace == workspace && s.place == place && s.lane == lane)
    }

    /// `set_lane_studio`, asking first when showing it would end a playtest there.
    pub fn set_lane_studio_or_ask(
        &mut self,
        lane: LaneRef,
        studio: Studio,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ends = self.studios.iter().any(|s| ends_playtest(s) && self.lane_ref(s) == Some(lane));
        match ends && studio == Studio::Shown {
            true => self.confirm(Confirm::ShowStudio(Some(lane)), window, cx),
            false => self.set_lane_studio(lane, studio, false, cx),
        }
    }

    /// Asks before closing a lane Studio, or ending one Hangar could not save.
    pub fn ask_to_close(&mut self, lane: LaneRef, window: &mut Window, cx: &mut Context<Self>) {
        let stuck = self.studios.iter().any(|s| s.stuck && self.lane_ref(s) == Some(lane));
        let ask = if stuck { Confirm::EndStudio(lane) } else { Confirm::CloseStudio(Some(lane)) };
        self.confirm(ask, window, cx);
    }

    /// Shows or closes every hidden lane Studio. `confirmed`: see `Command::Studio`.
    pub fn set_all_hidden(&mut self, studio: Studio, confirmed: bool, cx: &mut Context<Self>) {
        let lanes: Vec<LaneRef> = self.hidden_studios().into_iter().filter_map(|s| self.lane_ref(s)).collect();
        for lane in lanes {
            self.set_lane_studio(lane, studio, confirmed, cx);
        }
    }
}

/// Whether showing this Studio ends a playtest there (see `LaneStudio::reopens`).
fn ends_playtest(studio: &LaneStudio) -> bool {
    studio.reopens && studio.playtest.is_some()
}

/// The title bar's Studios button: how many Studios are open, and how many of them are hidden,
/// opening their list. None while none is open.
pub fn eye(view: &Hangar, cx: &mut Context<Hangar>) -> Option<Stateful<Div>> {
    let own = view.own_studios();
    let own_hidden = own.iter().filter(|s| view.place_studio(s).is_some_and(|p| p.studio == Studio::Hidden)).count();
    let count = view.lane_studios().len() + own.len();
    let hidden = view.hidden_studios().len() + own_hidden;
    (count > 0).then(|| {
        let mut label = if count == 1 { "1 Studio open".to_string() } else { format!("{count} Studios open") };
        if hidden > 0 {
            label.push_str(&format!(", {hidden} hidden"));
        }
        row_with_gap(4.)
            .id("hidden-studios")
            .h(px(28.))
            .px(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(TEXT_SM)
            .text_color(rgb(c().muted))
            .hover(|s| s.bg(rgb(c().nav_on)).text_color(rgb(c().title)))
            .tip(tip(label))
            .on_click(cx.listener(|this, _, window, cx| this.open_hidden(window, cx)))
            .child(icon("window", 16., c().muted))
            .child(count.to_string())
            .children((hidden > 0).then(|| {
                let eye = icon("eye-off", 14., c().muted);
                row_with_gap(4.).pl(px(2.)).child(eye).child(hidden.to_string())
            }))
    })
}

/// The Studio list: per lane Studio its game, place and lane, the agents in it (each opening its
/// page) and its memory, with Show or Hide and Close; then the user's own Studios with what each
/// syncs, Close, and Show or Hide where Hangar opened them; Show all and Close all for the hidden
/// lanes at the end.
pub fn sheet(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let lanes = view.lane_studios();
    let hidden = view.hidden_studios().len();
    let several_games = lanes.iter().any(|s| s.workspace != lanes[0].workspace);
    let rows = lanes.iter().enumerate().filter_map(|(index, studio)| {
        let lane = view.lane_ref(studio)?;
        let w = view.account.workspaces.iter().position(|w| w.id == studio.workspace)?;
        let game = &view.account.workspaces[w];
        let agents = game
            .agents
            .iter()
            .filter(|a| (a.live() || a.connected) && a.place == studio.place && a.lane == studio.lane)
            .enumerate()
            .map(|(n, a)| {
                let id = a.id;
                link(eid("hidden-agent", index * 1000 + n), a.title.clone())
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .tip(tip(a.title.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_overlay(window, cx);
                        this.open_in(w, Page::Agent(id), cx);
                    }))
            })
            .collect::<Vec<_>>();
        let memory = view.lane_memory.get(&(studio.workspace, studio.place.clone(), studio.lane)).copied();
        // A game whose place shares its name says it once: "MyGame lane 2".
        let name = match several_games {
            true if game.name == studio.place => format!("{} lane {}", studio.place, studio.lane),
            true => format!("{} · {} lane {}", game.name, studio.place, studio.lane),
            false => format!("{} lane {}", studio.place, studio.lane),
        };
        let shown = studio.studio == Studio::Shown;
        let (toggle, to) = if shown { ("Hide", Studio::Hidden) } else { ("Show", Studio::Shown) };
        Some(
            row_with_gap(10.)
                .h(px(40.))
                .px(px(20.))
                .child(icon(if shown { "window" } else { "eye-off" }, 14., c().muted))
                .child(div().flex_shrink_0().text_color(rgb(c().text)).child(name))
                .child(
                    div().flex().flex_1().min_w_0().gap(px(10.)).overflow_hidden().text_size(TEXT_SM).children(agents),
                )
                .children(memory.map(|bytes| mono(memory_text(bytes)).text_color(rgb(c().muted))))
                .child(match view.studio_pending(studio.workspace, &studio.place, studio.lane) {
                    true => button_sm(eid("hidden-show", index), toggle, Tone::Off),
                    false => button_sm(eid("hidden-show", index), toggle, Tone::Secondary).on_click(
                        cx.listener(move |this, _, window, cx| this.set_lane_studio_or_ask(lane, to, window, cx)),
                    ),
                })
                .child(match view.studio_pending(studio.workspace, &studio.place, studio.lane) {
                    true => button_sm(eid("hidden-close", index), "Close", Tone::Off),
                    false => button_sm(eid("hidden-close", index), "Close", Tone::Secondary)
                        .on_click(cx.listener(move |this, _, window, cx| this.ask_to_close(lane, window, cx))),
                }),
        )
    });
    let mut rows: Vec<Div> = rows.collect();
    rows.extend(view.own_studios().into_iter().enumerate().map(|(index, studio)| {
        let place = view.place_studio(studio);
        // Hangar connects every Studio; one of a place whose sync is off is that place's, unsynced.
        let off = place.is_some_and(|p| {
            let places = view.account.workspaces.iter().filter(|w| w.id == p.workspace).flat_map(|w| &w.places);
            places.filter(|q| q.name == p.place).any(|q| q.sync.state == SyncState::Off)
        });
        // Older bridges leave a published place's name out; then it goes by the place it syncs, like
        // a lane's row.
        let title = match (&studio.syncs, studio.name.is_empty()) {
            (Some(syncs), true) => syncs.clone(),
            (None, true) => "Studio".to_string(),
            _ => studio.name.clone(),
        };
        // What it syncs, unless the title already says it.
        let syncs = match &studio.syncs {
            Some(syncs) if *syncs == title => off.then(|| "Not synced".to_string()),
            Some(syncs) if off => Some(format!("{syncs}, not synced")),
            Some(syncs) => Some(format!("Syncs {syncs}")),
            None => Some("Not synced".to_string()),
        };
        let lane = place.and_then(|p| view.place_ref(p.workspace, &p.place, 0));
        let hidden = place.is_some_and(|p| p.studio == Studio::Hidden);
        let opened = place.is_some_and(|p| p.opened);
        // A hidden one always shows again; only one Hangar opened hides.
        let toggle = lane.filter(|_| hidden || opened).map(|lane| {
            let (label, to) = if hidden { ("Show", Studio::Shown) } else { ("Hide", Studio::Hidden) };
            button_sm(eid("own-show", index), label, Tone::Secondary)
                .on_click(cx.listener(move |this, _, _, cx| this.set_lane_studio(lane, to, false, cx)))
        });
        let (bridge, ours) = (studio.bridge, lane.filter(|_| opened));
        let close = button_sm(eid("own-close", index), "Close", Tone::Secondary).on_click(cx.listener(
            move |this, _, window, cx| match ours {
                Some(lane) => this.confirm(Confirm::CloseStudio(Some(lane)), window, cx),
                None => {
                    // The host brings that Studio to the front, to ask there about unsaved work.
                    allow_foreground();
                    this.run(Command::CloseStudio { studio: bridge });
                }
            },
        ));
        row_with_gap(10.)
            .h(px(40.))
            .px(px(20.))
            .child(icon(if hidden { "eye-off" } else { "monitor" }, 14., c().muted))
            .child(div().flex_shrink_0().text_color(rgb(c().text)).child(title))
            .child(meta(syncs.unwrap_or_default()).flex_1().min_w_0().truncate())
            .children(toggle)
            .child(close)
    }));
    let body = match rows.is_empty() {
        true => div().px(px(20.)).py(px(16.)).child(meta("No Studio is open.")),
        false => div().py(px(6.)).children(rows),
    };
    let footer = (hidden > 1).then(|| {
        div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .px(px(20.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgb(c().divider))
            .child(button_sm("hidden-show-all", "Show hidden", Tone::Secondary).on_click(cx.listener(
                |this, _, window, cx| {
                    let ends = this.hidden_studios().into_iter().any(ends_playtest);
                    match ends {
                        true => this.confirm(Confirm::ShowStudio(None), window, cx),
                        false => this.set_all_hidden(Studio::Shown, false, cx),
                    }
                },
            )))
            .child(
                button_sm("hidden-close-all", "Close hidden", Tone::Secondary)
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(Confirm::CloseStudio(None), window, cx))),
            )
    });
    div().child(sheet_header("Studios", "hidden-close-sheet", cx)).child(body).children(footer)
}

#[cfg(test)]
mod tests {
    use super::memory_text;

    #[test]
    fn memory_reads_in_megabytes_then_gigabytes() {
        assert_eq!(memory_text(850 * 1024 * 1024), "850 MB");
        assert_eq!(memory_text(1023 * 1024 * 1024 + 5), "1023 MB");
        assert_eq!(memory_text(1434 * 1024 * 1024), "1.4 GB");
    }
}

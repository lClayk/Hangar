//! Hidden Studios: the lane Studios no one sees, across every game, behind the eye in the title
//! bar (shown only while one is hidden). Each row shows the memory its Studio uses, read once when
//! the list opens, never polled. Closing always asks first: unsaved work in that Studio is lost.

use std::collections::HashMap;

use gpui_kit::*;
use hangar_core::{Command, LaneStudio, Studio, WorkspaceId};

use crate::forms::{Confirm, Overlay, sheet_header};
use crate::ipc::ToHost;
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, eid};

/// One lane Studio, by game, place (its index in the game's places) and lane number; `Copy`, so a
/// confirm can carry it.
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
    /// The hidden lane Studios, in the order of their games.
    pub fn hidden_studios(&self) -> Vec<&LaneStudio> {
        let order = |s: &&LaneStudio| self.account.workspaces.iter().position(|w| w.id == s.workspace);
        let hidden = self.studios.iter().filter(|s| s.studio == Studio::Hidden && self.lane_ref(s).is_some());
        let mut hidden: Vec<&LaneStudio> = hidden.collect();
        hidden.sort_by_key(|s| (order(s), s.place.clone(), s.lane));
        hidden
    }

    /// Opens the hidden Studio list and asks the host what each Studio uses now.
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
        let game = self.account.workspaces.iter().find(|w| w.id == studio.workspace)?;
        let place = game.places.iter().position(|p| p.name == studio.place)?;
        Some(LaneRef { workspace: studio.workspace, place, lane: studio.lane })
    }

    /// Shows, hides or closes a lane Studio of any game.
    pub fn set_lane_studio(&mut self, lane: LaneRef, studio: Studio, cx: &mut Context<Self>) {
        let game = self.account.workspaces.iter().find(|w| w.id == lane.workspace);
        let Some(place) = game.and_then(|g| g.places.get(lane.place)).map(|p| p.name.clone()) else { return };
        self.run(Command::Studio { workspace: lane.workspace, place, lane: lane.lane, studio });
        cx.notify();
    }

    /// Shows or closes every hidden lane Studio.
    pub fn set_all_hidden(&mut self, studio: Studio, cx: &mut Context<Self>) {
        let lanes: Vec<LaneRef> = self.hidden_studios().into_iter().filter_map(|s| self.lane_ref(s)).collect();
        for lane in lanes {
            self.set_lane_studio(lane, studio, cx);
        }
    }
}

/// The title bar's eye: how many Studios are hidden, opening their list. None while none is.
pub fn eye(view: &Hangar, cx: &mut Context<Hangar>) -> Option<Stateful<Div>> {
    let count = view.hidden_studios().len();
    (count > 0).then(|| {
        let label = if count == 1 { "1 hidden Studio".to_string() } else { format!("{count} hidden Studios") };
        div()
            .id("hidden-studios")
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(28.))
            .px(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(TEXT_SM)
            .text_color(rgb(c().muted))
            .hover(|s| s.bg(rgb(c().nav_on)).text_color(rgb(c().title)))
            .tip(tip(label))
            .on_click(cx.listener(|this, _, window, cx| this.open_hidden(window, cx)))
            .child(icon("eye-off", 16., c().muted))
            .child(count.to_string())
    })
}

/// The hidden Studio list: per Studio its game, place and lane, the agents in it and its memory,
/// with Show and Close; Show all and Close all under them.
pub fn sheet(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let hidden = view.hidden_studios();
    let several_games = hidden.iter().any(|s| s.workspace != hidden[0].workspace);
    let rows = hidden.iter().enumerate().filter_map(|(index, studio)| {
        let lane = view.lane_ref(studio)?;
        let game = view.account.workspaces.iter().find(|w| w.id == studio.workspace)?;
        let agents: Vec<String> = game
            .agents
            .iter()
            .filter(|a| a.live() && a.place == studio.place && a.lane == studio.lane)
            .map(|a| a.title.clone())
            .collect();
        let memory = view.lane_memory.get(&(studio.workspace, studio.place.clone(), studio.lane)).copied();
        let name = match several_games {
            true => format!("{} · {} lane {}", game.name, studio.place, studio.lane),
            false => format!("{} lane {}", studio.place, studio.lane),
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(40.))
                .px(px(20.))
                .child(icon("window", 14., c().muted))
                .child(div().flex_shrink_0().text_color(rgb(c().text)).child(name))
                .child(meta(agents.join(", ")).flex_1().min_w_0().truncate())
                .children(memory.map(|bytes| mono(memory_text(bytes)).text_color(rgb(c().muted))))
                .child(
                    button_sm(eid("hidden-show", index), "Show", Tone::Secondary)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_lane_studio(lane, Studio::Shown, cx))),
                )
                .child(button_sm(eid("hidden-close", index), "Close", Tone::Secondary).on_click(
                    cx.listener(move |this, _, window, cx| this.confirm(Confirm::CloseStudio(Some(lane)), window, cx)),
                )),
        )
    });
    let rows: Vec<Div> = rows.collect();
    let body = match rows.is_empty() {
        true => div().px(px(20.)).py(px(16.)).child(meta("Nothing is hidden.")),
        false => div().py(px(6.)).children(rows),
    };
    let footer = (hidden.len() > 1).then(|| {
        div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .px(px(20.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgb(c().divider))
            .child(
                button_sm("hidden-show-all", "Show all", Tone::Secondary)
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_hidden(Studio::Shown, cx))),
            )
            .child(
                button_sm("hidden-close-all", "Close all", Tone::Secondary)
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(Confirm::CloseStudio(None), window, cx))),
            )
    });
    div().child(sheet_header("Hidden Studios", "hidden-close-sheet", cx)).child(body).children(footer)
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

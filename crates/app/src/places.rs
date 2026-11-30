//! The Places page: each place's sync, switches and disagreements, with the lanes agents work in
//! (their Studios) as sub-rows, and which Studio tools agents get. Also the sync diagnostics sheet
//! a sync status opens.

use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Command, Divergence, DivergenceKind, Keep, LaneStudio, Place, PlaceFlag, Studio, StudioTools, SyncMode, SyncState,
    SyncStatus,
};

use crate::forms::Confirm;
use crate::menu::MenuKind;
use crate::overview::link;
use crate::pages::{body, column, page, top_bar};
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, eid};

/// The width of table pages.
pub const TABLE: f32 = 960.;

/// The place (lane 0) or lane whose sync diagnostics are open, and the whole log the host sent.
pub struct SyncSheet {
    pub place: String,
    pub lane: u8,
    /// The log request the sheet waits on, so a late answer is dropped.
    pub request: u64,
    /// The whole log, once the host answered; the snapshot's newest lines until then.
    pub log: Option<Vec<String>>,
    /// The newest log line when it was asked for, so a new line asks again.
    pub tail: Option<String>,
}

/// `path` as the page shows it: relative to the game folder when inside it, else its last two
/// parts after an ellipsis. The full path goes in its tooltip.
pub fn short_path(game: Option<&Path>, path: &Path) -> String {
    if let Some(inside) = game.and_then(|game| path.strip_prefix(game).ok())
        && !inside.as_os_str().is_empty()
    {
        return inside.display().to_string();
    }
    let mut parts = path.iter().rev().take(2).collect::<Vec<_>>();
    parts.reverse();
    let tail: Vec<String> = parts.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    format!("…{MAIN_SEPARATOR}{}", tail.join(MAIN_SEPARATOR_STR))
}

fn path_text(id: impl Into<ElementId>, game: Option<&Path>, path: &Path) -> Stateful<Div> {
    mono(short_path(game, path))
        .id(id)
        .min_w_0()
        .truncate()
        .text_color(rgb(c().faint))
        .tooltip(tip_text(path.display().to_string()))
}

pub fn render(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let hidden = view.studios.iter().any(|s| s.workspace == workspace.id && s.studio == Studio::Hidden);
    let top = top_bar(icon("cube", 16., c().muted), "Places", None)
        .child(
            div()
                .id("places-info")
                .p(px(4.))
                .tooltip(tip(
                    "Each place syncs from its project folder. Each agent works in a lane: the place's folder \
                     in its own working copy, with a Studio of its own.",
                ))
                .child(icon("info", 14., c().faint)),
        )
        .child(div().flex_1())
        .when(hidden, |d| {
            d.child(
                button("close-hidden", "Close hidden", Tone::Secondary, None)
                    .tooltip(tip("Close every hidden lane Studio"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_hidden(cx))),
            )
        })
        .child(
            button("import-place", "Import place", Tone::Secondary, Some("arrow-down"))
                .tooltip(tip("Make a project from a place open in Studio"))
                .on_click(cx.listener(|this, _, window, cx| this.open_import(window, cx))),
        )
        .child(
            button("add-place", "Add place", Tone::Secondary, Some("plus"))
                .on_click(cx.listener(|this, _, window, cx| this.open_place(None, window, cx))),
        );

    let mut list = column().max_w(px(TABLE));
    // Without the bridge plugin no Studio reaches Hangar, so say so here.
    if !view.bridge.installed {
        list = list.child(div().mb(px(20.)).child(crate::pages::bridge(view, cx)));
    }
    list =
        if workspace.places.is_empty() {
            list.child(empty(
                "No places yet. A place syncs a Roblox place from its project folder.",
                Some(
                    button("empty-add-place", "Add place", Tone::Primary, Some("plus"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_place(None, window, cx))),
                ),
            ))
        } else {
            list.child(
                div().flex().flex_col().gap(px(16.)).children(
                    workspace.places.iter().enumerate().map(|(index, place)| place_card(view, index, place, cx)),
                ),
            )
        };
    list = list.child(h2("Studio tools for agents")).child(tools(view, cx));
    page(top, body("places").child(list))
}

/// A place as one card: its row, its switches and what needs the user, then its lanes.
fn place_card(view: &Hangar, index: usize, place: &Place, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let game = workspace.folder.as_deref();
    let sync = &place.sync;
    let hangar = place.mode == SyncMode::Hangar;
    let serving = sync.state != SyncState::Off;
    let protects = hangar && workspace.protects(place);

    let switch_button = (place.mode != SyncMode::None).then(|| {
        button(
            eid("sync", index),
            if serving { "Stop" } else { "Start" },
            Tone::Secondary,
            Some(if serving { "stop" } else { "play" }),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.run(Command::Sync { workspace: this.workspace_id(), place: index, on: !serving });
            cx.notify();
        }))
    });
    let name = place.name.clone();
    let head = card_row()
        .id(eid("place", index))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.open_menu(MenuKind::Place(index), e.position, Anchor::TopLeft, cx)
            }),
        )
        .child(view.sync_dot(&place.name, 0, sync.state))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(row_title(place.name.clone()).text_color(rgb(c().title)))
                        .child(tag(place.mode.label()))
                        .when(protects, |d| d.child(badge("lock", "Protected: files don't reach this Studio")))
                        .when_some(sync.locked_by.clone(), |d, user| {
                            d.child(badge("user", format!("Synced by {user}")))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .text_size(TEXT_SM)
                        .child(sync_link(eid("place-sync", index), sync, &place.mode, name.clone(), 0, cx))
                        .child(mono(place_ids(place)).flex_shrink_0().text_color(rgb(c().muted)))
                        .child(path_text(eid("place-path", index), game, &place.folder)),
                ),
        )
        .children(switch_button)
        .child(icon_button(eid("place-more", index), "dots", "More").on_click(cx.listener(
            move |this, e: &ClickEvent, _, cx| {
                this.open_menu(MenuKind::Place(index), e.position(), Anchor::TopRight, cx)
            },
        )));
    let mut rows = vec![head.into_any_element()];

    if hangar {
        rows.push(switches(view, index, place, cx).into_any_element());
    }
    if let Some(problem) = problem(sync) {
        rows.push(note("status-x", c().red, problem).into_any_element());
    }
    if sync.one_way {
        rows.push(one_way(view, eid("place-bridge", index), cx).into_any_element());
    }
    rows.extend(divergences(&place.name, None, &sync.diverged, protects, cx));
    rows.extend(selection(eid("place-selection", index), &place.folder, &sync.selection));

    let lanes: Vec<&LaneStudio> =
        view.studios.iter().filter(|s| s.workspace == workspace.id && s.place == place.name).collect();
    for lane in lanes {
        rows.extend(lane_rows(view, lane, &place.mode, cx));
    }
    card(rows).into_any_element()
}

/// A tag led by an icon, for a state that matters: protected, synced by someone else.
fn badge(glyph: &'static str, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(4.))
        .h(px(20.))
        .pl(px(5.))
        .pr(px(6.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgba(c().lift_edge))
        .bg(rgba(c().lift))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().muted))
        .child(icon(glyph, 12., c().muted))
        .child(text.into())
}

/// A sync's state as a link to its diagnostics, with the revision for Hangar sync.
fn sync_link(
    id: ElementId,
    sync: &SyncStatus,
    mode: &SyncMode,
    place: String,
    lane: u8,
    cx: &mut Context<Hangar>,
) -> Stateful<Div> {
    let mut label = sync_label(sync, mode);
    if *mode == SyncMode::Hangar && sync.state == SyncState::Serving && sync.revision > 0 {
        label = format!("{label}, revision {}", sync.revision);
    }
    link(id, label)
        .tooltip(tip("Sync diagnostics"))
        .on_click(cx.listener(move |this, _, window, cx| this.open_sync(place.clone(), lane, window, cx)))
}

/// Why a sync is stuck: its problem, or its first file error and how many more.
fn problem(sync: &SyncStatus) -> Option<String> {
    sync.problem.clone().or_else(|| {
        let first = sync.errors.first()?;
        Some(match sync.errors.len() {
            1 => first.clone(),
            n => format!("{first} (and {} more)", n - 1),
        })
    })
}

/// A one-line note in a card: an icon in its color, then the text.
fn note(glyph: &'static str, color: u32, text: impl Into<SharedString>) -> Div {
    card_row()
        .min_h(px(40.))
        .py(px(8.))
        .child(icon(glyph, 14., color))
        .child(meta(text).flex_1().min_w_0().text_color(rgb(color)))
}

/// Two-way sync is on, but a Studio's bridge is too old to send its edits back.
fn one_way(view: &Hangar, id: ElementId, cx: &mut Context<Hangar>) -> Div {
    let installing = view.bridge.installing;
    let button = button_sm(id, if installing { "Installing" } else { "Update bridge" }, Tone::Secondary);
    let button =
        if installing { button } else { button.on_click(cx.listener(|this, _, _, cx| this.install_bridge(cx))) };
    note(
        "status-alert",
        c().orange,
        "This Studio's bridge is too old to send edits back. Update it, then restart Studio.",
    )
    .child(button)
}

/// A place's switches: two-way sync, protected and playtest sync, and its journal folder.
fn switches(view: &Hangar, index: usize, place: &Place, cx: &mut Context<Hangar>) -> Div {
    let flag = |flag: PlaceFlag, label: &'static str, hint: &'static str, cx: &mut Context<Hangar>| {
        let on = place.flag(flag);
        let key: SharedString = format!("place-{index}-{flag:?}").into();
        let slide = (view.flipped.as_ref() == Some(&key)).then(|| ElementId::Name(format!("{key}-{on}").into()));
        div()
            .id(ElementId::Name(key.clone()))
            .flex()
            .items_center()
            .gap(px(8.))
            .cursor_pointer()
            .tooltip(tip(hint))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.flipped = Some(key.clone());
                this.run(Command::SetPlaceFlag { workspace: this.workspace_id(), place: index, flag, on: !on });
                cx.notify();
            }))
            .child(switch(on, slide))
            .child(meta(label).font_weight(FontWeight::MEDIUM).text_color(rgb(c().text)))
    };
    let journal = place.sync.journal.clone();
    card_row()
        .min_h(px(44.))
        .py(px(8.))
        .gap(px(24.))
        .child(flag(PlaceFlag::TwoWay, "Two-way", "Edits made in Studio are written to the files", cx))
        .child(flag(
            PlaceFlag::Protected,
            "Protected",
            "Files never reach the Studio of the live place; Studio's edits still come back",
            cx,
        ))
        .child(flag(PlaceFlag::PlaytestSync, "Playtest sync", "File edits also reach a running playtest's server", cx))
        .child(div().flex_1())
        .when_some(journal, |d, journal| {
            d.child(
                link(eid("journal", index), "Open journal folder")
                    .text_size(TEXT_SM)
                    .tooltip(tip("Copies of the files two-way sync overwrote or deleted"))
                    .on_click(move |_, _, cx| {
                        let _ = std::fs::create_dir_all(&journal);
                        cx.open_with_system(&journal);
                    }),
            )
        })
}

/// Where a place's or lane's Studio and files disagree: one line on what waits, Keep files and
/// Keep Studio for all, then each disagreement with its own. A protected place only keeps Studio.
fn divergences(
    place: &str,
    lane: Option<u8>,
    diverged: &[Divergence],
    protects: bool,
    cx: &mut Context<Hangar>,
) -> Vec<AnyElement> {
    if diverged.is_empty() {
        return Vec::new();
    }
    let scope = lane.unwrap_or(0) as usize * 10_000;
    let resolve = |id: ElementId, label: &'static str, keys: Vec<String>, keep: Keep, cx: &mut Context<Hangar>| {
        let place = place.to_string();
        button_sm(id, label, Tone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
            let workspace = this.workspace_id();
            this.run(Command::Resolve { workspace, place: place.clone(), lane, keys: keys.clone(), keep });
            cx.notify();
        }))
    };
    let count = diverged.len();
    let what = if count == 1 { "1 difference".to_string() } else { format!("{count} differences") };
    let mut head = note(
        "status-alert",
        c().orange,
        format!("{what} between Studio and the files. Studio's edits there wait until you keep one side."),
    );
    if !protects {
        head = head.child(resolve(eid("keep-files-all", scope), "Keep files", Vec::new(), Keep::Files, cx));
    }
    head = head.child(resolve(eid("keep-studio-all", scope), "Keep Studio", Vec::new(), Keep::Studio, cx));
    let mut rows = vec![head.into_any_element()];
    for (i, d) in diverged.iter().enumerate() {
        let kind = match d.kind {
            DivergenceKind::Differs => "Differs",
            DivergenceKind::FilesOnly => "Only in files",
            DivergenceKind::StudioOnly => "Only in Studio",
        };
        let keys = vec![d.key.clone()];
        rows.push(
            card_row()
                .min_h(px(34.))
                .py(px(6.))
                .pl(px(40.))
                .child(meta(kind).w(px(96.)).flex_shrink_0())
                .child(div().min_w_0().truncate().text_color(rgb(c().text)).child(d.instance.clone()))
                .children(d.file.clone().map(|f| mono(f).min_w_0().truncate().text_color(rgb(c().faint))))
                .child(div().flex_1())
                .when(!protects, |r| {
                    r.child(resolve(eid("keep-files", scope + i), "Keep files", keys.clone(), Keep::Files, cx))
                })
                .child(resolve(eid("keep-studio", scope + i), "Keep Studio", keys, Keep::Studio, cx))
                .into_any_element(),
        );
    }
    rows
}

/// What is selected in a Studio, each synced instance a link that opens its file.
fn selection(id: ElementId, folder: &Path, selected: &[hangar_core::Selected]) -> Option<AnyElement> {
    if selected.is_empty() {
        return None;
    }
    let base = match &id {
        ElementId::NamedInteger(_, n) => *n as usize * 1000,
        _ => 0,
    };
    let items = selected.iter().enumerate().map(|(i, s)| {
        let name = s.instance.rsplit('/').next().unwrap_or(&s.instance).to_string();
        match s.file.clone() {
            Some(file) => {
                let path: PathBuf = folder.join(&file);
                link(eid("selected", base + i), name)
                    .text_color(rgb(c().text))
                    .tooltip(tip_text(format!("{} · open {file}", s.instance)))
                    .on_click(move |_, _, cx| cx.open_with_system(&path))
                    .into_any_element()
            }
            None => div()
                .id(eid("selected", base + i))
                .text_color(rgb(c().faint))
                .tooltip(tip_text(format!("{} is not synced from a file", s.instance)))
                .child(name)
                .into_any_element(),
        }
    });
    Some(
        card_row()
            .min_h(px(34.))
            .py(px(6.))
            .flex_wrap()
            .child(icon("search", 14., c().muted))
            .child(meta("Selected in Studio"))
            .children(items)
            .into_any_element(),
    )
}

/// A lane as an indented sub-row: its number and agent, its Studio and sync, then what needs the
/// user in it.
fn lane_rows(view: &Hangar, lane: &LaneStudio, mode: &SyncMode, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    let workspace = view.workspace();
    let n = lane.lane as usize;
    let key = (workspace.places.iter().position(|p| p.name == lane.place).unwrap_or(0) * 100 + n) * 10;
    let agents: Vec<(usize, String)> = workspace
        .agents
        .iter()
        .enumerate()
        .filter(|(_, a)| a.live() && a.place == lane.place && a.lane == lane.lane)
        .map(|(i, a)| (i, a.title.clone()))
        .collect();
    let studio = lane.studio;
    let (place, number, folder) = (lane.place.clone(), lane.lane, lane.folder.clone());
    let close = place.clone();
    let playtest = lane.playtest.map(|players| match players {
        0 => "Playtest · server".to_string(),
        1 => "Playtest · 1 player".to_string(),
        n => format!("Playtest · {n} players"),
    });
    let row = card_row()
        .min_h(px(36.))
        .py(px(6.))
        .pl(px(42.))
        .child(icon("window", 14., c().muted))
        .child(row_title(format!("Lane {}", lane.lane)).flex_shrink_0())
        .children(agents.into_iter().map(|(index, title)| {
            link(eid("lane-agent", key + index), title)
                .min_w_0()
                .truncate()
                .flex_shrink(1.)
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(index), cx)))
        }))
        .child(tag(if studio == Studio::Hidden { "Hidden" } else { "Shown" }))
        .child(view.sync_dot(&lane.place, lane.lane, lane.sync.state))
        .child(
            sync_link(eid("lane-sync", key), &lane.sync, mode, place.clone(), number, cx)
                .text_size(TEXT_SM)
                .flex_shrink(1.),
        )
        .children(playtest.map(tag))
        .child(div().flex_1())
        .children(lane.sync.journal.clone().map(|journal| {
            link(eid("lane-journal", key), "Journal")
                .text_size(TEXT_SM)
                .tooltip(tip("Copies of the files two-way sync overwrote or deleted in this lane"))
                .on_click(move |_, _, cx| {
                    let _ = std::fs::create_dir_all(&journal);
                    cx.open_with_system(&journal);
                })
        }))
        .child(
            icon_button(eid("lane-folder", key), "folder", "Open folder")
                .on_click(move |_, _, cx| cx.open_with_system(&folder)),
        )
        .child(
            button_sm(eid("lane-toggle", key), if studio == Studio::Hidden { "Show" } else { "Hide" }, Tone::Secondary)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_studio(place.clone(), number, studio.toggled(), cx)),
                ),
        )
        .child(
            button_sm(eid("lane-close", key), "Close", Tone::Secondary).on_click(
                cx.listener(move |this, _, _, cx| this.set_studio(close.clone(), number, Studio::Closed, cx)),
            ),
        );
    let mut rows = vec![row.into_any_element()];
    if let Some(problem) = problem(&lane.sync) {
        rows.push(note("status-x", c().red, problem).pl(px(42.)).into_any_element());
    }
    if lane.sync.one_way {
        rows.push(one_way(view, eid("lane-bridge", key), cx).pl(px(42.)).into_any_element());
    }
    rows.extend(divergences(&lane.place, Some(lane.lane), &lane.sync.diverged, false, cx));
    rows.extend(selection(eid("lane-selection", key), &lane.folder, &lane.sync.selection));
    rows
}

/// "live 123456 · test 654321", leaving out an environment without one.
fn place_ids(place: &Place) -> String {
    let ids = hangar_core::Env::ALL
        .into_iter()
        .filter_map(|env| Some(format!("{} {}", env.label().to_lowercase(), place.ids.get(env)?)));
    ids.collect::<Vec<_>>().join(" · ")
}

/// Which MCP gives agents their Studio tools.
fn tools(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let current = view.workspace().studio_tools;
    list_card(StudioTools::ALL.into_iter().enumerate().map(|(index, tools)| {
        let note = match tools {
            StudioTools::Hangar => "Built in. Grows to cover every Studio job.",
            StudioTools::StudioMcp => "Studio's built-in MCP, for jobs Hangar doesn't cover yet.",
            StudioTools::Community => "The community Studio MCP.",
        };
        link_row(eid("tools", index))
            .on_click(cx.listener(move |this, _, _, cx| this.set_studio_tools(tools, cx)))
            .child(radio(current == tools))
            .child(row_title(tools.label()))
            .child(meta(note))
            .into_any_element()
    }))
}

/// The sync diagnostics sheet: each Studio's applied revision against the target's, every file
/// error, and the whole sync log.
pub fn sync_sheet(view: &Hangar, sheet: &SyncSheet, cx: &mut Context<Hangar>) -> Div {
    let workspace = view.workspace();
    let place = workspace.places.iter().find(|p| p.name == sheet.place);
    let mode = place.map(|p| p.mode.clone()).unwrap_or_default();
    let sync = match sheet.lane {
        0 => place.map(|p| p.sync.clone()),
        lane => view
            .studios
            .iter()
            .find(|s| s.workspace == workspace.id && s.place == sheet.place && s.lane == lane)
            .map(|s| s.sync.clone()),
    }
    .unwrap_or_default();
    let title = match sheet.lane {
        0 => format!("{} sync", sheet.place),
        lane => format!("{}, lane {lane} sync", sheet.place),
    };
    let section = |label: String| meta(label).font_weight(FontWeight::MEDIUM).px(px(20.)).pt(px(16.)).pb(px(6.));
    let studios: Vec<AnyElement> = sync
        .studios
        .iter()
        .map(|s| {
            let who = s.pid.map(|pid| format!("Studio {pid}")).unwrap_or_else(|| "Studio".into());
            let (text, color) = match (&s.problem, s.applied) {
                (Some(problem), _) => (format!("{who} {problem}"), c().red),
                (None, Some(applied)) if applied >= sync.revision => {
                    (format!("{who}: revision {applied}, up to date"), c().green)
                }
                (None, Some(applied)) => (format!("{who}: revision {applied} of {}", sync.revision), c().yellow),
                (None, None) => (format!("{who}: catching up to revision {}", sync.revision), c().muted),
            };
            div().px(px(20.)).py(px(3.)).text_color(rgb(color)).child(text).into_any_element()
        })
        .collect();
    let log = sheet.log.clone().unwrap_or_else(|| sync.log.clone());
    div()
        .pb(px(20.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(20.))
                .pr(px(12.))
                .pt(px(14.))
                .child(sync_dot(sync.state))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(15.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c().title))
                        .child(title),
                )
                .child(kbd("Esc"))
                .child(
                    icon_button("sync-close", "x", "Close")
                        .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
                ),
        )
        .child(meta(sync_label(&sync, &mode)).px(px(20.)).pl(px(44.)))
        .when(mode == SyncMode::Hangar, |d| {
            d.child(section("Studios".into())).child(if studios.is_empty() {
                div().px(px(20.)).text_color(rgb(c().faint)).child("No Studio syncs it right now.").into_any_element()
            } else {
                div().flex().flex_col().children(studios).into_any_element()
            })
        })
        .when(!sync.errors.is_empty(), |d| {
            d.child(section(format!("File errors {}", sync.errors.len()))).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(sync.errors.iter().map(|e| mono(e.clone()).px(px(20.)).text_color(rgb(c().red)))),
            )
        })
        .child(section(format!("Log {}", log.len())))
        .child(
            div()
                .id("sync-log")
                .mx(px(20.))
                .max_h(px(300.))
                .overflow_y_scroll()
                .rounded(px(6.))
                .bg(rgb(c().panel))
                .py(px(6.))
                .when(log.is_empty(), |d| d.child(meta("Nothing logged yet.").px(px(10.))))
                .children(log.into_iter().map(|line| mono(line).px(px(10.)).text_color(rgb(c().muted)))),
        )
}

impl Hangar {
    /// Closes every hidden lane Studio of this game.
    pub fn close_hidden(&mut self, cx: &mut Context<Self>) {
        let id = self.workspace_id();
        let hidden: Vec<(String, u8)> = self
            .studios
            .iter()
            .filter(|s| s.workspace == id && s.studio == Studio::Hidden)
            .map(|s| (s.place.clone(), s.lane))
            .collect();
        for (place, lane) in hidden {
            self.set_studio(place, lane, Studio::Closed, cx);
        }
    }

    /// Asks the host for the whole log of the sync diagnostics sheet's target.
    pub fn request_sync_log(&mut self) {
        let workspace = self.workspace_id();
        self.diff_seq += 1;
        let id = self.diff_seq;
        let tail = {
            let Some(crate::forms::Overlay::Sync(sheet)) = &self.overlay else { return };
            self.sync_of(&sheet.place, sheet.lane).and_then(|s| s.log.last().cloned())
        };
        let Some(crate::forms::Overlay::Sync(sheet)) = &mut self.overlay else { return };
        (sheet.request, sheet.tail) = (id, tail);
        let (place, lane) = (sheet.place.clone(), sheet.lane);
        self.link.send(&crate::ipc::ToHost::SyncLog { id, workspace, place, lane });
    }

    /// The sync of this game's place `place` (`lane` 0) or one of its open lanes.
    pub fn sync_of(&self, place: &str, lane: u8) -> Option<&SyncStatus> {
        let workspace = self.workspace();
        match lane {
            0 => workspace.places.iter().find(|p| p.name == place).map(|p| &p.sync),
            lane => self
                .studios
                .iter()
                .find(|s| s.workspace == workspace.id && s.place == place && s.lane == lane)
                .map(|s| &s.sync),
        }
    }

    pub fn open_sync(&mut self, place: String, lane: u8, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = SyncSheet { place, lane, request: 0, log: None, tail: None };
        self.show(crate::forms::Overlay::Sync(sheet), None, window, cx);
        self.request_sync_log();
    }

    /// The host's answer to log request `id`.
    pub fn sync_log_answer(&mut self, id: u64, lines: Vec<String>, cx: &mut Context<Self>) {
        if let Some(crate::forms::Overlay::Sync(sheet)) = &mut self.overlay
            && sheet.request == id
        {
            sheet.log = Some(lines);
            cx.notify();
        }
    }

    /// After a snapshot: the open diagnostics sheet asks for the log again when it grew.
    pub fn refresh_sync_log(&mut self) {
        let Some(crate::forms::Overlay::Sync(sheet)) = &self.overlay else { return };
        let tail = self.sync_of(&sheet.place, sheet.lane).and_then(|s| s.log.last().cloned());
        if tail != sheet.tail {
            self.request_sync_log();
        }
    }

    /// Opens place `index`'s folder.
    pub fn open_place_folder(&self, index: usize, cx: &mut Context<Self>) {
        if let Some(place) = self.workspace().places.get(index) {
            cx.open_with_system(&place.folder);
        }
    }

    pub fn remove_place(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm(Confirm::RemovePlace(index), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::short_path;

    #[test]
    fn paths_show_inside_the_game_or_by_their_last_two_parts() {
        let game = Path::new(r"C:\Games\MyGame");
        assert_eq!(short_path(Some(game), &game.join("places").join("Lobby")), r"places\Lobby");
        assert_eq!(short_path(Some(game), Path::new(r"D:\Work\copies\Lobby")), r"…\copies\Lobby");
        assert_eq!(short_path(None, game), r"…\Games\MyGame");
        assert_eq!(short_path(Some(game), game), r"…\Games\MyGame", "the game folder itself");
    }
}

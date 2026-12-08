//! The Places page: each place's sync, tags for what its switches change, and its
//! disagreements, with the lanes agents work in (their Studios) as sub-rows. The switches
//! themselves are in the place's menu (`menu.rs`). Also the places of many games on one page
//! (Workspaces mode), and the sync diagnostics sheet a sync status opens.

use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Agent, Command, Divergence, DivergenceKind, Keep, LaneStudio, Level, OutputLine, Place, PlaceFlag, Studio,
    SyncMode, SyncState, SyncStatus, ago,
};

use crate::forms::Confirm;
use crate::ipc::ToHost;
use crate::menu::{MenuKind, menu_button, under};
use crate::overview::link;
use crate::pages::{body, column, page, top_bar};
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::{TipView, Tipped};
use crate::ui::*;
use crate::view::{Hangar, Page, eid, game_mark};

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
        .tip(tip(path.display().to_string()))
}

pub fn render(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let hidden = view.studios.iter().any(|s| s.workspace == workspace.id && s.studio == Studio::Hidden);
    let top = top_bar(icon("cube", 16., c().muted), "Places", None)
        .child(
            div()
                .id("places-info")
                .p(px(4.))
                .tip(tip("Each place syncs from its project folder. Each agent works in a lane: the place's folder \
                     in its own working copy, with a Studio of its own."))
                .child(icon("info", 14., c().faint)),
        )
        .child(div().flex_1())
        .when(hidden, |d| {
            d.child(
                button("close-hidden", "Close hidden", Tone::Secondary, None)
                    .tip(tip("Close every hidden lane Studio"))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(Confirm::CloseStudio(None), window, cx))),
            )
        })
        .child(
            button("import-place", "Import place", Tone::Secondary, Some("arrow-down"))
                .tip(tip("Make a project from a place open in Studio"))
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
    list = if workspace.places.is_empty() {
        let add = button("empty-add-place", "Add place", Tone::Primary, Some("plus"))
            .on_click(cx.listener(|this, _, window, cx| this.open_place(None, window, cx)));
        // Someone coming from Rojo Manager brings every project at once.
        let rojo_manager = crate::imports::rojo_manager_config().map(|_| {
            button("empty-rojo-manager", "Import from Rojo Manager", Tone::Secondary, Some("arrow-down"))
                .on_click(cx.listener(|this, _, window, cx| this.open_rojo_manager(window, cx)))
        });
        list.child(empty(
            "No places yet. A place syncs a Roblox place from its project folder.",
            Some(div().id("empty-actions").flex().gap(px(8.)).child(add).children(rojo_manager)),
        ))
    } else {
        list.child(div().flex().flex_col().gap(px(16.)).children(
            workspace.places.iter().enumerate().map(|(index, place)| place_card(view, view.current, index, place, cx)),
        ))
    };
    page(top, body("places").child(list))
}

/// How long a place shows as starting or stopping at most, when its sync never changes.
const SYNC_PENDING: Duration = Duration::from_secs(20);

impl Hangar {
    /// Starts or stops place `place`'s sync, and shows it as starting or stopping right away, until
    /// the host's snapshot shows it on or off (or `SYNC_PENDING` passes).
    pub fn set_sync(&mut self, place: usize, on: bool, cx: &mut Context<Self>) {
        let workspace = self.workspace_id();
        let Some(name) = self.workspace().places.get(place).map(|p| p.name.clone()) else { return };
        self.run(Command::Sync { workspace, place, on });
        let key = (workspace, name);
        self.sync_pending.insert(key.clone(), on);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYNC_PENDING).await;
            this.update(cx, |this, cx| {
                if this.sync_pending.get(&key) == Some(&on) {
                    this.sync_pending.remove(&key);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Whether place `name` of game `game` is starting (true) or stopping (false) after a click.
    pub fn pending_sync(&self, game: hangar_core::WorkspaceId, name: &str) -> Option<bool> {
        self.sync_pending.get(&(game, name.to_string())).copied()
    }

    /// Switches place `place` to Rojo, from its card's note that its toolchain lists Rojo. Edit
    /// place switches it back.
    fn use_rojo(&mut self, place: usize, cx: &mut Context<Self>) {
        let workspace = self.workspace_id();
        let Some(p) = self.workspace().places.get(place) else { return };
        let (name, ids, folder, project) = (p.name.clone(), p.ids, p.folder.clone(), p.project.clone());
        self.run(Command::EditPlace { workspace, place, ids, folder, project, mode: SyncMode::Rojo });
        self.toast(format!("{name} syncs with Rojo"), cx);
    }

    /// Keeps `keep`'s side where place `place`'s Studio (`lane` None) or its lane's and the files
    /// disagree, by key (none: all). The place's Keep buttons wait until the host answers.
    pub fn resolve(&mut self, place: String, lane: Option<u8>, keys: Vec<String>, keep: Keep) {
        self.diff_seq += 1;
        let (id, workspace) = (self.diff_seq, self.workspace_id());
        self.resolving.insert(id, (workspace, place.clone(), lane));
        self.link.send(&ToHost::Resolve { id, workspace, place, lane, keys, keep });
    }

    /// The host's answer to resolve request `id`: a toast, or a notice when it failed.
    pub fn resolve_answer(&mut self, id: u64, result: Result<String, String>, cx: &mut Context<Self>) {
        if self.resolving.remove(&id).is_none() {
            return;
        }
        match result {
            Ok(done) => self.toast(done, cx),
            Err(why) => self.show_notice(why),
        }
        cx.notify();
    }
}

/// Places across games (Workspaces mode): every place of the switcher's games, by game in the
/// sidebar's order, each card as the game's own Places page draws it, so syncs start and stop
/// from one page. A game without places is left out.
pub fn render_all(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let games = &view.account.workspaces;
    let top = top_bar(icon("cube", 16., c().muted), "Places", None);
    let mut list = column().max_w(px(TABLE));
    if !view.bridge.installed {
        list = list.child(div().mb(px(20.)).child(crate::pages::bridge(view, cx)));
    }
    let scope: Vec<usize> = view.scope().into_iter().filter(|&w| !games[w].places.is_empty()).collect();
    if scope.is_empty() {
        list = list.child(empty("No places yet. Add them from a game's Places page.", None));
    }
    for (i, w) in scope.into_iter().enumerate() {
        let game = &games[w];
        let syncing = game.places.iter().filter(|p| p.sync.state != SyncState::Off).count();
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(game_mark(&game.name, game.icon.as_deref(), 16.))
            .child(
                link(eid("all-places-game", w), game.name.clone())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(c().title))
                    .tip(tip("Open its Places page"))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_in(w, Page::Places, cx))),
            )
            .child(meta(format!("{syncing} of {} syncing", game.places.len())));
        let cards: Vec<AnyElement> =
            game.places.iter().enumerate().map(|(index, place)| place_card(view, w, index, place, cx)).collect();
        // The cards' buttons and menus act on the current game, so a press in them makes it this one.
        let section = div()
            .id(eid("all-places", w))
            .flex()
            .flex_col()
            .gap(px(10.))
            .when(i > 0, |d| d.mt(px(28.)))
            .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                if this.current != w {
                    this.select_game(w);
                    cx.notify();
                }
            }))
            .child(head)
            .children(cards);
        list = list.child(section);
    }
    page(top, body("all-places").child(list))
}

/// Place `index` of game `w` as one card: its row, what needs the user, then its lanes. Its
/// switches (two-way, protected, playtest sync, published lanes) live in its menu; the row tags
/// what they change: Protected, One-way, Playtest sync, Published lanes. Its buttons act on the
/// current game, which `w` must be by the time they are pressed.
fn place_card(view: &Hangar, w: usize, index: usize, place: &Place, cx: &mut Context<Hangar>) -> AnyElement {
    let key = place_key(w, index);
    let workspace = &view.account.workspaces[w];
    let sync = &place.sync;
    let hangar = place.mode == SyncMode::Hangar;
    let serving = sync.state != SyncState::Off;
    let pending = view.pending_sync(workspace.id, &place.name);
    let protects = hangar && workspace.protects(place);
    let only_files = hangar && !place.flag(PlaceFlag::TwoWay);
    let playtest = hangar && view.settings.playtest_sync && place.flag(PlaceFlag::PlaytestSync);
    let published = workspace.published(place).is_some() && place.mode != SyncMode::None;
    let published_lanes = published && place.flag(PlaceFlag::PublishedLanes);
    let menu_open = w == view.current && view.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Place(index));
    let more = format!("place-more-{w}-{index}");
    let old = old_bridge(view, sync, eid("place-bridge", key), cx);

    let switch_button = (place.mode != SyncMode::None).then(|| match pending {
        Some(starting) => button(eid("sync", key), if starting { "Starting" } else { "Stopping" }, Tone::Off, None),
        None => button(
            eid("sync", key),
            if serving { "Stop sync" } else { "Start sync" },
            Tone::Secondary,
            Some(if serving { "stop" } else { "play" }),
        )
        .on_click(cx.listener(move |this, _, _, cx| this.set_sync(index, !serving, cx))),
    });
    let dot = match pending {
        Some(true) if !serving => SyncState::Starting,
        _ => sync.state,
    };
    let head =
        card_row()
            .id(eid("place", key))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_menu(MenuKind::Place(index), e.position, Anchor::TopLeft, cx)
                }),
            )
            .child(view.sync_dot_in(workspace.id, &place.name, 0, dot))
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
                            .child(row_title(place.name.clone()).min_w_0().truncate().text_color(rgb(c().title)))
                            .child(tag(place.mode.label()))
                            .when(protects, |d| {
                                d.child(badge("lock", "Protected").id(eid("place-protected", key)).tip(tip(
                                    "Files never reach the Studio of the live place; its edits still come back",
                                )))
                            })
                            .when(only_files, |d| {
                                d.child(
                                    tag("One-way")
                                        .id(eid("place-one-way", key))
                                        .tip(tip("Edits made in Studio are not written to the files")),
                                )
                            })
                            .when(playtest, |d| {
                                d.child(
                                    tag("Playtest sync")
                                        .id(eid("place-playtest", key))
                                        .tip(tip("File edits also reach a running playtest's server")),
                                )
                            })
                            .when(published_lanes, |d| {
                                d.child(
                                    tag("Published lanes")
                                        .id(eid("place-published-lanes", key))
                                        .tip(tip("Lanes start from a copy of the published place")),
                                )
                            })
                            .when_some(sync.locked_by.clone(), |d, user| {
                                d.child(badge("user", format!("Synced by {user}")))
                            }),
                    )
                    .child(health(view, w, index, place, old.is_some(), cx)),
            )
            .children(switch_button)
            .child(
                menu_button(ghost_icon(eid("place-more", key), "dots", 26., 14., c().title), more.clone())
                    // While its menu is open, the tooltip would sit on top of it.
                    .when(menu_open, |d| d.bg(rgba(c().lift_hover)))
                    .when(!menu_open, |d| d.tip(tip("More")))
                    .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                        let at = under(&more, Anchor::TopRight, e.position());
                        this.open_menu(MenuKind::Place(index), at, Anchor::TopRight, cx)
                    })),
            );
    let mut rows = vec![head.into_any_element()];
    rows.extend(old.map(IntoElement::into_any_element));
    rows.extend(sync.warning.clone().map(|text| {
        let buttons = crate::rojo_view::buttons(view, index * 1000, &place.name, 0, sync, cx);
        note("status-alert", c().orange, text).children(buttons).into_any_element()
    }));
    rows.extend(divergences(view, w, &place.name, None, &sync.diverged, protects, cx));
    rows.extend(selection(eid("place-selection", key), &place.folder, &sync.selection));

    let lanes: Vec<&LaneStudio> =
        view.studios.iter().filter(|s| s.workspace == workspace.id && s.place == place.name).collect();
    for lane in lanes {
        rows.extend(lane_rows(view, w, lane, &place.mode, cx));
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
        .bg(rgba(c().lift_hover))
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
        .tip(tip("Sync diagnostics"))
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

/// A place's status line: its sync in a word (a link to its diagnostics), what went wrong when
/// something did, when an agent last worked on it, then its IDs and folder. A healthy place reads
/// calm: "Synced · agent 4 min ago". `old_bridge` says the note under the row covers the problem.
fn health(view: &Hangar, w: usize, index: usize, place: &Place, old_bridge: bool, cx: &mut Context<Hangar>) -> Div {
    let key = place_key(w, index);
    let workspace = &view.account.workspaces[w];
    let sync = &place.sync;
    let name = place.name.clone();
    let open = move |this: &mut Hangar, window: &mut Window, cx: &mut Context<Hangar>| {
        this.open_sync(name.clone(), 0, window, cx)
    };
    let word = match view.pending_sync(workspace.id, &place.name) {
        Some(true) if sync.state == SyncState::Off => "Starting".to_string(),
        Some(false) if sync.state != SyncState::Off => "Stopping".to_string(),
        _ => state_word(sync, &place.mode),
    };
    let word = link(eid("place-sync", key), word)
        .when(sync.state == SyncState::Error, |l| l.text_color(rgb(c().red)))
        .tip(tip("Sync diagnostics"))
        .on_click(cx.listener({
            let open = open.clone();
            move |this, _, window, cx| open(this, window, cx)
        }));
    let problem = shown_problem(sync, old_bridge).map(|problem| {
        div()
            .id(eid("place-problem", key))
            .min_w_0()
            .flex_shrink(1.)
            .truncate()
            .cursor_pointer()
            .text_color(rgb(c().red))
            .hover(|s| s.text_color(rgb(c().title)))
            .tip(tip(problem.clone()))
            .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx)))
            .child(problem)
    });
    // Hangar sync reads a Rojo project as it is; where the toolchain lists Rojo, say so, with a
    // switch for those who want Rojo itself.
    let listed = view.disk.rojo_listed(&place.folder).filter(|_| place.mode == SyncMode::Hangar);
    let rojo = listed.map(|file| {
        let note = div().id(eid("place-rojo-listed", key)).text_color(rgb(c().faint));
        let use_rojo = link(eid("place-use-rojo", key), "Use Rojo")
            .tip(tip("Sync with Rojo instead, without two-way sync, the sync barrier or the journal"))
            .on_click(cx.listener(move |this, _, _, cx| this.use_rojo(index, cx)));
        div()
            .flex()
            .flex_shrink_0()
            .gap(px(6.))
            .child(note.tip(tip("Hangar sync reads the same project")).child(format!("{file} lists Rojo")))
            .child(use_rojo)
    });
    let agent = last_agent(workspace, &place.name).map(|(agent, at)| {
        let when = match ago(at, SystemTime::now()) {
            now if now == "now" => "agent active now".to_string(),
            ago => format!("agent {ago}"),
        };
        let id = agent.id;
        link(eid("place-agent", key), when)
            .tip(tip(agent.title.clone()))
            .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(id), cx)))
    });
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .min_w_0()
        .text_size(TEXT_SM)
        .child(word)
        .children(problem)
        .children(agent)
        .children(
            Some(place_ids(place))
                .filter(|ids| !ids.is_empty())
                .map(|ids| mono(ids).flex_shrink_0().text_color(rgb(c().muted))),
        )
        .children(local_build(workspace, place).map(|why| {
            let local = div().id(eid("place-local", key)).flex_shrink_0().text_color(rgb(c().faint));
            local.tip(tip(why)).child("Local build")
        }))
        .children(rojo)
        .child(path_text(eid("place-path", key), workspace.folder.as_deref(), &place.folder))
}

/// Why Studio opens a place file built from the place's folder rather than its published place:
/// it has no place ID, or its game has no universe for the one it has. None when it opens published.
fn local_build(workspace: &hangar_core::Workspace, place: &Place) -> Option<String> {
    if workspace.published(place).is_some() {
        return None;
    }
    let why = match place.ids.live.or(place.ids.test) {
        None => "No place ID, so Studio opens a place built from its files".to_string(),
        Some(_) => "Its game has no universe for its place ID, so Studio opens a place built from its files. \
            Set the universe on the Game page"
            .to_string(),
    };
    Some(match place.protected {
        true => format!("{why}. Protected works once it opens the live place."),
        false => format!("{why}."),
    })
}

/// A sync's state in a word or two, for the status line; the diagnostics sheet says more.
fn state_word(sync: &SyncStatus, mode: &SyncMode) -> String {
    match (sync.state, mode) {
        (_, SyncMode::None) => "No sync".into(),
        (SyncState::Serving, SyncMode::Hangar) if sync.studios.is_empty() => "No Studio".into(),
        (SyncState::Serving, SyncMode::Hangar) => "Syncing".into(),
        (SyncState::Connected, _) => "Synced".into(),
        (SyncState::Error, _) => "Error".into(),
        _ => sync_label(sync, mode),
    }
}

/// The problem a status line shows: the sync's, unless the old bridge note covers it, when only
/// file errors are left to say.
fn shown_problem(sync: &SyncStatus, old_bridge: bool) -> Option<String> {
    match old_bridge {
        false => problem(sync),
        true => problem(&SyncStatus { problem: None, ..sync.clone() }),
    }
}

/// The agent that last did something on `place`, and when.
fn last_agent<'a>(workspace: &'a hangar_core::Workspace, place: &str) -> Option<(&'a hangar_core::Agent, SystemTime)> {
    let worked = workspace.agents.iter().filter(|a| a.place == place);
    worked.filter_map(|a| Some((a, a.events.last()?.at))).max_by_key(|(_, at)| *at)
}

/// A note when the place's or lane's Studio runs an older bridge than this Hangar ships, with
/// Update bridge right there. Studio loads plugins only when it starts, so it says to restart; once
/// the plugin is updated, that is all it says.
fn old_bridge(view: &Hangar, sync: &SyncStatus, id: ElementId, cx: &mut Context<Hangar>) -> Option<Div> {
    let loaded = sync.bridge.filter(|loaded| *loaded < view.bridge.bundled)?;
    let bundled = view.bridge.bundled;
    // Never "bridge 20" for a build of 21 that only counts as 20.
    let (runs, ships) = match loaded {
        _ if sync.older_build => (format!("an older build of bridge {bundled}"), "a newer one".to_string()),
        0 => ("an old bridge".to_string(), format!("bridge {bundled}")),
        loaded => (format!("bridge {loaded}"), format!("bridge {bundled}")),
    };
    if view.bridge.current() {
        let text = format!("Studio still runs {runs}. Restart it to load {ships}.");
        return Some(note("status-alert", c().orange, text));
    }
    let failed = match &view.bridge.last {
        Some(Err(error)) if !view.bridge.installing => Some(error.clone()),
        _ => None,
    };
    let (text, color) = match failed {
        Some(error) => (format!("Could not update the bridge: {error}"), c().red),
        None => (
            format!("Studio runs {runs}; Hangar ships {ships}. Update it, then restart Studio to load it."),
            c().orange,
        ),
    };
    let installing = view.bridge.installing;
    let button = button_sm(id, if installing { "Installing" } else { "Update bridge" }, Tone::Secondary);
    let button =
        if installing { button } else { button.on_click(cx.listener(|this, _, _, cx| this.install_bridge(cx))) };
    Some(note("status-alert", color, text).child(button))
}

/// Where a place's or lane's Studio and files disagree: one line on what waits, Keep files and
/// Keep Studio for all, then each disagreement with its own. A protected place only keeps Studio.
/// The buttons wait while a choice for the place or lane is on its way.
fn divergences(
    view: &Hangar,
    w: usize,
    place: &str,
    lane: Option<u8>,
    diverged: &[Divergence],
    protects: bool,
    cx: &mut Context<Hangar>,
) -> Vec<AnyElement> {
    if diverged.is_empty() {
        return Vec::new();
    }
    let scope = (place_key(w, 0) * 100 + lane.unwrap_or(0) as usize) * 10_000;
    let workspace = view.workspace_id();
    let busy = view.resolving.values().any(|(w, p, l)| *w == workspace && p == place && *l == lane);
    let resolve = |id: ElementId, label: &'static str, keys: Vec<String>, keep: Keep, cx: &mut Context<Hangar>| {
        if busy {
            return button_sm(id, label, Tone::Off);
        }
        let place = place.to_string();
        button_sm(id, label, Tone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
            this.resolve(place.clone(), lane, keys.clone(), keep);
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
        let name = hangar_core::path_names(&s.instance).pop().unwrap_or_else(|| s.instance.clone());
        match s.file.clone() {
            Some(file) => {
                let path: PathBuf = folder.join(&file);
                link(eid("selected", base + i), name)
                    .text_color(rgb(c().text))
                    .tip(tip(format!("{} · open {file}", s.instance)))
                    .on_click(move |_, _, cx| cx.open_with_system(&path))
                    .into_any_element()
            }
            None => div()
                .id(eid("selected", base + i))
                .text_color(rgb(c().faint))
                .tip(tip(format!("{} is not synced from a file", s.instance)))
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

/// A lane of game `w` as an indented sub-row: its number and agent, its Studio and sync, then what
/// needs the user in it.
fn lane_rows(view: &Hangar, w: usize, lane: &LaneStudio, mode: &SyncMode, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    let workspace = &view.account.workspaces[w];
    let n = lane.lane as usize;
    let key = (place_key(w, workspace.places.iter().position(|p| p.name == lane.place).unwrap_or(0)) * 100 + n) * 10;
    let agents: Vec<(hangar_core::AgentId, String)> = workspace
        .agents
        .iter()
        .filter(|a| (a.live() || a.connected) && a.place == lane.place && a.lane == lane.lane)
        .map(|a| (a.id, a.title.clone()))
        .collect();
    let studio = lane.studio;
    let (place, number, folder) = (lane.place.clone(), lane.lane, lane.folder.clone());
    let close = workspace.places.iter().position(|p| p.name == lane.place).map(|place| crate::hidden::LaneRef {
        workspace: workspace.id,
        place,
        lane: number,
    });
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
        .children(agents.into_iter().map(|(id, title)| {
            link(eid("lane-agent", key + id.0 as usize), title)
                .min_w_0()
                .truncate()
                .flex_shrink(1.)
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(id), cx)))
        }))
        .child(tag(if studio == Studio::Hidden { "Hidden" } else { "Shown" }))
        .child(view.sync_dot_in(workspace.id, &lane.place, lane.lane, lane.sync.state))
        .child(
            sync_link(eid("lane-sync", key), &lane.sync, mode, place.clone(), number, cx)
                .text_size(TEXT_SM)
                .min_w_0()
                .truncate()
                .flex_shrink(1.),
        )
        .children(playtest.map(tag))
        .child(div().flex_1())
        .children(lane.sync.journal.clone().map(|journal| {
            link(eid("lane-journal", key), "Journal")
                .text_size(TEXT_SM)
                .tip(tip("Copies of the files two-way sync overwrote or deleted in this lane"))
                .on_click(move |_, _, cx| {
                    let _ = std::fs::create_dir_all(&journal);
                    cx.open_with_system(&journal);
                })
        }))
        .child(
            icon_button(eid("lane-folder", key), "folder", "Open folder")
                .on_click(move |_, _, cx| cx.open_with_system(&folder)),
        )
        .child({
            let label = if studio == Studio::Hidden { "Show" } else { "Hide" };
            match view.studio_pending(workspace.id, &place, number) {
                true => button_sm(eid("lane-toggle", key), label, Tone::Off),
                false => button_sm(eid("lane-toggle", key), label, Tone::Secondary).on_click(
                    cx.listener(move |this, _, _, cx| this.set_studio(place.clone(), number, studio.toggled(), cx)),
                ),
            }
        })
        .child(
            // Closing asks first, as in the Studios sheet.
            button_sm(eid("lane-close", key), "Close", Tone::Secondary).on_click(cx.listener(
                move |this, _, window, cx| {
                    if let Some(lane) = close {
                        this.confirm(Confirm::CloseStudio(Some(lane)), window, cx);
                    }
                },
            )),
        );
    let mut rows = vec![row.into_any_element()];
    let old = old_bridge(view, &lane.sync, eid("lane-bridge", key), cx);
    if let Some(problem) = shown_problem(&lane.sync, old.is_some()) {
        rows.push(note("status-x", c().red, problem).pl(px(42.)).into_any_element());
    }
    rows.extend(old.map(|old| old.pl(px(42.)).into_any_element()));
    rows.extend(lane.sync.warning.clone().map(|text| {
        let buttons = crate::rojo_view::buttons(view, key, &lane.place, lane.lane, &lane.sync, cx);
        note("status-alert", c().orange, text).pl(px(42.)).children(buttons).into_any_element()
    }));
    rows.extend(divergences(view, w, &lane.place, Some(lane.lane), &lane.sync.diverged, false, cx));
    rows.extend(selection(eid("lane-selection", key), &lane.folder, &lane.sync.selection));
    rows
}

/// "live 123456 · test 654321", leaving out an environment without one.
/// The number a place's element ids end in, unique across games: hover glows are keyed by id, so
/// two games' first places must not share one (Places with every game shown).
fn place_key(w: usize, index: usize) -> usize {
    w * 1_000 + index
}

fn place_ids(place: &Place) -> String {
    let ids = hangar_core::Env::ALL
        .into_iter()
        .filter_map(|env| Some(format!("{} {}", env.label().to_lowercase(), place.ids.get(env)?)));
    ids.collect::<Vec<_>>().join(" · ")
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
    // A stopped place's sheet offers the one thing to do next.
    let start = workspace
        .places
        .iter()
        .position(|p| p.name == sheet.place)
        .filter(|_| sheet.lane == 0 && sync.state == SyncState::Off && mode != SyncMode::None)
        .map(|place| match view.pending_sync(workspace.id, &sheet.place) {
            Some(true) => button("sync-start", "Starting", Tone::Off, None),
            _ => button("sync-start", "Start sync", Tone::Secondary, Some("play"))
                .on_click(cx.listener(move |this, _, _, cx| this.set_sync(place, true, cx))),
        });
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
                        .min_w_0()
                        .text_size(px(15.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c().title))
                        .child(title),
                )
                .children(start)
                .child(
                    close_button("sync-close")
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
            // Many errors scroll, so the log under them stays in the window.
            d.child(section(format!("File errors {}", sync.errors.len()))).child(
                div().id("sync-errors").flex().flex_col().gap(px(2.)).max_h(px(160.)).overflow_y_scroll().children(
                    sync.errors.iter().map(|e| mono(e.clone()).flex_shrink_0().px(px(20.)).text_color(rgb(c().red))),
                ),
            )
        })
        .child(section(if log.is_empty() { "Log".into() } else { format!("Log {}", log.len()) }))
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

/// Output line `index` of `agent` as the agent page shows it: each synced script it names is a link
/// that opens the file at its line (Settings picks the editor). An unfolded error or warning adds
/// Copy for agent, which copies a prompt to fix it.
pub fn output_text(
    view: &Hangar,
    agent: &Agent,
    index: usize,
    unfolded: bool,
    color: u32,
    cx: &mut Context<Hangar>,
) -> Div {
    let line = &agent.output[index];
    let text = div().min_w_0().text_color(rgb(color)).when(!unfolded, |d| d.truncate());
    let text = if line.refs.is_empty() {
        text.child(line.text.clone())
    } else {
        let refs = line.refs.clone();
        let ranges: Vec<std::ops::Range<usize>> = refs.iter().map(|r| r.span.0..r.span.1).collect();
        let underline = HighlightStyle {
            underline: Some(UnderlineStyle { thickness: px(1.), color: Some(rgb(color).into()), wavy: false }),
            ..Default::default()
        };
        let styled = StyledText::new(line.text.clone()).with_highlights(ranges.iter().map(|r| (r.clone(), underline)));
        let editor = view.settings.editor;
        let cwd = agent.cwd.clone();
        let tips: Vec<(std::ops::Range<usize>, String)> = refs
            .iter()
            .zip(&ranges)
            .map(|(r, range)| (range.clone(), format!("Open {}:{}", shown_file(cwd.as_deref(), &r.file), r.line)))
            .collect();
        text.child(
            InteractiveText::new(eid("output-text", index), styled)
                .on_click(ranges, move |at, _, cx| {
                    cx.stop_propagation();
                    if let Some(r) = refs.get(at) {
                        crate::editor::open(editor, &r.file, r.line);
                    }
                })
                .tooltip(move |char, _, cx| {
                    let (_, text) = tips.iter().find(|(range, _)| range.contains(&char))?;
                    Some(cx.new(|_| TipView(tip(text.clone()))).into())
                }),
        )
    };
    let actionable = unfolded && line.level >= Level::Warning;
    div().flex().flex_col().flex_1().min_w_0().gap(px(4.)).child(text).when(actionable, |d| {
        let id = agent.id;
        d.child(
            // The log is monospace; its buttons are not.
            div().flex().pb(px(4.)).font_family(FONT).child(
                button_sm(eid("output-for-agent", index), "Copy for agent", Tone::Secondary)
                    .tip(tip("Copy a prompt with this error, its stack and the code around it"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        // Made on the click, not each frame: it reads the scripts it quotes.
                        let agents = this.account.workspaces.iter().flat_map(|w| &w.agents);
                        let agent = agents.filter(|a| a.id == id).find(|a| index < a.output.len());
                        let Some(prompt) = agent.map(|agent| fix_prompt(agent, index)) else { return };
                        cx.write_to_clipboard(ClipboardItem::new_string(prompt));
                        this.toast("Prompt copied", cx);
                    })),
            ),
        )
    })
}

/// `file` relative to the agent's working folder when inside it.
fn shown_file(cwd: Option<&Path>, file: &Path) -> String {
    cwd.and_then(|cwd| file.strip_prefix(cwd).ok()).unwrap_or(file).display().to_string()
}

/// A prompt to paste into an agent: Output line `index` (an error or warning), the stack lines
/// Studio printed after it, and a few lines of each synced script they name around its line.
pub fn fix_prompt(agent: &Agent, index: usize) -> String {
    let line = &agent.output[index];
    let what = if line.level == Level::Error { "error" } else { "warning" };
    let mut out =
        format!("Studio printed this {what} in place {}, lane {}:\n\n{}\n", agent.place, agent.lane, line.text);
    // Studio prints a stack as info lines: Stack Begin, a Script line per frame, Stack End.
    let stack: Vec<&OutputLine> = agent.output[index + 1..]
        .iter()
        .take_while(|l| l.level == Level::Info && (l.text.starts_with("Stack ") || l.text.starts_with("Script '")))
        .filter(|l| l.text.starts_with("Script '"))
        .collect();
    if !stack.is_empty() {
        out.push_str("\nStack:\n");
        for l in &stack {
            out.push_str(&format!("  {}\n", l.text));
        }
    }
    let mut seen = Vec::new();
    for r in line.refs.iter().chain(stack.iter().flat_map(|l| &l.refs)) {
        if seen.contains(&(&r.file, r.line)) {
            continue;
        }
        seen.push((&r.file, r.line));
        out.push_str(&format!("\n{}:{}\n", shown_file(agent.cwd.as_deref(), &r.file), r.line));
        if let Ok(source) = std::fs::read_to_string(&r.file) {
            out.push_str(&excerpt(&source, r.line, 3));
        }
    }
    out.push_str("\nFind the cause and fix it.\n");
    out
}

/// Lines `line - around` to `line + around` of `source`, numbered, the failing one marked.
fn excerpt(source: &str, line: u32, around: u32) -> String {
    let line = line.max(1) as usize;
    let first = line.saturating_sub(around as usize).max(1);
    let lines = source.lines().enumerate().skip(first - 1).take(line - first + 1 + around as usize);
    lines.map(|(i, text)| format!("{} {:>4} | {text}\n", if i + 1 == line { ">" } else { " " }, i + 1)).collect()
}

impl Hangar {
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

    /// Opens place `index` in a shown Studio: its published place, or a place file built from its
    /// folder. Hangar's bridge connects it on its own; it syncs while the place's sync runs.
    pub fn open_in_studio(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(place) = self.workspace().places.get(index) else { return };
        let place = place.name.clone();
        let toast = format!("Opening {place} in Studio");
        self.set_studio(place, 0, Studio::Shown, cx);
        self.toast(toast, cx);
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
        let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let game = root.join("Games").join("MyGame");
        let shown = |parts: &[&str]| parts.join(std::path::MAIN_SEPARATOR_STR);
        assert_eq!(short_path(Some(&game), &game.join("places").join("Lobby")), shown(&["places", "Lobby"]));
        let elsewhere = root.join("Work").join("copies").join("Lobby");
        assert_eq!(short_path(Some(&game), &elsewhere), shown(&["…", "copies", "Lobby"]));
        assert_eq!(short_path(None, &game), shown(&["…", "Games", "MyGame"]));
        assert_eq!(short_path(Some(&game), &game), shown(&["…", "Games", "MyGame"]), "the game folder itself");
    }
}

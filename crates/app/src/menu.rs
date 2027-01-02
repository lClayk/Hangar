//! Menus: the games menu (games, or workspaces in Workspaces mode), the agent menu (the agent page's More, and right-click on an agent),
//! Activity's agent filter, a place's menu, Settings' editor picker, and right-click menus anchored
//! at the cursor. One is open at a time (`Hangar::menu`). Up and Down move its one highlight, which the
//! pointer moves too; Enter picks, Escape or a click outside closes.
//!
//! A new menu is a `MenuKind` (where it opens and how wide it is), its rows in `Hangar::menu_rows`
//! and what each `MenuAction` does in `Hangar::pick`. Open one with `Hangar::open_menu`; for a
//! right-click menu pass the click's position: `.on_mouse_down(MouseButton::Right, cx.listener(
//! |this, e: &MouseDownEvent, _, cx| this.open_menu(MenuKind::..., e.position, cx)))`. A menu
//! button wraps itself in `menu_button` and opens its menu at `under`, so the menu sits below the
//! button wherever on it the click landed.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{AgentId, Choice, Command, Editor, PlaceFlag, RojoAction, RojoState, RulePreset, Studio};

use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, Picked, Section, TITLE_BAR, TITLE_INSET, all_games_mark, eid, game_mark};

thread_local! {
    /// Where each menu button was drawn last, by its id.
    static BUTTONS: RefCell<HashMap<SharedString, Bounds<Pixels>>> = RefCell::default();
}

/// `button`, recording where it is drawn under `id` for `under`.
pub fn menu_button(button: Stateful<Div>, id: impl Into<SharedString>) -> Stateful<Div> {
    let id = id.into();
    let track = canvas(
        move |bounds, _, _| {
            BUTTONS.with_borrow_mut(|buttons| {
                buttons.insert(id, bounds);
            })
        },
        |_, _, _, _| {},
    );
    button.relative().child(track.absolute().inset_0())
}

/// Where a menu from button `id` (see `menu_button`) opens: just below it, its `corner` lined up
/// with the button's matching side. `click` until the button has been drawn.
pub fn under(id: &str, corner: Anchor, click: Point<Pixels>) -> Point<Pixels> {
    let Some(bounds) = BUTTONS.with_borrow(|buttons| buttons.get(id).copied()) else { return click };
    let y = bounds.bottom() + px(4.);
    match corner {
        Anchor::TopRight | Anchor::BottomRight => point(bounds.right(), y),
        _ => point(bounds.left(), y),
    }
}

/// Which menu is open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// Under the game name in the title bar: the games, or in Workspaces mode the workspaces.
    Games,
    /// The Game page's Workspace picker (Workspaces mode).
    GameGroup,
    /// What can be done with an agent, by id: the agent page's More, or right-click on an agent row.
    Agent(AgentId),
    /// Activity's agent filter.
    ActivityAgent,
    /// Right-click on key `index` on the Keys page.
    Key(usize),
    /// The Rules page's Presets.
    RulePresets,
    /// What can be done with place `index`, and its switches: its More, or right-click on its row.
    Place(usize),
    /// Settings' "Open files in" picker.
    Editor,
}

impl MenuKind {
    fn width(self) -> f32 {
        match self {
            MenuKind::Games => 250.,
            MenuKind::Agent(_) | MenuKind::RulePresets | MenuKind::GameGroup => 210.,
            MenuKind::ActivityAgent => 230.,
            MenuKind::Key(_) | MenuKind::Place(_) | MenuKind::Editor => 190.,
        }
    }
}

/// The open menu: what it is, the window point it opens from, and its highlighted item.
pub struct OpenMenu {
    pub kind: MenuKind,
    pub at: Point<Pixels>,
    /// Which corner of the menu sits at `at`.
    pub corner: Anchor,
    /// An index into the menu's items (rows that can be picked), not its rows.
    pub selected: Option<usize>,
}

/// What picking a menu item does.
#[derive(Clone, Copy)]
pub enum MenuAction {
    Workspace(usize),
    /// Picks a workspace in the switcher, by its index in `Account::groups`; None for All games.
    Group(Option<usize>),
    NewGroup,
    /// Edits the picked workspace: its name and games.
    EditGroup,
    /// Puts the current game in a workspace, by its index in `Account::groups`, or in none.
    SetGroup(Option<usize>),
    NewGame,
    Settings,
    Help,
    Rename(usize),
    CopyGoal(usize),
    ToggleStudio(usize),
    OpenFolder(usize),
    EndSession(usize),
    RemoveAgent(usize),
    /// Activity shows only this agent's events, or everyone's.
    FilterAgent(Option<AgentId>),
    EditKey(usize),
    RecheckKey(usize),
    RemoveKey(usize),
    /// None goes back to the default rules, or on Default rules to Hangar's own.
    RulePreset(Option<RulePreset>),
    /// Starts or stops place `index`'s sync.
    SyncPlace(usize, bool),
    EditPlace(usize),
    /// Opens place `index` in a shown Studio.
    OpenInStudio(usize),
    /// Flips one of place `.0`'s switches.
    PlaceFlag(usize, PlaceFlag),
    OpenPlaceFolder(usize),
    /// Opens place `index`'s journal: copies of the files two-way sync overwrote or deleted.
    OpenJournal(usize),
    /// Connects or disconnects the Rojo in place `.0`'s Studio.
    RojoConnect(usize, bool),
    PullPlace(usize),
    PlaceBackups(usize),
    /// Installs the tools and packages place `index`'s project names.
    InstallTools(usize),
    RemovePlace(usize),
    SetEditor(Editor),
}

/// What leads a menu item.
pub enum Lead {
    Icon(&'static str),
    /// A game's mark: its name and icon (see `game_mark`).
    Avatar(String, Option<String>),
    /// All games' mark in the Workspaces switcher.
    AllGames,
    /// An agent's status icon.
    Status(hangar_core::Status),
}

/// One row of a menu.
pub enum Row {
    /// Something to pick. A `danger` item draws in red; `checked` marks the current one; `keys` is
    /// its shortcut, in faint; `badge` is another game's waiting approvals, in orange.
    Item {
        lead: Lead,
        label: SharedString,
        keys: Option<&'static str>,
        danger: bool,
        checked: bool,
        badge: usize,
        action: MenuAction,
    },
    /// A hairline between groups.
    Rule,
    /// A small muted heading over a group.
    Label(&'static str),
}

fn item(lead: Lead, label: impl Into<SharedString>, action: MenuAction) -> Row {
    Row::Item { lead, label: label.into(), keys: None, danger: false, checked: false, badge: 0, action }
}

fn danger(lead: &'static str, label: &'static str, action: MenuAction) -> Row {
    Row::Item {
        lead: Lead::Icon(lead),
        label: label.into(),
        keys: None,
        danger: true,
        checked: false,
        badge: 0,
        action,
    }
}

impl Hangar {
    /// Opens `kind` from window point `at`, or closes it when it is the one open.
    pub fn open_menu(&mut self, kind: MenuKind, at: Point<Pixels>, corner: Anchor, cx: &mut Context<Self>) {
        self.menu = match &self.menu {
            Some(open) if open.kind == kind => None,
            _ => Some(OpenMenu { kind, at, corner, selected: None }),
        };
        self.overlay_seq += 1;
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
    }

    /// The rows of menu `kind`, as they are now.
    fn menu_rows(&self, kind: MenuKind) -> Vec<Row> {
        match kind {
            MenuKind::Games if self.grouped() => self.workspace_rows(),
            MenuKind::GameGroup => {
                let mine = self.workspace().group.as_ref();
                let mut rows: Vec<Row> = (self.account.groups().into_iter().enumerate())
                    .map(|(index, name)| Row::Item {
                        lead: Lead::Avatar(name.clone(), None),
                        checked: mine == Some(&name),
                        label: name.into(),
                        keys: None,
                        danger: false,
                        badge: 0,
                        action: MenuAction::SetGroup(Some(index)),
                    })
                    .collect();
                rows.push(Row::Item {
                    lead: Lead::Icon("minus"),
                    label: "None".into(),
                    keys: None,
                    danger: false,
                    checked: mine.is_none(),
                    badge: 0,
                    action: MenuAction::SetGroup(None),
                });
                rows
            }
            MenuKind::Games => {
                let mut rows = vec![Row::Label("Games")];
                rows.extend(self.account.workspaces.iter().enumerate().map(|(index, workspace)| Row::Item {
                    lead: Lead::Avatar(workspace.name.clone(), workspace.icon.clone()),
                    label: workspace.name.clone().into(),
                    keys: None,
                    danger: false,
                    checked: index == self.current,
                    badge: if index == self.current { 0 } else { workspace.pending().count() },
                    action: MenuAction::Workspace(index),
                }));
                rows.extend([
                    item(Lead::Icon("plus"), "New game", MenuAction::NewGame),
                    Row::Rule,
                    Row::Item {
                        lead: Lead::Icon("gear"),
                        label: "Settings".into(),
                        keys: Some("Ctrl ,"),
                        danger: false,
                        checked: false,
                        badge: 0,
                        action: MenuAction::Settings,
                    },
                    item(Lead::Icon("help"), "Help and feedback", MenuAction::Help),
                ]);
                rows
            }
            MenuKind::Agent(id) => {
                let Some(agent) = self.agent_index(id) else { return Vec::new() };
                let found = &self.workspace().agents[agent];
                let mut rows = Vec::new();
                // Only an open session's lane has a Studio of its own to show.
                if found.connected && found.lane > 0 {
                    let label = if found.studio == Studio::Shown { "Hide Studio" } else { "Show Studio" };
                    rows.push(item(Lead::Icon("window"), label, MenuAction::ToggleStudio(agent)));
                }
                if self.lane_folder(agent).is_some() {
                    rows.push(item(Lead::Icon("folder"), "Open lane folder", MenuAction::OpenFolder(agent)));
                }
                // A session that never named its task has no goal to copy.
                if !found.goal.is_empty() {
                    rows.push(item(Lead::Icon("copy"), "Copy goal", MenuAction::CopyGoal(agent)));
                }
                rows.extend([item(Lead::Icon("pencil"), "Rename", MenuAction::Rename(agent)), Row::Rule]);
                rows.push(match found.live() || found.connected {
                    true => danger("stop", "End session", MenuAction::EndSession(agent)),
                    false => danger("trash", "Remove", MenuAction::RemoveAgent(agent)),
                });
                rows
            }
            MenuKind::ActivityAgent => {
                let on = self.activity.agent;
                let games = &self.account.workspaces;
                // In Workspaces mode the agents of every game in it, each naming its game.
                let agents = self.scope().into_iter().flat_map(|w| games[w].agents.iter().map(move |a| (w, a)));
                let mut rows = vec![Row::Item {
                    lead: Lead::Icon("bot"),
                    label: "All agents".into(),
                    keys: None,
                    danger: false,
                    checked: on.is_none(),
                    badge: 0,
                    action: MenuAction::FilterAgent(None),
                }];
                rows.extend(agents.map(|(w, agent)| Row::Item {
                    lead: Lead::Status(agent.status()),
                    label: match self.grouped() {
                        true => format!("{} · {}", games[w].name, agent.title).into(),
                        false => agent.title.clone().into(),
                    },
                    keys: None,
                    danger: false,
                    checked: on == Some(agent.id),
                    badge: 0,
                    action: MenuAction::FilterAgent(Some(agent.id)),
                }));
                rows
            }
            MenuKind::Key(key) => vec![
                item(Lead::Icon("pencil"), "Edit", MenuAction::EditKey(key)),
                item(Lead::Icon("refresh"), "Re-check with Roblox", MenuAction::RecheckKey(key)),
                Row::Rule,
                Row::Item {
                    lead: Lead::Icon("trash"),
                    label: "Remove".into(),
                    keys: None,
                    danger: true,
                    checked: false,
                    badge: 0,
                    action: MenuAction::RemoveKey(key),
                },
            ],
            MenuKind::Place(index) => {
                let Some(place) = self.workspace().places.get(index) else { return Vec::new() };
                let mut rows = Vec::new();
                if place.mode != hangar_core::SyncMode::None {
                    let on = place.sync.state != hangar_core::SyncState::Off;
                    let (glyph, label) = if on { ("stop", "Stop sync") } else { ("play", "Start sync") };
                    rows.push(item(Lead::Icon(glyph), label, MenuAction::SyncPlace(index, !on)));
                }
                rows.push(item(Lead::Icon("window"), "Open in Studio", MenuAction::OpenInStudio(index)));
                rows.push(item(Lead::Icon("pencil"), "Edit", MenuAction::EditPlace(index)));
                rows.push(item(Lead::Icon("folder"), "Open folder", MenuAction::OpenPlaceFolder(index)));
                if self.tool_files(index).is_some() {
                    rows.push(item(Lead::Icon("arrow-down"), "Install tools", MenuAction::InstallTools(index)));
                }
                if place.mode == hangar_core::SyncMode::Rojo
                    && let Some(rojo) = &place.sync.rojo
                {
                    rows.push(Row::Rule);
                    match rojo.state {
                        None => {}
                        Some(RojoState::NotConnected | RojoState::Error) => {
                            rows.push(item(Lead::Icon("play"), "Connect Rojo", MenuAction::RojoConnect(index, true)));
                        }
                        Some(_) => {
                            let action = MenuAction::RojoConnect(index, false);
                            rows.push(item(Lead::Icon("stop"), "Disconnect Rojo", action));
                        }
                    }
                    rows.push(item(Lead::Icon("arrow-down"), "Pull from Studio", MenuAction::PullPlace(index)));
                    if !rojo.backups.is_empty() {
                        rows.push(item(Lead::Icon("refresh"), "Backups", MenuAction::PlaceBackups(index)));
                    }
                }
                // Hangar sync's switches, checked while on; the place's card tags what they change.
                if place.mode == hangar_core::SyncMode::Hangar {
                    rows.push(Row::Rule);
                    // Playtest sync only once turned on in Settings > Places.
                    let playtest =
                        self.settings.playtest_sync.then_some((PlaceFlag::PlaytestSync, "window", "Playtest sync"));
                    let flags =
                        [(PlaceFlag::TwoWay, "refresh", "Two-way sync"), (PlaceFlag::Protected, "lock", "Protected")];
                    for (flag, glyph, label) in flags.into_iter().chain(playtest) {
                        rows.push(Row::Item {
                            lead: Lead::Icon(glyph),
                            label: label.into(),
                            keys: None,
                            danger: false,
                            checked: place.flag(flag),
                            badge: 0,
                            action: MenuAction::PlaceFlag(index, flag),
                        });
                    }
                    if place.sync.journal.is_some() {
                        rows.push(item(Lead::Icon("file"), "Open journal folder", MenuAction::OpenJournal(index)));
                    }
                }
                // Lanes of a published place may start from a copy of it, checked while on.
                if place.mode != hangar_core::SyncMode::None && self.workspace().published(place).is_some() {
                    rows.push(Row::Rule);
                    rows.push(Row::Item {
                        lead: Lead::Icon("copy"),
                        label: "Lanes start from the published place".into(),
                        keys: None,
                        danger: false,
                        checked: place.flag(PlaceFlag::PublishedLanes),
                        badge: 0,
                        action: MenuAction::PlaceFlag(index, PlaceFlag::PublishedLanes),
                    });
                }
                rows.push(Row::Rule);
                rows.push(danger("trash", "Remove", MenuAction::RemovePlace(index)));
                rows
            }
            MenuKind::RulePresets => {
                let back = if self.ruled().is_some() { "Follow the default rules" } else { "Hangar's own defaults" };
                let presets = RulePreset::ALL.into_iter().map(|preset| (preset.label(), Some(preset)));
                presets
                    .map(|(label, preset)| item(Lead::Icon("shield"), label, MenuAction::RulePreset(preset)))
                    .chain([item(Lead::Icon("refresh"), back, MenuAction::RulePreset(None))])
                    .collect()
            }
            MenuKind::Editor => Editor::ALL
                .iter()
                .map(|&editor| Row::Item {
                    lead: Lead::Icon(match editor {
                        Editor::Detect => "search",
                        Editor::VsCode => "vscode",
                        Editor::Cursor => "cursor",
                        Editor::Zed => "zed",
                        Editor::Windsurf => "windsurf",
                        Editor::System => "window",
                    }),
                    label: editor.label().into(),
                    keys: None,
                    danger: false,
                    checked: editor == self.settings.editor,
                    badge: 0,
                    action: MenuAction::SetEditor(editor),
                })
                .collect(),
        }
    }

    fn menu_actions(&self, kind: MenuKind) -> Vec<MenuAction> {
        self.menu_rows(kind)
            .into_iter()
            .filter_map(|row| match row {
                Row::Item { action, .. } => Some(action),
                _ => None,
            })
            .collect()
    }

    /// Moves the open menu's highlight by `step`, wrapping around.
    pub fn menu_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(kind) = self.menu.as_ref().map(|m| m.kind) else { return };
        let count = self.menu_actions(kind).len() as isize;
        if let Some(menu) = &mut self.menu
            && count > 0
        {
            let next = match menu.selected {
                Some(at) => (at as isize + step).rem_euclid(count),
                None if step > 0 => 0,
                None => count - 1,
            };
            menu.selected = Some(next as usize);
            cx.notify();
        }
    }

    /// Picks the open menu's highlighted item, if any.
    pub fn menu_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((kind, Some(selected))) = self.menu.as_ref().map(|m| (m.kind, m.selected)) else { return };
        if let Some(action) = self.menu_actions(kind).get(selected).copied() {
            self.pick(action, window, cx);
        }
    }

    fn pick(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        match action {
            MenuAction::Workspace(index) => self.switch_workspace(index, cx),
            MenuAction::Group(index) => {
                let group = index.and_then(|i| self.account.groups().get(i).cloned());
                self.pick_workspace(group.map_or(Picked::All, Picked::Group), cx);
            }
            MenuAction::NewGroup => self.open_group(None, window, cx),
            MenuAction::EditGroup => {
                if let Picked::Group(name) = self.picked.clone() {
                    self.open_group(Some(name), window, cx);
                }
            }
            MenuAction::SetGroup(index) => {
                let group = index.and_then(|i| self.account.groups().get(i).cloned());
                self.set_group(self.current, group);
                self.refresh_group_field(window, cx);
            }
            MenuAction::NewGame => self.open_workspace(window, cx),
            MenuAction::Settings => self.go(Page::Settings(Section::Appearance), cx),
            MenuAction::Help => cx.open_url("https://github.com/lClayk/Hangar/issues"),
            MenuAction::Rename(agent) => {
                if let Some(id) = self.workspace().agents.get(agent).map(|a| a.id) {
                    self.open_rename(id, window, cx);
                }
            }
            MenuAction::CopyGoal(agent) => {
                if let Some(a) = self.workspace().agents.get(agent) {
                    cx.write_to_clipboard(ClipboardItem::new_string(a.goal.clone()));
                    self.toast("Goal copied", cx);
                }
            }
            MenuAction::ToggleStudio(agent) => {
                if let Some(a) = self.workspace().agents.get(agent) {
                    let (place, lane, studio) = (a.place.clone(), a.lane, a.studio.toggled());
                    self.set_studio(place, lane, studio, window, cx);
                }
            }
            MenuAction::OpenFolder(agent) => {
                if let Some(folder) = self.lane_folder(agent) {
                    cx.open_with_system(&folder);
                }
            }
            MenuAction::EndSession(agent) | MenuAction::RemoveAgent(agent) => {
                let Some(id) = self.workspace().agents.get(agent).map(|a| a.id) else { return };
                let confirm = match action {
                    MenuAction::EndSession(_) => crate::forms::Confirm::EndSession(id),
                    _ => crate::forms::Confirm::RemoveAgent(id),
                };
                self.confirm(confirm, window, cx);
            }
            MenuAction::FilterAgent(agent) => self.activity.agent = agent,
            MenuAction::EditKey(key) => self.open_key(Some(key), window, cx),
            MenuAction::RecheckKey(key) => self.recheck_key(key, cx),
            MenuAction::RemoveKey(key) => self.confirm(crate::forms::Confirm::RemoveKey(key), window, cx),
            MenuAction::SyncPlace(place, on) => self.set_sync(place, on, cx),
            MenuAction::EditPlace(place) => self.open_place(Some(place), window, cx),
            MenuAction::OpenInStudio(place) => self.open_in_studio(place, cx),
            MenuAction::PlaceFlag(place, flag) => {
                if let Some(on) = self.workspace().places.get(place).map(|p| p.flag(flag)) {
                    self.run(Command::SetPlaceFlag { workspace: self.workspace_id(), place, flag, on: !on });
                }
            }
            MenuAction::OpenPlaceFolder(place) => self.open_place_folder(place, cx),
            MenuAction::OpenJournal(place) => {
                if let Some(journal) = self.workspace().places.get(place).and_then(|p| p.sync.journal.clone()) {
                    let _ = std::fs::create_dir_all(&journal);
                    cx.open_with_system(&journal);
                }
            }
            MenuAction::RojoConnect(place, on) => {
                let action = if on { RojoAction::Connect } else { RojoAction::Disconnect };
                if let Some(place) = self.workspace().places.get(place).map(|p| p.name.clone()) {
                    self.rojo(place, 0, action);
                }
            }
            MenuAction::PullPlace(place) => {
                if let Some(place) = self.workspace().places.get(place).map(|p| p.name.clone()) {
                    self.open_pull(place, window, cx);
                }
            }
            MenuAction::PlaceBackups(place) => {
                if let Some(place) = self.workspace().places.get(place).map(|p| p.name.clone()) {
                    self.show(crate::forms::Overlay::Backups(place), None, window, cx);
                }
            }
            MenuAction::InstallTools(place) => {
                if let Some(files) = self.tool_files(place) {
                    self.console(crate::rojo::install_tools(&files), cx);
                }
            }
            MenuAction::RemovePlace(place) => self.remove_place(place, window, cx),
            MenuAction::RulePreset(preset) => {
                let workspace = self.ruled();
                self.run(Command::SetRules { workspace, preset });
                let done = match (preset, workspace) {
                    (Some(preset), _) => format!("Rules set to {}", preset.label().to_lowercase()),
                    (None, Some(_)) => "This game follows the default rules".to_string(),
                    (None, None) => "Default rules are Hangar's own again".to_string(),
                };
                self.toast(done, cx);
            }
            MenuAction::SetEditor(editor) => self.update_settings(|s| s.editor = editor, cx),
        }
        cx.notify();
    }

    /// The Workspaces switcher's rows: All games and each workspace, with the approvals waiting in
    /// those not picked, then New workspace, Edit workspace for a picked one, and the rest of the
    /// games menu.
    fn workspace_rows(&self) -> Vec<Row> {
        let games = &self.account.workspaces;
        let waiting = |name: &str| -> usize {
            games.iter().filter(|w| w.group.as_deref() == Some(name)).map(|w| w.pending().count()).sum()
        };
        let mut rows = vec![
            Row::Label("Workspaces"),
            Row::Item {
                lead: Lead::AllGames,
                label: Picked::All.label().to_string().into(),
                keys: None,
                danger: false,
                checked: self.picked == Picked::All,
                badge: 0,
                action: MenuAction::Group(None),
            },
        ];
        rows.extend(self.account.groups().into_iter().enumerate().map(|(index, name)| {
            let picked = self.picked == Picked::Group(name.clone());
            Row::Item {
                lead: Lead::Avatar(name.clone(), None),
                badge: if picked { 0 } else { waiting(&name) },
                label: name.into(),
                keys: None,
                danger: false,
                checked: picked,
                action: MenuAction::Group(Some(index)),
            }
        }));
        rows.push(item(Lead::Icon("plus"), "New workspace", MenuAction::NewGroup));
        if self.picked != Picked::All {
            rows.push(item(Lead::Icon("pencil"), "Edit workspace", MenuAction::EditGroup));
        }
        rows.extend([
            item(Lead::Icon("plus"), "New game", MenuAction::NewGame),
            Row::Rule,
            Row::Item {
                lead: Lead::Icon("gear"),
                label: "Settings".into(),
                keys: Some("Ctrl ,"),
                danger: false,
                checked: false,
                badge: 0,
                action: MenuAction::Settings,
            },
            item(Lead::Icon("help"), "Help and feedback", MenuAction::Help),
        ]);
        rows
    }

    /// The folder of agent `agent`'s lane while its Studio is open: the place's folder in its
    /// working copy.
    fn lane_folder(&self, agent: usize) -> Option<std::path::PathBuf> {
        let a = self.workspace().agents.get(agent).filter(|a| a.lane > 0)?;
        let id = self.workspace_id();
        let lane = self.studios.iter().find(|s| s.workspace == id && s.place == a.place && s.lane == a.lane)?;
        Some(lane.folder.clone())
    }

    /// Where the games menu opens: under the game name.
    pub fn games_menu_at() -> Point<Pixels> {
        point(px(TITLE_INSET - 6.), px(TITLE_BAR))
    }

    /// The open menu over a scrim that closes it, or nothing.
    pub fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        // A long menu (Activity's agents, many games) scrolls inside the window instead of running
        // off it; its rows are `flex_shrink_0`, so it scrolls rather than squeezing them.
        let mut panel = floating_surface(div())
            .id("menu")
            .relative()
            .w(px(menu.kind.width()))
            .max_h(self.height - px(16.))
            .overflow_y_scroll()
            .p(px(4.))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .occlude();
        let mut index = 0;
        for row in self.menu_rows(menu.kind) {
            panel = match row {
                Row::Rule => panel.child(rule()),
                Row::Label(text) => panel.child(
                    meta(text)
                        .flex_shrink_0()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(c().faint))
                        .px(px(8.))
                        .pt(px(6.))
                        .pb(px(4.)),
                ),
                Row::Item { lead, label, keys, danger, checked, badge, action } => {
                    let at = index;
                    index += 1;
                    let color = if danger { c().red } else { c().muted };
                    let lead = match lead {
                        Lead::Icon(name) => icon(name, 14., color).into_any_element(),
                        Lead::Avatar(name, icon) => game_mark(&name, icon.as_deref(), 16.),
                        Lead::AllGames => all_games_mark(16.),
                        Lead::Status(status) => crate::status_icon::icon(status, 14.).into_any_element(),
                    };
                    panel.child(
                        menu_item(eid("menu-item", at))
                            .when(menu.selected == Some(at), |d| d.bg(rgba(c().lift_hover)))
                            .when(danger, |d| d.text_color(rgb(c().red)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if let (true, Some(menu)) = (*hovered, &mut this.menu)
                                    && menu.selected != Some(at)
                                {
                                    menu.selected = Some(at);
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| this.pick(action, window, cx)))
                            .child(lead)
                            .child(flex_cell().truncate().child(label))
                            .when_some(keys, |d, combo| d.child(keycaps(combo)))
                            .when(badge > 0, |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(TEXT_SM)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(c().orange))
                                        .child(badge.to_string()),
                                )
                            })
                            .when(checked, |d| d.child(icon("check", 14., c().muted))),
                    )
                }
            };
        }
        let panel = panel
            .with_animation(eid("menu-in", self.overlay_seq), ease(160), |el, t| el.opacity(t).top(px(-4. * (1. - t))));
        Some(
            div()
                .absolute()
                .inset_0()
                // Clicking anywhere outside the menu closes it.
                .child(
                    div()
                        .id("menu-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_menu(cx))),
                )
                .child(anchored().position(menu.at).anchor(menu.corner).snap_to_window_with_margin(px(8.)).child(panel))
                .into_any_element(),
        )
    }
}

/// A menu row; the open menu lights the highlighted one.
pub fn menu_item(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(10.))
        .h(px(30.))
        .px(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .text_color(rgb(c().text))
        .active(|s| s.bg(rgba(c().lift)))
}

/// A hairline between menu groups.
pub fn rule() -> Div {
    div().flex_shrink_0().my(px(4.)).mx(px(-4.)).h(px(1.)).bg(rgb(c().border_2))
}

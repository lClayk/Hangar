//! Menus: the account menu, the agent menu (the agent page's More, and right-click on an agent),
//! Activity's agent filter, a place's menu, a skill's role picker, and right-click menus anchored
//! at the cursor. One is open at a time (`Hangar::menu`). Up and Down move its one highlight, which the
//! pointer moves too; Enter picks, Escape or a click outside closes.
//!
//! A new menu is a `MenuKind` (where it opens and how wide it is), its rows in `Hangar::menu_rows`
//! and what each `MenuAction` does in `Hangar::pick`. Open one with `Hangar::open_menu`; for a
//! right-click menu pass the click's position: `.on_mouse_down(MouseButton::Right, cx.listener(
//! |this, e: &MouseDownEvent, _, cx| this.open_menu(MenuKind::..., e.position, cx)))`.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{AgentId, Command, PlaceFlag, RulePreset, Studio};

use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{ACCOUNTS, Hangar, Page, Section, TITLE_BAR, TITLE_INSET, avatar, eid};

/// Which menu is open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// Under the game name in the title bar.
    Account,
    /// What can be done with agent `index`: the agent page's More, or right-click on an agent row.
    Agent(usize),
    /// Activity's agent filter.
    ActivityAgent,
    /// Right-click on key `index` on the Keys page.
    Key(usize),
    /// The Rules page's Presets.
    RulePresets,
    /// What can be done with place `index`, and its switches: its More, or right-click on its row.
    Place(usize),
    /// The roles skill `index` can be given to, and New role.
    SkillRole(usize),
}

impl MenuKind {
    fn width(self) -> f32 {
        match self {
            MenuKind::Account => 250.,
            MenuKind::Agent(_) | MenuKind::RulePresets => 210.,
            MenuKind::ActivityAgent => 230.,
            MenuKind::Key(_) | MenuKind::Place(_) => 190.,
            MenuKind::SkillRole(_) => 200.,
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
    NewGame,
    Settings,
    Account,
    Help,
    SignOut,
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
    RulePreset(RulePreset),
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
    RemovePlace(usize),
    /// Gives skill `.0` to the game's role number `.1` (see `Workspace::roles`).
    PickRole(usize, usize),
    NewRole(usize),
}

/// What leads a menu item.
pub enum Lead {
    Icon(&'static str),
    /// A game's letter mark.
    Avatar(String),
    /// An agent's status orb.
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
    /// The account menu's name and email.
    Profile,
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
            MenuKind::Account => {
                let mut rows = Vec::new();
                if ACCOUNTS {
                    rows.extend([Row::Profile, Row::Rule]);
                }
                rows.push(Row::Label("Games"));
                rows.extend(self.account.workspaces.iter().enumerate().map(|(index, workspace)| Row::Item {
                    lead: Lead::Avatar(workspace.name.clone()),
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
                ]);
                if ACCOUNTS {
                    rows.push(item(Lead::Icon("user"), "Account", MenuAction::Account));
                }
                rows.push(item(Lead::Icon("help"), "Help and feedback", MenuAction::Help));
                if ACCOUNTS {
                    rows.extend([Row::Rule, item(Lead::Icon("sign-out"), "Sign out", MenuAction::SignOut)]);
                }
                rows
            }
            MenuKind::Agent(agent) => {
                let Some(found) = self.workspace().agents.get(agent) else { return Vec::new() };
                let mut rows = Vec::new();
                // Only a working lane has a Studio of its own to show.
                if found.live() && found.lane > 0 {
                    let label = if found.studio == Studio::Shown { "Hide Studio" } else { "Show Studio" };
                    rows.push(item(Lead::Icon("window"), label, MenuAction::ToggleStudio(agent)));
                }
                if self.lane_folder(agent).is_some() {
                    rows.push(item(Lead::Icon("folder"), "Open lane folder", MenuAction::OpenFolder(agent)));
                }
                rows.extend([
                    item(Lead::Icon("copy"), "Copy goal", MenuAction::CopyGoal(agent)),
                    item(Lead::Icon("pencil"), "Rename", MenuAction::Rename(agent)),
                    Row::Rule,
                ]);
                rows.push(match found.live() {
                    true => danger("stop", "End session", MenuAction::EndSession(agent)),
                    false => danger("trash", "Remove", MenuAction::RemoveAgent(agent)),
                });
                rows
            }
            MenuKind::ActivityAgent => {
                let on = self.activity.agent;
                let mut rows = vec![Row::Item {
                    lead: Lead::Icon("bot"),
                    label: "All agents".into(),
                    keys: None,
                    danger: false,
                    checked: on.is_none(),
                    badge: 0,
                    action: MenuAction::FilterAgent(None),
                }];
                rows.extend(self.workspace().agents.iter().map(|agent| Row::Item {
                    lead: Lead::Status(agent.status()),
                    label: agent.title.clone().into(),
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
                // Hangar sync's switches, checked while on; the place's card tags what they change.
                if place.mode == hangar_core::SyncMode::Hangar {
                    rows.push(Row::Rule);
                    for (flag, glyph, label) in [
                        (PlaceFlag::TwoWay, "refresh", "Two-way sync"),
                        (PlaceFlag::Protected, "lock", "Protected"),
                        (PlaceFlag::PlaytestSync, "window", "Playtest sync"),
                    ] {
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
                rows.push(Row::Rule);
                rows.push(danger("trash", "Remove", MenuAction::RemovePlace(index)));
                rows
            }
            MenuKind::SkillRole(skill) => {
                let workspace = self.workspace();
                let current = match workspace.skills.get(skill).map(|s| &s.kind) {
                    Some(hangar_core::SkillKind::Role(role)) => Some(role.clone()),
                    _ => None,
                };
                let mut rows: Vec<Row> = workspace
                    .roles()
                    .into_iter()
                    .enumerate()
                    .map(|(i, role)| Row::Item {
                        lead: Lead::Icon("user"),
                        checked: current.as_ref() == Some(&role),
                        label: role.into(),
                        keys: None,
                        danger: false,
                        badge: 0,
                        action: MenuAction::PickRole(skill, i),
                    })
                    .collect();
                if !rows.is_empty() {
                    rows.push(Row::Rule);
                }
                rows.push(item(Lead::Icon("plus"), "New role", MenuAction::NewRole(skill)));
                rows
            }
            MenuKind::RulePresets => RulePreset::ALL
                .into_iter()
                .map(|preset| item(Lead::Icon("shield"), preset.label(), MenuAction::RulePreset(preset)))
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
            MenuAction::NewGame => self.open_workspace(None, window, cx),
            MenuAction::Settings => self.go(Page::Settings(Section::Appearance), cx),
            MenuAction::Account => self.go(Page::Settings(Section::Account), cx),
            MenuAction::Help => cx.open_url("https://github.com/lClayk/Hangar/issues"),
            MenuAction::SignOut => self.sign_out(cx),
            MenuAction::Rename(agent) => self.open_rename(agent, window, cx),
            MenuAction::CopyGoal(agent) => {
                if let Some(a) = self.workspace().agents.get(agent) {
                    cx.write_to_clipboard(ClipboardItem::new_string(a.goal.clone()));
                    self.toast("Goal copied", cx);
                }
            }
            MenuAction::ToggleStudio(agent) => {
                if let Some(a) = self.workspace().agents.get(agent) {
                    let (place, lane, studio) = (a.place.clone(), a.lane, a.studio.toggled());
                    self.set_studio(place, lane, studio, cx);
                }
            }
            MenuAction::OpenFolder(agent) => {
                if let Some(folder) = self.lane_folder(agent) {
                    cx.open_with_system(&folder);
                }
            }
            MenuAction::EndSession(agent) => self.confirm(crate::forms::Confirm::EndSession(agent), window, cx),
            MenuAction::RemoveAgent(agent) => self.confirm(crate::forms::Confirm::RemoveAgent(agent), window, cx),
            MenuAction::FilterAgent(agent) => self.activity.agent = agent,
            MenuAction::EditKey(key) => self.open_key(Some(key), window, cx),
            MenuAction::RecheckKey(key) => self.recheck_key(key, cx),
            MenuAction::RemoveKey(key) => self.confirm(crate::forms::Confirm::RemoveKey(key), window, cx),
            MenuAction::SyncPlace(place, on) => self.run(Command::Sync { workspace: self.workspace_id(), place, on }),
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
            MenuAction::RemovePlace(place) => self.remove_place(place, window, cx),
            MenuAction::PickRole(skill, role) => {
                if let Some(role) = self.workspace().roles().into_iter().nth(role) {
                    self.pick_role(skill, role, cx);
                }
            }
            MenuAction::NewRole(skill) => self.open_new_role(skill, window, cx),
            MenuAction::RulePreset(preset) => {
                self.run(Command::SetRules { workspace: self.workspace_id(), preset });
                self.toast(format!("Rules set to {}", preset.label().to_lowercase()), cx);
            }
        }
        cx.notify();
    }

    /// The folder of agent `agent`'s lane while its Studio is open: the place's folder in its
    /// working copy.
    fn lane_folder(&self, agent: usize) -> Option<std::path::PathBuf> {
        let a = self.workspace().agents.get(agent).filter(|a| a.lane > 0)?;
        let id = self.workspace_id();
        let lane = self.studios.iter().find(|s| s.workspace == id && s.place == a.place && s.lane == a.lane)?;
        Some(lane.folder.clone())
    }

    /// Where the account menu opens: under the game name.
    pub fn account_menu_at() -> Point<Pixels> {
        point(px(TITLE_INSET - 6.), px(TITLE_BAR))
    }

    /// The open menu over a scrim that closes it, or nothing.
    pub fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let mut panel = floating_surface(div())
            .id("menu")
            .relative()
            .w(px(menu.kind.width()))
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
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(c().faint))
                        .px(px(8.))
                        .pt(px(6.))
                        .pb(px(4.)),
                ),
                Row::Profile => panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(8.))
                        .pt(px(8.))
                        .pb(px(6.))
                        .child(avatar("Alex Rivera", 28.))
                        .child(
                            div()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(c().title))
                                        .child("Alex Rivera"),
                                )
                                .child(meta("alex@example.com")),
                        ),
                ),
                Row::Item { lead, label, keys, danger, checked, badge, action } => {
                    let at = index;
                    index += 1;
                    let color = if danger { c().red } else { c().muted };
                    let lead = match lead {
                        Lead::Icon(name) => icon(name, 14., color).into_any_element(),
                        Lead::Avatar(name) => avatar(&name, 16.).rounded(px(4.)).into_any_element(),
                        Lead::Status(status) => crate::orb::orb(status, 14.).into_any_element(),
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
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .when_some(keys, |d, combo| d.child(keycaps(combo)))
                            .when(badge > 0, |d| {
                                d.child(
                                    div()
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
    div().my(px(4.)).mx(px(-4.)).h(px(1.)).bg(rgb(c().border_2))
}

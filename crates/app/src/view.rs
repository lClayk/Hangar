//! The window: title bar with the account menu, the sidebar, and the main panel the pages draw in.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::SystemTime;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Account, Action, AgentId, BridgeStatus, Command, Decision, Env, Key, LaneStudio, Rule, Settings, Snapshot, Status,
    Studio, StudioTools, Workspace, WorkspaceId, after_removal,
};

use crate::forms::{Overlay, SkillEditor};
use crate::ipc::{Link, ToHost, ToWindow};
use crate::pages;
use crate::theme;
use crate::theme::*;
use crate::ui::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Inbox,
    Activity,
    Places,
    Studio,
    Rules,
    Skills,
    /// One skill, edited in place.
    Skill(usize),
    /// The game itself: its experiences and folder.
    Game,
    /// The account's keys, shared by every workspace.
    Keys,
    Settings(Section),
    Agent(usize),
}

/// A part of Settings, each with its own page.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Appearance,
    Agents,
    Notifications,
    Privacy,
    Account,
    About,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::Appearance,
        Section::Agents,
        Section::Notifications,
        Section::Privacy,
        Section::Account,
        Section::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Agents => "Agents",
            Section::Notifications => "Notifications",
            Section::Privacy => "Privacy",
            Section::Account => "Account",
            Section::About => "About",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Section::Appearance => "contrast",
            Section::Agents => "bot",
            Section::Notifications => "bell",
            Section::Privacy => "lock",
            Section::Account => "user",
            Section::About => "info",
        }
    }
}

/// The floating Studio Output panel on agent pages.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Open,
    Minimized,
    Closed,
}

pub struct Hangar {
    /// The host's account as of its last snapshot, with this window's commands applied since.
    pub account: Account,
    /// The way to the host, which owns and saves the account (see `run`).
    pub link: Arc<Link>,
    /// The lane Studios the host's engine runs.
    pub studios: Vec<LaneStudio>,
    /// The last thing that went wrong, in the host or here; a banner until dismissed.
    pub notice: Option<String>,
    /// Approvals whose whole call the user unfolded, as (agent, event).
    pub details: HashSet<(AgentId, usize)>,
    /// Hangar's Studio bridge plugin, for Settings.
    pub bridge: BridgeStatus,
    /// Numbers key checks, so a late answer for an older secret is ignored.
    pub key_check: u64,
    pub current: usize,
    pub page: Page,
    pub output: Output,
    pub settings: Settings,
    /// Where Settings' Back returns to.
    pub back: Page,
    pub menu_open: bool,
    /// The agent page's More menu.
    pub agent_menu: bool,
    /// The dialog or palette floating over the window.
    pub overlay: Option<Overlay>,
    /// Counts overlays and menus opening, so each drops in once.
    pub overlay_seq: usize,
    /// What is wrong with what the open form holds.
    pub form_error: Option<&'static str>,
    pub skill_editor: Option<SkillEditor>,
    /// The open skill's pending write to its file, a short while after the last edit.
    pub skill_write: Option<Task<()>>,
    /// Signed out: the window shows only a way to sign back in.
    signed_out: bool,
    /// The setup line the user just copied, so its button says so.
    pub copied: Option<&'static str>,
    /// The approval or session end the user just caused, as (agent, event), so it settles in
    /// with a short animation; cleared on navigation.
    pub fresh: Option<(usize, usize)>,
    fresh_seq: usize,
    /// The settings switch the user just flipped, so its knob slides.
    pub flipped: Option<&'static str>,
    /// The sidebar row under the pointer, and the one it just left, for hover fades.
    hover: Option<SharedString>,
    hover_prev: Option<SharedString>,
    hover_seq: usize,
    /// Counts groups unfolding, so their items fade in once.
    unfolds: usize,
    /// Sidebar groups the user folded away.
    collapsed: Vec<Group>,
    pub focus: FocusHandle,
    /// Hangar's shortcuts, seen before any focused input (see `on_key`).
    _keys: Subscription,
    /// Skills reload when the window comes back to the front, and save when it leaves.
    _activation: Subscription,
}

const SIDEBAR: f32 = 242.;
pub const TITLE_BAR: f32 = 40.;
/// Space before the title bar's content, past the traffic lights on macOS.
const TITLE_INSET: f32 = if cfg!(target_os = "macos") { 84. } else { 18. };

/// A numbered element id, for rows built from lists.
pub fn eid(name: &'static str, index: usize) -> ElementId {
    ElementId::NamedInteger(name.into(), index as u64)
}

impl Hangar {
    pub fn new(snapshot: Snapshot, link: Arc<Link>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let mut account = snapshot.account;
        for workspace in &mut account.workspaces {
            workspace.reload_skills();
        }
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.reload_skills(cx);
            } else {
                this.flush_skill();
            }
        });
        theme::apply(settings.theme, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let this = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.on_key(&event.keystroke, window, cx));
            }
        });
        Hangar {
            account,
            link,
            studios: snapshot.studios,
            notice: snapshot.notice,
            details: HashSet::new(),
            bridge: snapshot.bridge,
            key_check: 0,
            skill_write: None,
            _activation: activation,
            collapsed: Vec::new(),
            fresh: None,
            fresh_seq: 0,
            flipped: None,
            hover: None,
            hover_prev: None,
            hover_seq: 0,
            unfolds: 0,
            current: 0,
            page: Page::Overview,
            output: Output::Open,
            menu_open: false,
            agent_menu: false,
            overlay: None,
            overlay_seq: 0,
            form_error: None,
            skill_editor: None,
            signed_out: false,
            copied: None,
            back: Page::Overview,
            settings,
            focus,
            _keys: keys,
        }
    }

    /// Hangar's keys. They are seen before the focused input, since inputs keep Enter and the
    /// arrows to themselves; a key handled here goes no further.
    fn on_key(&mut self, keys: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let ctrl = keys.modifiers.control || keys.modifiers.platform;
        let palette = matches!(self.overlay, Some(Overlay::Palette(_)));
        // Shortcuts that act on the page, while nothing floats over it.
        let free = self.overlay.is_none() && !self.signed_out;
        let ctrl_shift = ctrl && keys.modifiers.shift;
        match keys.key.as_str() {
            "escape" if self.overlay.is_some() => self.close_overlay(window, cx),
            "escape" if self.agent_menu || self.menu_open => {
                self.agent_menu = false;
                self.menu_open = false;
                cx.notify();
            }
            "escape" if matches!(self.page, Page::Settings(_)) => self.go(self.back, cx),
            "enter" if self.overlay.is_some() && (ctrl || !self.typing_lines(window, cx)) => self.submit(window, cx),
            "up" if palette => self.palette_step(-1, cx),
            "down" if palette => self.palette_step(1, cx),
            "k" if ctrl && !self.signed_out => self.open_palette(window, cx),
            "," if ctrl && !self.signed_out => self.go(Page::Settings(Section::Appearance), cx),
            "a" if free && ctrl_shift => self.decide_top(Decision::Allow, cx),
            "d" if free && ctrl_shift => self.decide_top(Decision::Deny, cx),
            "up" if free && keys.modifiers.alt => self.step_agent(-1, cx),
            "down" if free && keys.modifiers.alt => self.step_agent(1, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub fn workspace(&self) -> &Workspace {
        &self.account.workspaces[self.current]
    }

    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.account.workspaces[self.current]
    }

    pub fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        let page = match (self.drop_blank_skill(), page) {
            (Some(dropped), Page::Skill(index)) if index > dropped => Page::Skill(index - 1),
            (_, page) => page,
        };
        if !matches!(self.page, Page::Settings(_)) {
            self.back = self.page;
        }
        self.page = page;
        self.fresh = None;
        self.flipped = None;
        self.copied = None;
        self.menu_open = false;
        self.agent_menu = false;
        cx.notify();
    }

    /// The agents the sidebar lists: all of them, or, with "Hide finished agents" on, those still
    /// going and the one open.
    pub fn visible_agents(&self) -> Vec<usize> {
        let hide = self.settings.hide_finished;
        let agents = &self.workspace().agents;
        (0..agents.len())
            .filter(|&i| {
                !hide || !matches!(agents[i].status(), Status::Done | Status::Ended) || self.page == Page::Agent(i)
            })
            .collect()
    }

    /// The visible agent `step` places from the open one, wrapping around; from any other page,
    /// the first or last.
    pub fn agent_after(&self, step: isize) -> Option<usize> {
        let visible = self.visible_agents();
        let count = visible.len() as isize;
        let at = match self.page {
            Page::Agent(index) => visible.iter().position(|&i| i == index),
            _ => None,
        };
        let next = match at {
            Some(at) => (at as isize + step).rem_euclid(count),
            None if step > 0 => 0,
            None => count - 1,
        };
        visible.get(usize::try_from(next).ok()?).copied()
    }

    fn step_agent(&mut self, step: isize, cx: &mut Context<Self>) {
        if let Some(agent) = self.agent_after(step) {
            self.go(Page::Agent(agent), cx);
        }
    }

    /// The approval the shortcuts answer: the open agent's oldest, or else the game's.
    pub fn top_approval(&self) -> Option<(usize, usize)> {
        let mut pending = self.workspace().pending();
        match self.page {
            Page::Agent(agent) => pending.find(|&(a, _)| a == agent),
            _ => pending.next(),
        }
    }

    fn decide_top(&mut self, decision: Decision, cx: &mut Context<Self>) {
        if let Some((agent, event)) = self.top_approval() {
            self.decide(agent, event, decision, cx);
        }
    }

    pub fn switch_workspace(&mut self, index: usize, cx: &mut Context<Self>) {
        self.drop_blank_skill();
        self.flush_skill();
        self.current = index;
        self.page = Page::Overview;
        self.fresh = None;
        self.menu_open = false;
        self.workspace_mut().reload_skills();
        cx.notify();
    }

    /// Makes a change: to this window's copy at once, so the page follows, and through the host,
    /// which applies it to the real account, saves it, and sends back a snapshot.
    pub fn run(&mut self, command: Command) {
        command.apply(&mut self.account, SystemTime::now());
        self.link.send(&ToHost::Command { command });
    }

    /// A message from the host.
    pub fn on_message(&mut self, message: ToWindow, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            ToWindow::State { snapshot } => match Snapshot::decode(snapshot) {
                Ok(snapshot) => self.apply_snapshot(snapshot, cx),
                Err(error) => eprintln!("Unreadable state from Hangar: {error}"),
            },
            ToWindow::KeyChecked { id, result } => self.key_checked(id, result, window, cx),
            ToWindow::Show { inbox } => {
                window.activate_window();
                if let Some(index) = inbox.and_then(|id| self.account.workspaces.iter().position(|w| w.id == id)) {
                    if index != self.current {
                        self.switch_workspace(index, cx);
                    }
                    self.go(Page::Inbox, cx);
                }
            }
        }
    }

    /// Takes the host's state. The current workspace stays the same one; skills, which the host
    /// leaves out, are kept, or read for a workspace that is new or has a new folder.
    fn apply_snapshot(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        let current: Option<WorkspaceId> = self.account.workspaces.get(self.current).map(|w| w.id);
        let mut account = snapshot.account;
        for workspace in &mut account.workspaces {
            match self.account.workspaces.iter_mut().find(|w| w.id == workspace.id && w.folder == workspace.folder) {
                Some(old) => workspace.skills = std::mem::take(&mut old.skills),
                None => workspace.reload_skills(),
            }
        }
        self.account = account;
        self.studios = snapshot.studios;
        self.notice = snapshot.notice;
        self.bridge = snapshot.bridge;
        let found = current.and_then(|id| self.account.workspaces.iter().position(|w| w.id == id));
        self.current = found.unwrap_or(self.current).min(self.account.workspaces.len().saturating_sub(1));
        cx.notify();
    }

    /// The current workspace's id, which commands name.
    pub fn workspace_id(&self) -> WorkspaceId {
        self.workspace().id
    }

    pub fn decide(&mut self, agent: usize, event: usize, decision: Decision, cx: &mut Context<Self>) {
        if let Some(id) = self.workspace().agents.get(agent).map(|a| a.id) {
            self.run(Command::Decide { workspace: self.workspace_id(), agent: id, event, decision });
            self.mark_fresh(agent, event);
        }
        cx.notify();
    }

    /// Unfolds or folds the whole call of the approval at `event` of agent `agent`.
    pub fn toggle_detail(&mut self, agent: usize, event: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.workspace().agents.get(agent).map(|a| a.id)
            && !self.details.remove(&(id, event))
        {
            self.details.insert((id, event));
        }
        cx.notify();
    }

    /// Shows a problem the window ran into in the banner; the host keeps it like its own.
    pub fn show_notice(&mut self, message: String) {
        self.notice = Some(message.clone());
        self.link.send(&ToHost::Command { command: Command::Notice { message } });
    }

    pub fn clear_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        self.run(Command::ClearNotice);
        cx.notify();
    }

    pub fn end_session(&mut self, agent: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.workspace().agents.get(agent).map(|a| a.id) {
            self.run(Command::EndSession { workspace: self.workspace_id(), agent: id });
            let last = self.workspace().agents[agent].events.len() - 1;
            self.mark_fresh(agent, last);
        }
        cx.notify();
    }

    /// Points pages and `fresh` past agent `removed`, which was just taken out.
    pub fn agent_removed(&mut self, removed: usize) {
        let fix = |page: Page| match page {
            Page::Agent(index) => after_removal(removed, index).map_or(Page::Overview, Page::Agent),
            page => page,
        };
        self.page = fix(self.page);
        self.back = fix(self.back);
        self.fresh = self.fresh.and_then(|(agent, event)| after_removal(removed, agent).map(|agent| (agent, event)));
    }

    pub fn mark_fresh(&mut self, agent: usize, event: usize) {
        self.fresh = Some((agent, event));
        self.fresh_seq += 1;
    }

    /// The agent's status glyph, fading in when the user just changed its status.
    pub fn glyph(&self, agent: usize, status: Status, size: f32) -> AnyElement {
        let glyph = status_glyph(status, size);
        if self.fresh.is_some_and(|(a, _)| a == agent) {
            glyph
                .with_animation(eid("status-in", self.fresh_seq), ease(520), |el, t| el.opacity(0.1 + 0.9 * t))
                .into_any_element()
        } else {
            glyph.into_any_element()
        }
    }

    /// Fades an activity entry in and lifts it into place when the user just caused it.
    pub fn settle(&self, agent: usize, event: usize, entry: AnyElement) -> AnyElement {
        if self.fresh == Some((agent, event)) {
            div()
                .relative()
                .child(entry)
                .with_animation(eid("settle", self.fresh_seq), ease(360), |el, t| el.opacity(t).top(px(6. * (1. - t))))
                .into_any_element()
        } else {
            entry
        }
    }

    fn set_hover(&mut self, key: &SharedString, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            if self.hover.as_ref() == Some(key) {
                return;
            }
            self.hover_prev = self.hover.replace(key.clone());
        } else if self.hover.as_ref() == Some(key) {
            self.hover_prev = self.hover.take();
        } else {
            return;
        }
        self.hover_seq += 1;
        cx.notify();
    }

    /// Gives `row` a hover background that fades in fast and out a little slower.
    fn hover_fade(&self, key: SharedString, row: Stateful<Div>, color: u32, cx: &mut Context<Self>) -> AnyElement {
        let entered = self.hover.as_ref() == Some(&key);
        let left = self.hover_prev.as_ref() == Some(&key);
        let row = row.on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.set_hover(&key, *hovered, cx)));
        let tint = move |t: f32| Hsla::from(rgb(color)).opacity(t);
        if entered {
            row.with_animation(eid("hover-in", self.hover_seq), ease(90), move |el, t| el.bg(tint(t)))
                .into_any_element()
        } else if left {
            row.with_animation(eid("hover-out", self.hover_seq), ease(240), move |el, t| el.bg(tint(1. - t)))
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    /// Shows, hides or closes the Studio of lane `lane` of `place` in this workspace. The host's
    /// engine does it, and the change comes back in a snapshot.
    pub fn set_studio(&mut self, place: String, lane: u8, studio: Studio, cx: &mut Context<Self>) {
        self.run(Command::Studio { workspace: self.workspace_id(), place, lane, studio });
        cx.notify();
    }

    pub fn set_rule(&mut self, env: Env, action: Action, rule: Rule, cx: &mut Context<Self>) {
        self.run(Command::SetRule { workspace: self.workspace_id(), env, action, rule });
        cx.notify();
    }

    /// The experiences `key` reaches, by game: "MyGame live, Obby Rush live".
    pub fn reach(&self, key: &Key) -> String {
        let names: Vec<String> = self
            .account
            .workspaces
            .iter()
            .flat_map(|w| {
                w.experiences
                    .iter()
                    .filter(|e| key.universes.contains(&e.universe_id))
                    .map(move |e| format!("{} {}", w.name, e.env.label().to_lowercase()))
            })
            .collect();
        if names.is_empty() { "None of your games".into() } else { names.join(", ") }
    }

    fn toggle_group(&mut self, group: Group, cx: &mut Context<Self>) {
        match self.collapsed.iter().position(|g| *g == group) {
            Some(index) => {
                self.collapsed.remove(index);
                self.unfolds += 1;
            }
            None => self.collapsed.push(group),
        }
        cx.notify();
    }

    /// A sidebar group heading that folds its items away when clicked.
    fn group(&self, group: Group, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = !self.collapsed.contains(&group);
        div()
            .id(match group {
                Group::Workspace => "group-workspace",
                Group::Agents => "group-agents",
            })
            .flex()
            .items_center()
            .gap(px(3.))
            .mt(px(20.))
            .mb(px(4.))
            .px(px(8.))
            .mx(px(-8.))
            .h(px(22.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_size(TEXT_SM)
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(c().muted))
            .hover(|s| s.text_color(rgb(c().text)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
            .child(match group {
                Group::Workspace => "Game",
                Group::Agents => "Agents",
            })
            .child(icon(if open { "chevron-down" } else { "chevron-right" }, 12., c().muted))
    }

    pub fn set_studio_tools(&mut self, tools: StudioTools, cx: &mut Context<Self>) {
        self.run(Command::SetStudioTools { workspace: self.workspace_id(), tools });
        cx.notify();
    }

    /// Changes settings, saves them for the next launch, and tells the host, which acts on some
    /// (idle close, unanswered approvals, notifications, new Studios).
    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let theme = self.settings.theme;
        change(&mut self.settings);
        if self.settings.theme != theme {
            theme::apply(self.settings.theme, cx);
        }
        if let Err(error) = self.settings.save() {
            eprintln!("Could not save settings: {error}");
        }
        self.run(Command::Settings(self.settings.clone()));
        cx.notify();
    }

    pub fn set_output(&mut self, output: Output, cx: &mut Context<Self>) {
        self.output = output;
        cx.notify();
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.workspace().name.clone();
        TitleBar::new().h(px(TITLE_BAR)).child(
            div()
                .flex()
                .items_center()
                .w(px(SIDEBAR))
                .pl(px(TITLE_INSET))
                .pr(px(14.))
                .gap(px(6.))
                .child(
                    // Clicks here are the app's, not the title bar's window drag.
                    div()
                        .id("account")
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(30.))
                        .px(px(6.))
                        .ml(px(-6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(c().hover)))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.menu_open = !this.menu_open;
                            cx.notify();
                        }))
                        .child(avatar(&name, 20.).rounded(px(5.)))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(c().title))
                                .child(name),
                        )
                        .child(icon("chevron-down", 14., c().muted)),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            round("search", "search", false)
                                .tooltip(tip("Search  Ctrl K"))
                                .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx))),
                        )
                        .child(
                            round("compose", "compose", true)
                                .tooltip(tip("New agent task"))
                                .on_click(cx.listener(|this, _, window, cx| this.open_task(window, cx))),
                        ),
                ),
        )
    }

    /// In Settings, the sidebar lists its sections under a way back to the app.
    fn render_settings_sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let back = self.back;
        let mut sidebar = sidebar_frame().child(
            div()
                .id("settings-back")
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(30.))
                .px(px(8.))
                .mx(px(-8.))
                .mb(px(14.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_color(rgb(c().muted))
                .hover(|s| s.bg(rgb(c().hover)).text_color(rgb(c().title)))
                .on_click(cx.listener(move |this, _, _, cx| this.go(back, cx)))
                .child(icon("arrow-left", 16., c().muted))
                .child("Back to app"),
        );
        for (index, section) in Section::ALL.into_iter().enumerate() {
            sidebar = sidebar.child(self.nav(
                format!("nav-section-{index}"),
                icon(section.icon(), 16., c().nav).into_any_element(),
                section.label(),
                Page::Settings(section),
                None,
                cx,
            ));
        }
        sidebar
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        if matches!(self.page, Page::Settings(_)) {
            return self.render_settings_sidebar(cx);
        }
        let workspace = self.workspace();
        let pending = workspace.pending().count();
        let mut agents = div().flex().flex_col();
        if workspace.agents.is_empty() {
            agents =
                agents.child(div().h(px(30.)).flex().items_center().text_color(rgb(c().faint)).child("No agents yet"));
        }
        for index in self.visible_agents() {
            let agent = &workspace.agents[index];
            agents = agents.child(self.nav(
                format!("nav-agent-{index}"),
                self.glyph(index, agent.status(), 16.),
                agent.title.clone(),
                Page::Agent(index),
                None,
                cx,
            ));
        }
        sidebar_frame()
            .child(self.nav(
                "nav-overview",
                icon("home", 16., c().nav).into_any_element(),
                "Overview",
                Page::Overview,
                None,
                cx,
            ))
            .child(self.nav(
                "nav-inbox",
                icon("inbox", 16., c().nav).into_any_element(),
                "Inbox",
                Page::Inbox,
                (pending > 0).then_some(pending),
                cx,
            ))
            .child(self.nav(
                "nav-activity",
                icon("pulse", 16., c().nav).into_any_element(),
                "Activity",
                Page::Activity,
                None,
                cx,
            ))
            .child(self.nav("nav-keys", icon("key", 16., c().nav).into_any_element(), "Keys", Page::Keys, None, cx))
            .child(self.group(Group::Workspace, cx))
            .when(!self.collapsed.contains(&Group::Workspace), |d| {
                d.child(div().flex().flex_col().children(self.workspace_nav(cx)).with_animation(
                    eid("unfold-workspace", self.unfolds),
                    ease(180),
                    |el, t| el.opacity(t),
                ))
            })
            .child(self.group(Group::Agents, cx))
            .when(!self.collapsed.contains(&Group::Agents), |d| {
                d.child(agents.with_animation(eid("unfold-agents", self.unfolds), ease(180), |el, t| el.opacity(t)))
            })
    }

    fn workspace_nav(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            self.nav("nav-game", icon("gamepad", 16., c().nav).into_any_element(), "Game", Page::Game, None, cx),
            self.nav("nav-places", icon("cube", 16., c().nav).into_any_element(), "Places", Page::Places, None, cx),
            self.nav("nav-studio", icon("window", 16., c().nav).into_any_element(), "Studio", Page::Studio, None, cx),
            self.nav("nav-rules", icon("shield", 16., c().nav).into_any_element(), "Rules", Page::Rules, None, cx),
            self.nav("nav-skills", icon("book", 16., c().nav).into_any_element(), "Skills", Page::Skills, None, cx),
        ]
    }

    fn nav(
        &self,
        key: impl Into<SharedString>,
        lead: AnyElement,
        label: impl Into<SharedString>,
        page: Page,
        badge: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key: SharedString = key.into();
        let on = self.page == page || (page == Page::Skills && matches!(self.page, Page::Skill(_)));
        let row = div()
            .id(key.clone())
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(10.))
            .h(px(30.))
            .px(px(8.))
            .mx(px(-8.))
            .rounded(px(6.))
            .cursor_pointer()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if on { c().title } else { c().nav }))
            .when(on, |d| d.bg(rgb(c().nav_on)))
            .active(|s| s.bg(rgb(c().nav_on)))
            .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
            .child(lead)
            .child(div().flex_1().min_w_0().truncate().child(label.into()))
            .when_some(badge, |d, count| {
                d.child(div().text_size(TEXT_SM).text_color(rgb(c().muted)).child(count.to_string()))
            });
        if on { row.into_any_element() } else { self.hover_fade(key, row, c().hover, cx) }
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.signed_out = true;
        self.menu_open = false;
        cx.notify();
    }

    fn render_account_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut workspaces = div().flex().flex_col();
        for (index, workspace) in self.account.workspaces.iter().enumerate() {
            workspaces = workspaces.child(
                menu_item(eid("menu-workspace", index))
                    .on_click(cx.listener(move |this, _, _, cx| this.switch_workspace(index, cx)))
                    .child(avatar(&workspace.name, 16.).rounded(px(4.)))
                    .child(div().flex_1().child(workspace.name.clone()))
                    .when(index == self.current, |d| d.child(icon("check", 14., c().muted))),
            );
        }
        div()
            .absolute()
            .inset_0()
            .child(
                // Clicking anywhere outside the menu closes it.
                div().id("menu-scrim").absolute().inset_0().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.menu_open = false;
                        cx.notify();
                    }),
                ),
            )
            .child(
                div()
                    .id("account-menu")
                    .absolute()
                    .top(px(TITLE_BAR))
                    .left(px(TITLE_INSET - 6.))
                    .w(px(250.))
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(c().edge))
                    .bg(rgb(c().pop))
                    .shadow_lg()
                    .occlude()
                    .child(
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
                                    .child(
                                        div().text_size(TEXT_SM).text_color(rgb(c().muted)).child("alex@example.com"),
                                    ),
                            ),
                    )
                    .child(rule())
                    .child(
                        div()
                            .px(px(8.))
                            .pt(px(6.))
                            .pb(px(2.))
                            .text_size(TEXT_SM)
                            .text_color(rgb(c().muted))
                            .child("Games"),
                    )
                    .child(workspaces)
                    .child(
                        menu_item("menu-new")
                            .on_click(cx.listener(|this, _, window, cx| this.open_workspace(None, window, cx)))
                            .child(icon("plus", 14., c().muted))
                            .child("New game"),
                    )
                    .child(rule())
                    .child(
                        menu_item("menu-settings")
                            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Settings(Section::Appearance), cx)))
                            .child(icon("gear", 14., c().muted))
                            .child(div().flex_1().child("Settings"))
                            .child(div().text_size(TEXT_SM).text_color(rgb(c().faint)).child("Ctrl ,")),
                    )
                    .child(
                        menu_item("menu-account")
                            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Settings(Section::Account), cx)))
                            .child(icon("user", 14., c().muted))
                            .child("Account"),
                    )
                    .child(
                        menu_item("menu-help")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.menu_open = false;
                                cx.open_url("https://github.com/lClayk/Hangar/issues");
                                cx.notify();
                            }))
                            .child(icon("help", 14., c().muted))
                            .child("Help and feedback"),
                    )
                    .child(rule())
                    .child(
                        menu_item("menu-sign-out")
                            .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx)))
                            .child(icon("sign-out", 14., c().muted))
                            .child("Sign out"),
                    )
                    // The menu drops in and fades, starting over each time it opens.
                    .with_animation("account-menu-in", ease(160), |el, t| {
                        el.opacity(t).top(px(TITLE_BAR - 6. * (1. - t)))
                    }),
            )
    }
}

impl Render for Hangar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.signed_out {
            return self.render_signed_out(cx).into_any_element();
        }
        self.sync_skill_editor(window, cx);
        let now = SystemTime::now();
        let agent_menu = match self.page {
            Page::Agent(agent) if self.agent_menu => self.render_agent_menu(agent, cx),
            _ => None,
        };
        div()
            .id("root")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(c().frame))
            .font_family(FONT)
            .text_size(TEXT_BASE)
            .text_color(rgb(c().text))
            .child(self.render_title_bar(cx))
            .child(
                div().flex().flex_1().min_h_0().pr(px(8.)).pb(px(8.)).child(self.render_sidebar(cx)).child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(rgb(c().border))
                        .bg(rgb(c().panel))
                        .overflow_hidden()
                        .children(pages::notice_banner(self, cx))
                        .child(pages::render(self, now, cx)),
                ),
            )
            .when(self.menu_open, |d| d.child(self.render_account_menu(cx)))
            .children(agent_menu)
            .children(self.render_overlay(cx))
            .into_any_element()
    }
}

impl Hangar {
    /// Signed out, the window holds only a way back in. Accounts (Clerk) replace this later.
    fn render_signed_out(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("root")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(c().frame))
            .font_family(FONT)
            .text_size(TEXT_BASE)
            .text_color(rgb(c().text))
            .child(TitleBar::new().h(px(TITLE_BAR)))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .pb(px(TITLE_BAR))
                    .child(h1("Hangar"))
                    .child(muted("You're signed out."))
                    .child(div().mt(px(8.)).child(pill("sign-in", "Sign in", Pill::Primary, None).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.signed_out = false;
                            cx.notify();
                        }),
                    ))),
            )
    }
}

/// A round gray letter mark for a person or game.
fn avatar(name: &str, size: f32) -> Div {
    let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    div()
        .size(px(size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(c().border_2))
        .text_size(px(size * 0.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c().title))
        .child(letter)
}

/// The sidebar's scrolling column.
fn sidebar_frame() -> Stateful<Div> {
    div()
        .id("sidebar")
        .w(px(SIDEBAR))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .pt(px(8.))
        .pl(px(18.))
        .pr(px(14.))
        .overflow_y_scroll()
}

/// A foldable sidebar group.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Workspace,
    Agents,
}

pub fn menu_item(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(9.))
        .h(px(30.))
        .px(px(8.))
        .rounded(px(5.))
        .cursor_pointer()
        .text_color(rgb(c().text))
        .hover(|s| s.bg(rgb(c().input)))
        .active(|s| s.bg(rgb(c().border_2)))
}

pub fn rule() -> Div {
    div().my(px(4.)).h(px(1.)).bg(rgb(c().border_2))
}

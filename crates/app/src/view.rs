//! The window: title bar with the account menu, the sidebar, and the main panel the pages draw in.

use std::time::SystemTime;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{Account, Action, Decision, Env, Key, Rule, Settings, Status, StudioTools, Workspace};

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
    Keys,
    Notifications,
    Privacy,
    Account,
    About,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::Appearance,
        Section::Agents,
        Section::Keys,
        Section::Notifications,
        Section::Privacy,
        Section::Account,
        Section::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Agents => "Agents",
            Section::Keys => "Keys",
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
            Section::Keys => "key",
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
    pub account: Account,
    pub current: usize,
    pub page: Page,
    pub output: Output,
    pub settings: Settings,
    /// Where Settings' Back returns to.
    back: Page,
    menu_open: bool,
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
    focus: FocusHandle,
}

const SIDEBAR: f32 = 242.;
const TITLE_BAR: f32 = 40.;
/// Space before the title bar's content, past the traffic lights on macOS.
const TITLE_INSET: f32 = if cfg!(target_os = "macos") { 84. } else { 18. };
const WORKSPACE_COLORS: [u32; 4] = [0x5e6ad2, 0x4cb782, 0xf2994a, 0x4ea7fc];

/// A numbered element id, for rows built from lists.
pub fn eid(name: &'static str, index: usize) -> ElementId {
    ElementId::NamedInteger(name.into(), index as u64)
}

impl Hangar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        theme::apply(settings.theme, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Hangar {
            account: hangar_core::demo::account(SystemTime::now()),
            collapsed: Vec::new(),
            fresh: None,
            fresh_seq: 0,
            flipped: None,
            hover: None,
            hover_prev: None,
            hover_seq: 0,
            unfolds: 0,
            current: 0,
            page: Page::Agent(0),
            output: Output::Open,
            menu_open: false,
            back: Page::Overview,
            settings,
            focus,
        }
    }

    pub fn workspace(&self) -> &Workspace {
        &self.account.workspaces[self.current]
    }

    fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.account.workspaces[self.current]
    }

    pub fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        if !matches!(self.page, Page::Settings(_)) {
            self.back = self.page;
        }
        self.page = page;
        self.fresh = None;
        self.flipped = None;
        self.menu_open = false;
        cx.notify();
    }

    fn switch_workspace(&mut self, index: usize, cx: &mut Context<Self>) {
        self.current = index;
        self.page = Page::Overview;
        self.fresh = None;
        self.menu_open = false;
        cx.notify();
    }

    pub fn decide(&mut self, agent: usize, event: usize, decision: Decision, cx: &mut Context<Self>) {
        if let Some(a) = self.workspace_mut().agents.get_mut(agent)
            && a.decide(event, decision)
        {
            self.mark_fresh(agent, event);
        }
        cx.notify();
    }

    pub fn end_session(&mut self, agent: usize, cx: &mut Context<Self>) {
        if let Some(a) = self.workspace_mut().agents.get_mut(agent) {
            a.end(SystemTime::now());
            a.studio_hidden = true;
            let last = a.events.len() - 1;
            self.mark_fresh(agent, last);
        }
        cx.notify();
    }

    fn mark_fresh(&mut self, agent: usize, event: usize) {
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

    pub fn toggle_studio(&mut self, agent: usize, cx: &mut Context<Self>) {
        if let Some(agent) = self.workspace_mut().agents.get_mut(agent) {
            agent.studio_hidden = !agent.studio_hidden;
        }
        cx.notify();
    }

    pub fn set_rule(&mut self, env: Env, action: Action, rule: Rule, cx: &mut Context<Self>) {
        self.workspace_mut().rules.set(env, action, rule);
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
                Group::Workspace => "Workspace",
                Group::Agents => "Agents",
            })
            .child(icon(if open { "chevron-down" } else { "chevron-right" }, 12., c().muted))
    }

    pub fn set_studio_tools(&mut self, tools: StudioTools, cx: &mut Context<Self>) {
        self.workspace_mut().studio_tools = tools;
        cx.notify();
    }

    /// Changes settings and saves them for the next launch.
    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let theme = self.settings.theme;
        change(&mut self.settings);
        if self.settings.theme != theme {
            theme::apply(self.settings.theme, cx);
        }
        if let Err(error) = self.settings.save() {
            eprintln!("Could not save settings: {error}");
        }
        cx.notify();
    }

    pub fn set_output(&mut self, output: Output, cx: &mut Context<Self>) {
        self.output = output;
        cx.notify();
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.workspace().name.clone();
        let color = WORKSPACE_COLORS[self.current % WORKSPACE_COLORS.len()];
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
                        .child(avatar(&name, color, 20.).rounded(px(5.)))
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
                        .child(round("search", "search", false).tooltip(tip("Search")))
                        .child(round("compose", "compose", true).tooltip(tip("New agent task"))),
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
        let hide_finished = self.settings.hide_finished;
        for (index, agent) in workspace.agents.iter().enumerate() {
            if hide_finished
                && matches!(agent.status(), Status::Done | Status::Ended)
                && self.page != Page::Agent(index)
            {
                continue;
            }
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
        let on = self.page == page;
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

    /// A click handler that closes the account menu; its items that have no page yet use it.
    fn close_menu(cx: &mut Context<Self>) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(|this, _, _, cx| {
            this.menu_open = false;
            cx.notify();
        })
    }

    fn render_account_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut workspaces = div().flex().flex_col();
        for (index, workspace) in self.account.workspaces.iter().enumerate() {
            let color = WORKSPACE_COLORS[index % WORKSPACE_COLORS.len()];
            workspaces = workspaces.child(
                menu_item(eid("menu-workspace", index))
                    .on_click(cx.listener(move |this, _, _, cx| this.switch_workspace(index, cx)))
                    .child(avatar(&workspace.name, color, 16.).rounded(px(4.)))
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
                            .child(avatar("Alex Rivera", 0x52525b, 28.))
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
                            .child("Workspaces"),
                    )
                    .child(workspaces)
                    .child(
                        menu_item("menu-new")
                            .on_click(Self::close_menu(cx))
                            .child(icon("plus", 14., c().muted))
                            .child("New workspace"),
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
                            .on_click(Self::close_menu(cx))
                            .child(icon("help", 14., c().muted))
                            .child("Help and feedback"),
                    )
                    .child(rule())
                    .child(
                        menu_item("menu-sign-out")
                            .on_click(Self::close_menu(cx))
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = SystemTime::now();
        div()
            .id("root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keys = &event.keystroke;
                if keys.key == "escape" && this.menu_open {
                    this.menu_open = false;
                    cx.notify();
                } else if keys.key == "escape" && matches!(this.page, Page::Settings(_)) {
                    this.go(this.back, cx);
                } else if keys.key == "," && (keys.modifiers.control || keys.modifiers.platform) {
                    this.go(Page::Settings(Section::Appearance), cx);
                }
            }))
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
                        .child(pages::render(self, now, cx)),
                ),
            )
            .when(self.menu_open, |d| d.child(self.render_account_menu(cx)))
    }
}

/// A round letter mark for a person or workspace.
fn avatar(name: &str, color: u32, size: f32) -> Div {
    let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    div()
        .size(px(size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(color))
        .text_size(px(size * 0.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xffffff))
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

fn menu_item(id: impl Into<ElementId>) -> Stateful<Div> {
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

fn rule() -> Div {
    div().my(px(4.)).h(px(1.)).bg(rgb(c().border_2))
}

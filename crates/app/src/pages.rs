//! What the main panel shows for each page: a top bar, then the page body.

use std::time::SystemTime;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Action, Choice, Command, Env, Key, Place, Rule, Settings, Skill, SkillKind, Studio, StudioTools, SyncMode,
    SyncState, Theme, ago, pick_key, pick_key_for, skills,
};

use crate::forms::{Confirm, FolderFor, folder_row};
use crate::menu::MenuKind;
use crate::overview::rich;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, Section, SkillSave, eid};
use crate::{agent, overview};

pub fn render(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    match view.page {
        Page::Agent(index) if index < view.workspace().agents.len() => agent::agent(view, index, now, cx),
        Page::Agent(_) | Page::Overview => overview::overview(view, now, cx),
        Page::Inbox => overview::inbox(view, now, cx),
        Page::Activity => overview::activity(view, now, cx),
        Page::Places => places(view, cx),
        Page::Studio => studio(view, cx),
        Page::Keys => keys(view, now, cx),
        Page::Rules => rules(view, now, cx),
        Page::Skill(index) if index < view.workspace().skills.len() => skill(view, index, cx),
        Page::Skill(_) | Page::Skills => skills(view, cx),
        Page::Game => game(view, now, cx),
        Page::Settings(section) => settings(view, section, cx),
    }
}

/// The 46px bar across the panel's top, empty; `top_bar` fills it the usual way.
fn bar() -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(9.))
        .h(px(46.))
        .pl(px(22.))
        .pr(px(14.))
        .border_b_1()
        .border_color(rgb(c().border))
}

/// The top bar: a lead icon, the title, a muted note, and actions.
pub fn top_bar(lead: impl IntoElement, title: impl Into<SharedString>, note: Option<String>) -> Div {
    bar()
        .child(lead)
        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child(title.into()))
        .when_some(note, |d, note| d.child(muted(note)))
}

/// A page: its top bar over its body.
fn page(top: Div, body: impl IntoElement) -> AnyElement {
    div().flex().flex_col().size_full().child(top).child(body).into_any_element()
}

/// A faint info glyph for the top bar, explaining the page on hover instead of a paragraph on it.
fn info(id: &'static str, text: &'static str) -> Stateful<Div> {
    div().id(id).p(px(3.)).tooltip(tip(text)).child(icon("info", 14., c().faint))
}

/// A scrolling page body with a centered reading column.
pub fn body(id: &'static str) -> Stateful<Div> {
    div().id(id).flex_1().min_h_0().overflow_y_scroll().px(px(72.)).pt(px(28.)).pb(px(48.))
}

pub fn column() -> Div {
    div().flex().flex_col().w_full().max_w(px(760.)).mx_auto()
}

/// The wider column of table pages, such as Keys.
fn wide_column() -> Div {
    column().max_w(px(960.))
}
/// The host's last problem, across the top of every page until dismissed.
pub fn notice_banner(view: &Hangar, cx: &mut Context<Hangar>) -> Option<Div> {
    let notice = view.notice.clone()?;
    Some(
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(9.))
            .min_h(px(36.))
            .pl(px(22.))
            .pr(px(14.))
            .border_b_1()
            .border_color(rgb(c().border))
            .child(icon("status-alert", 14., c().red))
            .child(div().flex_1().min_w_0().py(px(8.)).text_color(rgb(c().text)).child(notice))
            .child(
                icon_button("dismiss-notice", "x", "Dismiss")
                    .on_click(cx.listener(|this, _, _, cx| this.clear_notice(cx))),
            ),
    )
}

/// When a key expires, from its exact expiry: "Expires today" through its last day, then "Expired".
pub fn expiry(key: &Key, days: u64, now: SystemTime) -> String {
    match days {
        _ if key.expired(now) => "Expired".into(),
        0 => "Expires today".into(),
        1 => "Expires tomorrow".into(),
        days => format!("Expires in {days} days"),
    }
}

fn places(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let rows: Vec<AnyElement> =
        workspace.places.iter().enumerate().map(|(index, place)| place_row(view, index, place, cx)).collect();
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            top_bar(icon("cube", 16., c().muted), "Places", None).child(div().flex_1()).child(
                pill("add-place", "Add place", Pill::Outline, Some("plus"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_place(None, window, cx))),
            ),
        )
        .child(
            body("places").child(
                column()
                    .child(h1("Places"))
                    .child(
                        muted("Each place syncs from its files. Each agent works in a lane: the place's folder in its own working copy.")
                            .mt(px(4.)),
                    )
                    .child(div().mt(px(24.)).child(if rows.is_empty() {
                        empty(
                            "No places yet. Add one to sync it from its project folder.",
                            Some(
                                pill("empty-add-place", "Add place", Pill::Primary, Some("plus"))
                                    .on_click(cx.listener(|this, _, window, cx| this.open_place(None, window, cx))),
                            ),
                        )
                    } else {
                        card(rows)
                    })),
            ),
        )
        .into_any_element()
}

/// A place: its sync mode, state and folder, what keeps it from syncing, its latest log lines, then
/// the sync switch, edit and remove.
fn place_row(view: &Hangar, index: usize, place: &Place, cx: &mut Context<Hangar>) -> AnyElement {
    let serving = place.sync.state != SyncState::Off;
    let problem = place.sync.problem.clone().or_else(|| {
        let first = place.sync.errors.first()?;
        Some(match place.sync.errors.len() {
            1 => first.clone(),
            n => format!("{first} (and {} more)", n - 1),
        })
    });
    let log =
        place.sync.log.iter().filter(|_| serving).map(|line| mono(line.clone()).text_color(rgb(c().faint)).truncate());
    let switch = (place.mode != SyncMode::None).then(|| {
        pill(
            eid("sync", index),
            if serving { "Stop" } else { "Start" },
            Pill::Outline,
            Some(if serving { "stop" } else { "play" }),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.run(Command::Sync { workspace: this.workspace_id(), place: index, on: !serving });
            cx.notify();
        }))
    });
    card_row()
        .child(view.sync_dot(&place.name, 0, place.sync.state))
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
                        .gap(px(8.))
                        .child(
                            div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child(place.name.clone()),
                        )
                        .child(mono(place_ids(place)).text_color(rgb(c().muted)))
                        .child(muted(place.mode.label()).text_size(TEXT_SM)),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .text_size(TEXT_SM)
                        .text_color(rgb(c().muted))
                        .child(sync_label(&place.sync, &place.mode))
                        .child(mono(place.folder.display().to_string()).min_w_0().truncate()),
                )
                .children(problem.map(|problem| div().text_size(TEXT_SM).text_color(rgb(c().red)).child(problem)))
                .children(log),
        )
        .child(div().w(px(84.)).flex().justify_end().children(switch))
        .child(
            icon_button(eid("edit-place", index), "pencil", "Edit place")
                .on_click(cx.listener(move |this, _, window, cx| this.open_place(Some(index), window, cx))),
        )
        .child(
            icon_button(eid("remove-place", index), "trash", "Remove place").on_click(
                cx.listener(move |this, _, window, cx| this.confirm(Confirm::RemovePlace(index), window, cx)),
            ),
        )
        .into_any_element()
}

/// "live 123456 · test 654321", leaving out an environment without one.
fn place_ids(place: &Place) -> String {
    let ids =
        Env::ALL.into_iter().filter_map(|env| Some(format!("{} {}", env.label().to_lowercase(), place.ids.get(env)?)));
    ids.collect::<Vec<_>>().join(" · ")
}

fn studio(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    // The engine's real Studios, one per lane, with the agents working in each.
    let windows: Vec<AnyElement> = view
        .studios
        .iter()
        .filter(|s| s.workspace == workspace.id)
        .enumerate()
        .map(|(index, lane)| {
            let studio = lane.studio;
            let agents: Vec<&str> = workspace
                .agents
                .iter()
                .filter(|a| a.live() && a.place == lane.place && a.lane == lane.lane)
                .map(|a| a.title.as_str())
                .collect();
            let (place, number) = (lane.place.clone(), lane.lane);
            let close = place.clone();
            card_row()
                .child(icon("window", 16., c().muted))
                .child(div().font_weight(FontWeight::MEDIUM).child(format!("{}, lane {}", lane.place, lane.lane)))
                .child(muted({
                    let shown = if studio == Studio::Hidden { "Hidden" } else { "Shown" };
                    if agents.is_empty() { shown.to_string() } else { format!("{shown} · {}", agents.join(", ")) }
                }))
                .child(mono(lane.folder.display().to_string()).min_w_0().truncate().text_color(rgb(c().faint)))
                .child(div().flex_1())
                .child(
                    pill(
                        eid("studio-toggle", index),
                        if studio == Studio::Hidden { "Show" } else { "Hide" },
                        Pill::Outline,
                        None,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_studio(place.clone(), number, studio.toggled(), cx)),
                    ),
                )
                .child(pill(eid("studio-close", index), "Close", Pill::Outline, None).on_click(
                    cx.listener(move |this, _, _, cx| this.set_studio(close.clone(), number, Studio::Closed, cx)),
                ))
                .into_any_element()
        })
        .collect();

    let tools: Vec<AnyElement> = StudioTools::ALL
        .into_iter()
        .enumerate()
        .map(|(index, tools)| {
            let note = match tools {
                StudioTools::Hangar => "Built in. Grows to cover every Studio job.",
                StudioTools::StudioMcp => "Studio's built-in MCP, for jobs Hangar doesn't cover yet.",
                StudioTools::Community => "The community Studio MCP.",
            };
            card_row()
                .id(eid("tools", index))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(c().card_hover)))
                .on_click(cx.listener(move |this, _, _, cx| this.set_studio_tools(tools, cx)))
                .child(radio(workspace.studio_tools == tools))
                .child(div().font_weight(FontWeight::MEDIUM).child(tools.label()))
                .child(muted(note))
                .into_any_element()
        })
        .collect();

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon("window", 16., c().muted), "Studio", None))
        .child(
            body("studio").child(
                column()
                    .child(h1("Studio"))
                    .child(muted("Every agent gets its own Studio in its lane, hidden unless you show it.").mt(px(4.)))
                    // Without the bridge plugin no Studio reaches Hangar, so say so here too.
                    .when(!view.bridge.installed, |d| d.child(div().mt(px(16.)).child(bridge(view, cx))))
                    .child(h2("Open windows"))
                    .child(if windows.is_empty() { muted("No Studio is open.") } else { card(windows) })
                    .child(h2("Studio tools for agents"))
                    .child(card(tools)),
            ),
        )
        .into_any_element()
}

/// Widths of the Keys table's fixed columns; Reaches takes the rest.
const KEY_NAME: f32 = 190.;
const KEY_USED: f32 = 96.;
const KEY_EXPIRES: f32 = 104.;
const KEY_ACTIONS: f32 = 150.;

/// The account's keys as a table: credentials that reach experiences across games.
fn keys(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let header = card_row()
        .py(px(8.))
        .min_h(px(36.))
        .text_size(TEXT_SM)
        .text_color(rgb(c().muted))
        .child(div().w(px(KEY_NAME)).flex_shrink_0().child("Name"))
        .child(div().flex_1().child("Reaches"))
        .child(div().w(px(KEY_USED)).flex_shrink_0().flex().justify_end().child("Last used"))
        .child(div().w(px(KEY_EXPIRES)).flex_shrink_0().flex().justify_end().child("Expires"))
        .child(div().w(px(KEY_ACTIONS)).flex_shrink_0());
    let mut rows = vec![header.into_any_element()];
    for (index, key) in view.account.keys.iter().enumerate() {
        rows.push(key_row(view, index, key, now, cx));
    }
    let table = if view.account.keys.is_empty() {
        empty(
            "No keys yet. Add one from Creator Hub so agents can use Open Cloud. Agents never see it.",
            Some(
                pill("empty-add-key", "Add key", Pill::Primary, Some("plus"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_key(None, window, cx))),
            ),
        )
    } else {
        card(rows)
    };
    let top = top_bar(icon("key", 16., c().muted), "Keys", Some("Shared by all your games".into()))
        .child(info(
            "keys-info",
            "Open Cloud keys are only credentials. One key can reach many games, and each game's Rules decide what agents may do with it. Agents never see a key.",
        ))
        .child(div().flex_1())
        .child(
            pill("add-key", "Add key", Pill::Outline, Some("plus"))
                .on_click(cx.listener(|this, _, window, cx| this.open_key(None, window, cx))),
        );
    page(
        top,
        body("keys").child(
            wide_column().child(table).child(h2("Expiry")).child(card([setting(
                "Warn before a key expires",
                Some("Keys this close to expiring show in Overview."),
                choice(view, "expiry", view.settings.expiry_warning, |s, v| s.expiry_warning = v, cx),
            )
            .into_any_element()])),
        ),
    )
}

/// A key's row: its name and what it can do, what it reaches (this game first), when it was last
/// used and when it expires, then Rotate (once it expires soon), Re-check, Edit and Remove.
/// Right-click opens the same actions as a menu.
fn key_row(view: &Hangar, index: usize, key: &Key, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let days = key.days_left(now);
    let expired = key.expired(now);
    let expiring = expired || days.is_some_and(|days| days < view.settings.expiry_warning.days());
    let expiry_color = match days {
        _ if expired => c().red,
        Some(0..=3) => c().red,
        _ if expiring => c().orange,
        _ => c().muted,
    };
    let expires = match days {
        None => "Never".to_string(),
        Some(_) if expired => "Expired".into(),
        Some(0) => "Today".into(),
        Some(1) => "Tomorrow".into(),
        Some(days) => format!("In {days} days"),
    };
    let used = key.last_used.map_or("Never".to_string(), |at| ago(at, now));
    let recheck = if view.rechecking.contains(&key.id) {
        div().id(eid("rechecking-key", index)).p(px(5.)).tooltip(tip("Checking with Roblox")).child(icon(
            "status-queued",
            14.,
            c().faint,
        ))
    } else {
        icon_button(eid("recheck-key", index), "refresh", "Re-check with Roblox")
            .on_click(cx.listener(move |this, _, _, cx| this.recheck_key(index, cx)))
    };
    let actions = div()
        .w(px(KEY_ACTIONS))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(2.))
        .when(expiring, |d| {
            d.child(
                pill(eid("rotate-key", index), "Rotate", Pill::Outline, None)
                    .h(px(24.))
                    .px(px(9.))
                    .mr(px(4.))
                    .text_size(TEXT_SM)
                    .tooltip(tip("Paste a new secret for this key"))
                    .on_click(cx.listener(move |this, _, window, cx| this.rotate_key(index, window, cx))),
            )
        })
        .child(recheck)
        .child(
            icon_button(eid("edit-key", index), "pencil", "Edit")
                .on_click(cx.listener(move |this, _, window, cx| this.open_key(Some(index), window, cx))),
        )
        .child(
            icon_button(eid("remove-key", index), "trash", "Remove")
                .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::RemoveKey(index), window, cx))),
        );
    let line = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .w(px(KEY_NAME))
                .flex_shrink_0()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon("key", 14., c().muted))
                .child(row_title(key.name.clone()).min_w_0().truncate()),
        )
        .child(div().flex_1().min_w_0().child(reach_text(view, key)))
        .child(time(used).w(px(KEY_USED)).flex().justify_end())
        .child(
            div().w(px(KEY_EXPIRES)).flex_shrink_0().flex().justify_end().text_color(rgb(expiry_color)).child(expires),
        )
        .child(actions);
    div()
        .id(eid("key-row", index))
        .flex()
        .flex_col()
        .gap(px(6.))
        .px(px(16.))
        .py(px(10.))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.open_menu(MenuKind::Key(index), e.position, Anchor::TopLeft, cx)
            }),
        )
        .child(line)
        .child(div().pl(px(22.)).child(capabilities(index, key)))
        .into_any_element()
}

/// The experiences a key reaches, by game, this game's first and brighter: "MyGame live, Obby live".
fn reach_text(view: &Hangar, key: &Key) -> AnyElement {
    let mut order: Vec<usize> = (0..view.account.workspaces.len()).collect();
    order.sort_by_key(|&index| index != view.current);
    let mut parts: Vec<(String, bool)> = Vec::new();
    for index in order {
        let workspace = &view.account.workspaces[index];
        for experience in workspace.experiences.iter().filter(|e| key.universes.contains(&e.universe_id)) {
            if !parts.is_empty() {
                parts.push((", ".into(), false));
            }
            let name = format!("{} {}", workspace.name, experience.env.label().to_lowercase());
            parts.push((name, index == view.current));
        }
    }
    if parts.is_empty() {
        return muted("None of your games").into_any_element();
    }
    div().text_color(rgb(c().muted)).truncate().child(rich(&parts)).into_any_element()
}

/// What a key can do, as the Hangar actions its scopes cover, with its raw scopes on hover.
fn capabilities(index: usize, key: &Key) -> AnyElement {
    if key.scopes.is_empty() {
        return time("Scopes unknown. Re-check to read them from Roblox.").into_any_element();
    }
    let raw: Vec<String> =
        key.scopes.iter().map(|s| format!("{} {}", s.name, s.operations.join(", ")).trim().to_string()).collect();
    let actions: Vec<Action> = Action::ALL.into_iter().filter(|action| key.covers(*action) == Some(true)).collect();
    div()
        .id(eid("key-scopes", index))
        .flex()
        .flex_wrap()
        .gap(px(4.))
        .when(actions.is_empty(), |d| d.child(time("No scopes Hangar uses")))
        .children(actions.into_iter().map(|action| tag(action.label())))
        .tooltip(tip_text(raw.join("\n")))
        .into_any_element()
}

/// Width of a rule cell: the Allow, Ask, Deny track with room for the scope dot.
const RULE_CELL: f32 = 200.;

/// The game's rules: what agents may do to its live and test experience. An Allow on live shows
/// in orange; an orange dot marks a cell whose key lacks the scope for its action.
fn rules(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let header = card_row()
        .py(px(8.))
        .min_h(px(44.))
        .text_size(TEXT_SM)
        .text_color(rgb(c().muted))
        .child(div().flex_1().child("Action"))
        .children(Env::ALL.map(|env| {
            let universe = workspace.experience(env).map_or("Not set".to_string(), |e| e.universe_id.to_string());
            div()
                .w(px(RULE_CELL))
                .flex()
                .flex_col()
                .items_center()
                .child(env.label())
                .child(mono(universe).text_size(px(11.)).text_color(rgb(c().faint)))
        }));
    let mut rows = vec![header.into_any_element()];
    for (action_index, action) in Action::ALL.into_iter().enumerate() {
        let mut row = card_row().py(px(7.)).min_h(px(40.)).child(div().flex_1().child(action.label()));
        for (env_index, env) in Env::ALL.into_iter().enumerate() {
            let rule_now = workspace.rules.get(env, action);
            let current = Rule::ALL.iter().position(|r| *r == rule_now);
            let key = format!("rule-{action_index}-{env_index}");
            let items = Rule::ALL.into_iter().enumerate().map(|(rule_index, rule)| {
                let id = (action_index * 10 + env_index) * 10 + rule_index;
                let key = key.clone();
                let on = current == Some(rule_index);
                // Allowing an action on live is the one setting worth a second look.
                segment(eid("rule", id), rule.label(), on)
                    .when(on && env == Env::Live && rule == Rule::Allow, |d| d.text_color(rgb(c().orange)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.slide_from(key.clone(), current);
                        this.set_rule(env, action, rule, cx)
                    }))
            });
            let track = segmented(key.clone(), items, current, view.slid(&key));
            let lacking = workspace
                .experience(env)
                .filter(|_| rule_now != Rule::Deny)
                .and_then(|e| pick_key_for(&view.account.keys, e.universe_id, action, now))
                .filter(|key| key.covers(action) == Some(false));
            let dot = lacking.map(|key| {
                div()
                    .id(eid("lacks", action_index * 10 + env_index))
                    .p(px(3.))
                    .cursor_pointer()
                    .tooltip(tip_text(format!(
                        "{} lacks the scope for {}. Click to open Keys.",
                        key.name,
                        action.label()
                    )))
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Keys, cx)))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(c().orange)))
            });
            row = row.child(
                div()
                    .w(px(RULE_CELL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .child(div().w(px(12.)))
                    .child(track)
                    .child(div().w(px(12.)).flex().justify_center().children(dot)),
            );
        }
        rows.push(row.into_any_element());
    }
    let top = top_bar(icon("shield", 16., c().muted), "Rules", None)
        .child(info(
            "rules-info",
            "What agents may do to this game. Ask puts an approval in your Inbox; you can allow once or for the session.",
        ))
        .child(div().flex_1())
        .child(
            pill("rule-presets", "Presets", Pill::Outline, None).child(icon("chevron-down", 12., c().muted)).on_click(
                cx.listener(|this, e: &ClickEvent, _, cx| {
                    this.open_menu(MenuKind::RulePresets, e.position(), Anchor::TopRight, cx)
                }),
            ),
        );
    page(top, body("rules").child(column().child(card(rows))))
}

fn skills(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let top = top_bar(icon("book", 16., c().muted), "Skills", None).child(info(
        "skills-info",
        "General skills go to every agent, role skills to agents working in that role. Each is a file in the game's .hangar/skills.",
    ));
    if workspace.folder.is_none() {
        let set = pill("skills-game", "Set game folder", Pill::Primary, Some("folder"))
            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Game, cx)));
        let line = "Skills live in the game's repo, in .hangar/skills. Set the game folder first.";
        return page(top, body("skills").child(column().child(empty(line, Some(set)))));
    }
    let mut general = Vec::new();
    let mut roles = Vec::new();
    for (index, skill) in workspace.skills.iter().enumerate() {
        let row = card_row()
            .id(eid("skill", index))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(c().card_hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Skill(index), cx)))
            .child(icon("book", 16., c().muted))
            .child(row_title(skill_name(skill)))
            .child(muted(skill.summary.clone()).flex_1().min_w_0().truncate());
        match &skill.kind {
            SkillKind::General => general.push(row.into_any_element()),
            SkillKind::Role(role) => {
                // A UI skill for the UI role needs no tag saying so.
                let shown = match role.as_str() {
                    "" => Some("No role".to_string()),
                    role if role.eq_ignore_ascii_case(&skill.name) => None,
                    role => Some(role.to_string()),
                };
                roles
                    .push(row.child(div().w(px(80.)).flex().justify_end().children(shown.map(tag))).into_any_element());
            }
        }
    }
    let top = top.child(div().flex_1()).child(pill("add-skill", "Add skill", Pill::Outline, Some("plus")).on_click(
        cx.listener(|this, _, _, cx| {
            let skills = &mut this.workspace_mut().skills;
            skills.push(Skill {
                file: String::new(),
                name: String::new(),
                summary: String::new(),
                kind: SkillKind::General,
                body: String::new(),
            });
            let index = skills.len() - 1;
            this.go(Page::Skill(index), cx);
        }),
    ));
    let (general_count, role_count) = (general.len(), roles.len());
    page(
        top,
        body("skills").child(
            column()
                .child(h2_count("General", general_count).mt_0())
                .child(if general.is_empty() {
                    empty("No general skills. Every agent gets these.", None)
                } else {
                    card(general)
                })
                .child(h2_count("Roles", role_count))
                .child(if roles.is_empty() {
                    empty("No role skills. Agents working in a role get its skills.", None)
                } else {
                    card(roles)
                }),
        ),
    )
}

/// One skill, edited in place; every change saves as it is typed. Its instructions fill the page.
fn skill(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let skill = &workspace.skills[index];
    let general = skill.kind == SkillKind::General;
    let file = workspace
        .folder
        .as_ref()
        .filter(|_| !skill.file.is_empty())
        .map(|folder| (folder.clone(), skills::dir(folder).join(format!("{}.md", skill.file))));
    let save = view.skill_save.as_ref().map(|(save, seq)| {
        let (text, color) = match save {
            SkillSave::Pending => ("Saving".to_string(), c().faint),
            SkillSave::Saved => ("Saved".to_string(), c().muted),
            SkillSave::Failed(error) => (format!("Not saved: {error}"), c().red),
        };
        div().max_w(px(320.)).truncate().text_size(TEXT_SM).text_color(rgb(color)).child(text).with_animation(
            eid("skill-save", *seq),
            ease(140),
            |el, t| el.opacity(t),
        )
    });
    let open = pill("open-skill", "Open file", Pill::Outline, Some("file"));
    let open = match file.clone() {
        Some((_, path)) => open.on_click(move |_, _, cx| cx.open_with_system(&path)),
        None => disabled(open).tooltip(tip("The file is written once the skill has a name")),
    };
    let top =
        bar()
            .child(icon("book", 16., c().muted))
            .child(
                div()
                    .id("crumb-skills")
                    .cursor_pointer()
                    .text_color(rgb(c().muted))
                    .hover(|s| s.text_color(rgb(c().title)))
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Skills, cx)))
                    .child("Skills"),
            )
            .child(div().text_color(rgb(c().faint)).child("/"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(c().title))
                    .child(skill_name(skill)),
            )
            .child(div().flex_1())
            .children(save)
            .child(open)
            .child(pill("delete-skill", "Delete", Pill::Danger, Some("trash")).on_click(
                cx.listener(move |this, _, window, cx| this.confirm(Confirm::DeleteSkill(index), window, cx)),
            ));
    let Some(editor) = &view.skill_editor else {
        return page(top, div());
    };
    let on = Some(usize::from(!general));
    let kind = segmented(
        "skill-kind",
        [("skill-general", "General", true), ("skill-role", "Role", false)].map(|(id, label, to_general)| {
            segment(id, label, general == to_general).on_click(cx.listener(move |this, _, _, cx| {
                this.slide_from("skill-kind", on);
                this.set_skill_kind(index, to_general, cx)
            }))
        }),
        on,
        view.slid("skill-kind"),
    );
    // The game's roles, one click away under the Role field.
    let role_now = match &skill.kind {
        SkillKind::Role(role) => Some(role.as_str()),
        SkillKind::General => None,
    };
    let chips: Vec<Stateful<Div>> = workspace
        .roles()
        .into_iter()
        .enumerate()
        .map(|(chip, role)| {
            let on = role_now == Some(role.as_str());
            div()
                .id(eid("role-chip", chip))
                .h(px(22.))
                .px(px(9.))
                .flex()
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(rgb(if on { c().edge } else { c().border_2 }))
                .when(on, |d| d.bg(rgb(c().input)))
                .text_size(TEXT_SM)
                .text_color(rgb(if on { c().title } else { c().muted }))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(c().input)).text_color(rgb(c().text)))
                .child(role.clone())
                .on_click(cx.listener(move |this, _, window, cx| this.pick_role(index, role.clone(), window, cx)))
        })
        .collect();
    // Its file, roughly what it costs an agent to read (four characters a token), and who has it.
    let path = match &file {
        Some((folder, path)) => path.strip_prefix(folder).unwrap_or(path).display().to_string(),
        None => "Not saved yet".into(),
    };
    let tokens = (skill.name.len() + skill.summary.len() + skill.body.len()).div_ceil(4);
    let users: Vec<(usize, String)> = workspace
        .agents
        .iter()
        .enumerate()
        .filter(|(_, agent)| agent.skills.contains(&skill.name))
        .map(|(agent, a)| (agent, a.title.clone()))
        .collect();
    let last = users.len().saturating_sub(1);
    let footer = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .text_size(TEXT_SM)
        .text_color(rgb(c().faint))
        .child(mono(path))
        .child("·")
        .child(format!("~{tokens} tokens"))
        .child("·")
        .child(if users.is_empty() { "No agent has it yet" } else { "Used by" })
        .children(users.into_iter().enumerate().map(|(n, (agent, title))| {
            div()
                .id(eid("skill-user", agent))
                .cursor_pointer()
                .text_color(rgb(c().muted))
                .hover(|s| s.text_color(rgb(c().title)))
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(agent), cx)))
                .child(if n < last { format!("{title},") } else { title })
        }));
    let editor_body = column()
        .flex_1()
        .min_h_0()
        .gap(px(18.))
        .child(
            div()
                .flex()
                .gap(px(12.))
                .child(labeled("Name", field(&editor.name)).w(px(240.)).flex_shrink_0())
                .child(labeled("Summary", field(&editor.summary)).flex_1().min_w_0()),
        )
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(12.))
                .child(labeled("Given to", kind))
                .when(!general, |d| d.child(labeled("Role", field(&editor.role)).flex_1())),
        )
        .when(!general && !chips.is_empty(), |d| {
            d.child(div().flex().flex_wrap().gap(px(6.)).mt(px(-8.)).children(chips))
        })
        .child(
            div()
                .flex_1()
                .min_h(px(320.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(meta("Instructions"))
                .child(div().flex_1().min_h_0().child(text_area(&editor.body, relative(1.)))),
        )
        .child(footer);
    page(top, div().flex_1().min_h_0().flex().flex_col().px(px(72.)).pt(px(28.)).pb(px(24.)).child(editor_body))
}

/// The game: its live and test experiences with the key that reaches each, its folder, and a way
/// to delete it.
fn game(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let current = view.current;
    let only = view.account.workspaces.len() == 1;
    let universe = |env: Env, hint: &'static str| {
        let control = match workspace.experience(env) {
            None => muted("Not set").into_any_element(),
            Some(experience) => div()
                .flex()
                .items_center()
                .gap(px(14.))
                .child(mono(experience.universe_id.to_string()).text_color(rgb(c().muted)))
                .child(match pick_key(&view.account.keys, experience.universe_id, now) {
                    Some(key) => div()
                        .id(eid("game-key", usize::from(env == Env::Test)))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .text_color(rgb(c().text))
                        .hover(|s| s.text_color(rgb(c().title)))
                        .tooltip(tip("The key Hangar uses here. Click to open Keys."))
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Keys, cx)))
                        .child(icon("key", 14., c().muted))
                        .child(key.name.clone())
                        .into_any_element(),
                    None => div().text_color(rgb(c().red)).child("No key reaches it").into_any_element(),
                })
                .into_any_element(),
        };
        setting(format!("{} universe", env.label()), Some(hint), control).into_any_element()
    };
    let rows =
        [universe(Env::Live, "The experience players use."), universe(Env::Test, "A copy agents can work on freely.")];
    let delete = pill("delete-workspace", "Delete game", Pill::Danger, Some("trash"));
    let delete = if only {
        disabled(delete).tooltip(tip("Your only game can't be deleted"))
    } else {
        delete.on_click(
            cx.listener(move |this, _, window, cx| this.confirm(Confirm::DeleteWorkspace(current), window, cx)),
        )
    };
    let top = top_bar(icon("gamepad", 16., c().muted), "Game", None).child(div().flex_1()).child(
        pill("edit-game", "Edit", Pill::Outline, Some("pencil"))
            .on_click(cx.listener(move |this, _, window, cx| this.open_workspace(Some(current), window, cx))),
    );
    page(
        top,
        body("game").child(
            column()
                .child(h1(workspace.name.clone()))
                .child(
                    div().mt(px(24.)).child(card(rows.into_iter().chain([setting(
                        "Game folder",
                        Some("The game's repo. Skills live in its .hangar/skills."),
                        folder_row(workspace.folder.as_ref(), FolderFor::Game, "Not set", cx).max_w(px(420.)),
                    )
                    .into_any_element()]))),
                )
                .child(
                    div()
                        .mt(px(40.))
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .child(
                            meta("Deleting the game takes its places, rules, skills and agents out of Hangar. Nothing changes on Roblox.")
                                .flex_1(),
                        )
                        .child(delete),
                ),
        ),
    )
}

/// A segmented control for a settings choice; picking an option saves it through `set`, and the
/// thumb slides to it.
fn choice<T: Choice>(
    view: &Hangar,
    id: &'static str,
    current: T,
    set: fn(&mut Settings, T),
    cx: &mut Context<Hangar>,
) -> impl IntoElement {
    let on = T::ALL.iter().position(|option| *option == current);
    let items = T::ALL.iter().enumerate().map(|(index, &option)| {
        segment(eid(id, index), option.label(), on == Some(index)).on_click(cx.listener(move |this, _, _, cx| {
            this.slide_from(id, on);
            this.update_settings(|s| set(s, option), cx)
        }))
    });
    segmented(id, items, on, view.slid(id))
}

/// A switch for an on/off setting; clicking it saves the flipped value through `set`.
fn toggle(
    view: &Hangar,
    id: &'static str,
    on: bool,
    set: fn(&mut Settings, bool),
    cx: &mut Context<Hangar>,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.flipped = Some(id);
            this.update_settings(|s| set(s, !on), cx)
        }))
        .child(switch(on, (view.flipped == Some(id)).then(|| eid("switch-slide", on as usize))))
}

/// The lines that add Hangar's MCP server to Claude Code and Codex, each with a Copy button.
fn connect(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let server = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("HangarMCP.exe")))
        .map_or("HangarMCP.exe".to_string(), |path| path.display().to_string());
    // The whole line wraps, so a long install path is never cut off.
    let rows = [("Claude Code", "claude"), ("Codex", "codex")].map(|(client, cli)| {
        let line = format!("{cli} mcp add hangar -- \"{server}\"");
        // The copy icon swaps to a check for the line just copied.
        let lead = match view.copied.filter(|(copied, _)| *copied == client) {
            Some((_, seq)) => icon("check", 14., c().green)
                .with_animation(eid("copied", seq), ease(160), |el, t| el.opacity(t))
                .into_any_element(),
            None => icon("copy", 14., c().muted).into_any_element(),
        };
        card_row()
            .child(div().w(px(96.)).flex_shrink_0().font_weight(FontWeight::MEDIUM).child(client))
            .child(mono(line.clone()).flex_1().min_w_0().text_color(rgb(c().muted)))
            .child(pill_with(eid("copy-setup", cli.len()), "Copy", Pill::Outline, Some(lead)).on_click(cx.listener(
                move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
                    this.copy_seq += 1;
                    this.copied = Some((client, this.copy_seq));
                    this.toast(format!("{client} setup copied"), cx);
                },
            )))
            .into_any_element()
    });
    card(rows)
}

/// The Studio bridge card: what is installed against what this Hangar carries, Install or Update,
/// and how the last one went.
fn bridge(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let b = &view.bridge;
    let state = match b.version.filter(|_| b.installed) {
        _ if !b.installed => "Not installed. Studio cannot reach Hangar without it.".to_string(),
        None => format!("Installed, version unknown. This Hangar carries version {}.", b.bundled),
        Some(version) if version == b.bundled => format!("Version {version}, up to date."),
        Some(version) => format!("Version {version}. This Hangar carries version {}.", b.bundled),
    };
    let label = match () {
        _ if b.installing => "Installing",
        _ if !b.installed => "Install",
        _ if b.current() => "Reinstall",
        _ => "Update",
    };
    let button = pill("install-bridge", label, if b.current() { Pill::Outline } else { Pill::Primary }, None);
    let button = match b.installing {
        true => disabled(button),
        false => button.on_click(cx.listener(|this, _, _, cx| {
            this.bridge.installing = true;
            this.bridge.last = None;
            this.run(Command::InstallBridge);
            cx.notify();
        })),
    };
    let note = |glyph: &'static str, color: u32, text: String| {
        card_row().child(icon(glyph, 14., color)).child(muted(text).text_size(TEXT_SM)).into_any_element()
    };
    let mut rows = vec![setting("Studio plugin", Some(&state), button).into_any_element()];
    match &b.last {
        Some(Ok(done)) => rows.push(note("status-check", c().green, done.clone())),
        Some(Err(error)) => rows.push(note("status-x", c().red, error.clone())),
        None => {}
    }
    card(rows)
}

fn settings(view: &Hangar, section: Section, cx: &mut Context<Hangar>) -> AnyElement {
    let s = &view.settings;
    // The top bar names the section, so each starts at its first group.
    let mut page = column();
    match section {
        Section::Appearance => {
            let themes: Vec<AnyElement> = Theme::ALL
                .iter()
                .map(|&theme| {
                    let p = palette(theme);
                    let note = match theme {
                        Theme::Obsidian => "True black and white, with grays only between them.",
                        Theme::Graphite => "Soft neutral grays.",
                    };
                    // A tiny window in the theme's own colors: frame, panel, and a line of text.
                    let swatch = div()
                        .w(px(44.))
                        .h(px(28.))
                        .flex_shrink_0()
                        .p(px(4.))
                        .pl(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(c().border_2))
                        .bg(rgb(p.frame))
                        .child(
                            div()
                                .size_full()
                                .rounded(px(3.))
                                .border_1()
                                .border_color(rgb(p.border_2))
                                .bg(rgb(p.panel))
                                .p(px(4.))
                                .child(div().w(px(14.)).h(px(2.)).rounded_full().bg(rgb(p.title))),
                        );
                    card_row()
                        .id(eid("theme", theme as usize))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(c().card_hover)))
                        .on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.theme = theme, cx)))
                        .child(radio(s.theme == theme))
                        .child(swatch)
                        .child(div().font_weight(FontWeight::MEDIUM).child(theme.label()))
                        .child(muted(note))
                        .into_any_element()
                })
                .collect();
            page = page.child(h2("Theme").mt_0()).child(card(themes)).child(h2("Sidebar")).child(card([setting(
                "Hide finished agents",
                Some("Done and ended agents leave the sidebar. They stay in Overview and Activity."),
                toggle(view, "hide-finished", s.hide_finished, |s, on| s.hide_finished = on, cx),
            )
            .into_any_element()]));
        }
        Section::Agents => {
            page = page
                .child(h2("Connect an agent").mt_0())
                .child(connect(view, cx))
                .child(h2("Studio bridge"))
                .child(bridge(view, cx))
                .child(h2("Studio"))
                .child(card([
                    setting(
                        "Show new Studio windows",
                        Some("Each agent's Studio starts hidden unless this is on. You can show one any time."),
                        toggle(view, "show-studios", s.show_new_studios, |s, on| s.show_new_studios = on, cx),
                    )
                    .into_any_element(),
                    setting(
                        "Close an idle Studio after",
                        Some("Once no agent has used it for this long."),
                        choice(view, "idle-close", s.idle_close, |s, v| s.idle_close = v, cx),
                    )
                    .into_any_element(),
                ]))
                .child(h2("Approvals"))
                .child(card([setting(
                    "When nobody answers",
                    Some("An agent still waiting is denied after this long. One no agent waits on stays open."),
                    choice(view, "unanswered", s.unanswered, |s, v| s.unanswered = v, cx),
                )
                .into_any_element()]));
        }
        Section::Notifications => {
            let n = &s.notify;
            page = page.child(h2("Notify me when").mt_0()).child(card([
                setting(
                    "An agent asks for approval",
                    Some("Windows notifications, shown while Hangar is not in front."),
                    toggle(view, "notify-approvals", n.approvals, |s, on| s.notify.approvals = on, cx),
                )
                .into_any_element(),
                setting(
                    "An agent finishes",
                    None,
                    toggle(view, "notify-finished", n.finished, |s, on| s.notify.finished = on, cx),
                )
                .into_any_element(),
                setting(
                    "An agent fails",
                    None,
                    toggle(view, "notify-failed", n.failed, |s, on| s.notify.failed = on, cx),
                )
                .into_any_element(),
                setting(
                    "A key is about to expire",
                    None,
                    toggle(view, "notify-expiring", n.expiring, |s, on| s.notify.expiring = on, cx),
                )
                .into_any_element(),
            ]));
        }
        Section::Privacy => {
            page = page.child(h2("Data").mt_0()).child(card([
                setting(
                    "Share anonymous usage data",
                    Some("Which pages and features get used, to decide what to build. Never project names, code or keys."),
                    toggle(view, "usage-data", s.usage_data, |s, on| s.usage_data = on, cx),
                )
                .into_any_element(),
                setting(
                    "Send crash reports",
                    Some("What Hangar was doing when it crashed."),
                    toggle(view, "crash-reports", s.crash_reports, |s, on| s.crash_reports = on, cx),
                )
                .into_any_element(),
            ]));
        }
        Section::Account => {
            page = page
                .child(h2("Profile").mt_0())
                .child(card([
                    setting("Name", None, muted("Alex Rivera")).into_any_element(),
                    setting("Email", None, muted("alex@example.com")).into_any_element(),
                    setting("Plan", None, muted("Free")).into_any_element(),
                ]))
                .child(
                    div().mt(px(16.)).flex().child(
                        pill("sign-out", "Sign out", Pill::Outline, Some("sign-out"))
                            .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx))),
                    ),
                );
        }
        Section::About => {
            let data = hangar_core::data_dir().map_or("Unknown".to_string(), |dir| dir.display().to_string());
            page = page.child(h2("Hangar").mt_0()).child(card([
                setting("Version", None, muted(env!("CARGO_PKG_VERSION"))).into_any_element(),
                setting(
                    "Data folder",
                    Some("Settings, games and agent history live here."),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .min_w_0()
                        .child(mono(data).min_w_0().truncate().text_color(rgb(c().muted)))
                        .child(pill("open-data", "Open", Pill::Outline, None).on_click(|_, _, cx| {
                            if let Some(dir) = hangar_core::data_dir() {
                                let _ = std::fs::create_dir_all(&dir);
                                cx.open_with_system(&dir);
                            }
                        })),
                )
                .into_any_element(),
                setting(
                    "Demo data",
                    Some("Replaces every game, key and agent with the demo."),
                    pill("reset-demo", "Reset demo data", Pill::Danger, None)
                        .on_click(cx.listener(|this, _, window, cx| this.confirm(Confirm::ResetDemo, window, cx))),
                )
                .into_any_element(),
            ]));
        }
    }
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon(section.icon(), 16., c().muted), "Settings", Some(section.label().into())))
        .child(body("settings").child(page))
        .into_any_element()
}

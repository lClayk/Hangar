//! What the main panel shows for each page: a top bar, then the page body.

use std::collections::HashSet;
use std::collections::hash_map::{Entry, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gpui_kit::component::input::{Input, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Action, AgentId, ApprovalState, Choice, Command, Coverage, Editor, Env, EventKind, Key, RojoPluginState, Rule,
    Settings, Skill, SkillScope, SyncMode, Upload, ago, coverage, discover, instructions, pick_key, skills,
};

use crate::agent::prop_row;
use crate::appearance;
use crate::connect::{Client, Hook, Hookup};
use crate::editor::Status as EditorStatus;
use crate::forms::{Confirm, FolderFor, folder_row};
use crate::gh::GhState;
use crate::imports::{SourceState, short_source, source_repo};
use crate::ipc::ToHost;
use crate::menu::{MenuKind, menu_button, under};
use crate::overview::{link, rich};
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, Page, Section, SkillSave, eid, game_mark, skills_page};
use crate::{agent, overview};

pub fn render(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    // Keys, Settings, default rules and global skills need no game; without one, the skills are only global ones.
    let open = matches!(view.page, Page::Keys | Page::Settings(_) | Page::GlobalSkills | Page::DefaultRules)
        || matches!(view.page, Page::Skill(index) if index < view.workspace().skills.len());
    if view.account.workspaces.is_empty() && !open {
        return no_game(cx);
    }
    match view.page {
        Page::Agent(id) => match view.agent_index(id) {
            Some(index) => agent::agent(view, index, cx),
            None => overview::overview(view, now, cx),
        },
        Page::Overview => overview::overview(view, now, cx),
        Page::Inbox => overview::inbox(view, now, cx),
        Page::Activity => overview::activity(view, cx),
        Page::Places => crate::places::render(view, cx),
        Page::AllPlaces => crate::places::render_all(view, cx),
        Page::Keys => keys(view, now, cx),
        Page::Rules | Page::DefaultRules => rules(view, now, cx),
        Page::Skill(index) if index < view.workspace().skills.len() => skill(view, index, cx),
        Page::Skill(_) | Page::Skills => skills(view, SkillScope::Game, cx),
        Page::GlobalSkills => skills(view, SkillScope::Global, cx),
        Page::Instructions(file) if view.workspace().folder.is_some() => crate::instructions::render(view, file, cx),
        Page::Instructions(_) => skills(view, SkillScope::Game, cx),
        Page::Game => game(view, now, cx),
        Page::Settings(section) => settings(view, section, cx),
    }
}

/// What every game page shows until there is a game.
fn no_game(cx: &mut Context<Hangar>) -> AnyElement {
    let create = button("first-game", "Create game", Tone::Primary, Some("plus"))
        .on_click(cx.listener(|this, _, window, cx| this.open_workspace(window, cx)));
    // Someone coming from Rojo Manager brings their projects, and their games, at once.
    let rojo_manager = crate::imports::rojo_manager_config().map(|_| {
        button("first-rojo-manager", "Import from Rojo Manager", Tone::Secondary, Some("arrow-down"))
            .on_click(cx.listener(|this, _, window, cx| this.open_rojo_manager(window, cx)))
    });
    page(
        top_bar(icon("gamepad", 16., c().muted), "Add your game", None),
        body("no-game").child(column().child(empty(
            "Its name, repo folder and universe IDs. Places in the folder are found for you.",
            Some(div().id("no-game-actions").flex().gap(px(8.)).child(create).children(rojo_manager)),
        ))),
    )
}

/// The 48px bar across the panel's top, empty; `top_bar` fills it the usual way: lead and title on
/// the left, then a spacer, then the page's actions on the right.
pub fn bar() -> Div {
    row_with_gap(8.).flex_shrink_0().h(px(48.)).pl(px(20.)).pr(px(12.)).border_b_1().border_color(rgb(c().border))
}

/// The top bar's title: 14/600.
pub fn bar_title(title: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c().title))
        .child(title.into())
}

/// The top bar: a lead icon, the title, a faint note, and actions.
pub fn top_bar(lead: impl IntoElement, title: impl Into<SharedString>, note: Option<String>) -> Div {
    bar()
        .child(lead)
        .child(bar_title(title))
        .when_some(note, |d, note| d.child(div().flex_shrink_0().text_color(rgb(c().faint)).child(note)))
}

/// A breadcrumb step in the top bar that goes back up: muted, brightening on hover.
pub fn crumb(id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().muted))
        .hover(|s| s.text_color(rgb(c().title)))
        .child(label.into())
}

/// The chevron between breadcrumb steps.
pub fn crumb_sep() -> Svg {
    icon("chevron-right", 14., c().faint)
}

/// A page: its top bar over its body.
pub fn page(top: Div, body: impl IntoElement) -> AnyElement {
    column_stack().size_full().child(top).child(body).into_any_element()
}

/// The info mark beside a page's title, explaining the page on hover instead of a paragraph on it.
/// Its note is there to be read, so it shows quickly.
fn info(id: &'static str, text: &'static str) -> Stateful<Div> {
    div().id(id).p(px(4.)).rounded(px(6.)).tip(tip_note(text).quick()).child(icon("info", 14., c().faint))
}

/// A scrolling page body with a centered reading column.
pub fn body(id: &'static str) -> Stateful<Div> {
    div().id(id).flex_1().min_h_0().overflow_y_scroll().px(px(72.)).pt(px(32.)).pb(px(64.))
}

pub fn column() -> Div {
    column_stack().w_full().max_w(px(760.)).mx_auto()
}

/// The wider column of table pages, such as Keys.
fn wide_column() -> Div {
    column().max_w(px(960.))
}
/// The host's last problem, floating over the foot of every page until dismissed: it comes while the
/// user works, so it never moves what they may be about to click.
pub fn notice_banner(view: &Hangar, cx: &mut Context<Hangar>) -> Option<Div> {
    let notice = view.notice.clone()?;
    let card = div()
        .id("notice")
        .occlude()
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .max_w(px(760.))
        .min_h(px(40.))
        .pl(px(14.))
        .pr(px(8.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(c().border_2))
        .bg(rgb(c().pop))
        .child(icon("status-alert", 14., c().red))
        .child(flex_cell().py(px(8.)).text_color(rgb(c().text)).child(notice))
        .child(
            icon_button("dismiss-notice", "x", "Dismiss").on_click(cx.listener(|this, _, _, cx| this.clear_notice(cx))),
        );
    Some(div().absolute().bottom(px(16.)).left(px(16.)).right(px(16.)).flex().justify_center().child(card))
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

/// Widths of the Keys table's fixed columns; Reaches takes the rest. In a narrow window Name gives
/// way first, so Reaches keeps `KEY_REACHES` at least.
const KEY_NAME: f32 = 190.;
const KEY_REACHES: f32 = 120.;
const KEY_USED: f32 = 96.;
const KEY_EXPIRES: f32 = 104.;
const KEY_ACTIONS: f32 = 150.;

/// The account's keys as a table: credentials that reach experiences across games.
fn keys(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let header = card_row()
        .py(px(6.))
        .min_h(px(36.))
        .text_size(TEXT_SM)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().faint))
        .child(div().w(px(KEY_NAME)).min_w_0().child("Name"))
        .child(div().flex_1().min_w(px(KEY_REACHES)).child("Reaches"))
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
                button("empty-add-key", "Add key", Tone::Primary, Some("plus"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_key(None, window, cx))),
            ),
        )
    } else {
        card(rows)
    };
    let top = top_bar(icon("key", 16., c().muted), "Keys", None)
        .child(info(
            "keys-info",
            "Open Cloud keys are only credentials. One key can reach many games, and each game's Rules decide what agents may do with it. Agents never see a key.",
        ))
        .child(div().flex_1())
        .child(
            button("add-key", "Add key", Tone::Secondary, Some("plus"))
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

/// A key's row: its name, owner and what it can do, what it reaches (this game first), when it was
/// last used and when it expires, then Rotate (once it expires soon), Re-check, Edit and Remove.
/// Experiences it reaches that are no game yet each get an add link. Right-click opens the same
/// actions as a menu.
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
        div().id(eid("rechecking-key", index)).p(px(5.)).tip(tip("Checking with Roblox")).child(icon(
            "status-queued",
            14.,
            c().faint,
        ))
    } else {
        icon_button(eid("recheck-key", index), "refresh", "Re-check with Roblox")
            .on_click(cx.listener(move |this, _, _, cx| this.recheck_key(index, cx)))
    };
    let actions = centered_row()
        .w(px(KEY_ACTIONS))
        .flex_shrink_0()
        .justify_end()
        .gap(px(2.))
        .when(expiring, |d| {
            d.child(
                button_sm(eid("rotate-key", index), "Rotate", Tone::Secondary)
                    .mr(px(4.))
                    .tip(tip("Paste a new secret for this key"))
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
    let line = row_with_gap(10.)
        .child(
            row_with_gap(10.)
                .w(px(KEY_NAME))
                .min_w_0()
                .child(icon("key", 14., c().muted))
                .child(row_title(key.name.clone()).min_w_0().truncate()),
        )
        .child(div().flex_1().min_w(px(KEY_REACHES)).child(reach_text(view, key)))
        .child(time(used).w(px(KEY_USED)).flex().justify_end())
        .child(
            div().w(px(KEY_EXPIRES)).flex_shrink_0().flex().justify_end().text_color(rgb(expiry_color)).child(expires),
        )
        .child(actions);
    column_with_gap(6.)
        .id(eid("key-row", index))
        .px(px(16.))
        .py(px(12.))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.open_menu(MenuKind::Key(index), e.position, Anchor::TopLeft, cx)
            }),
        )
        .child(line)
        .child(
            div()
                .pl(px(24.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(time(key.owner.clone()))
                .child(capabilities(index, key)),
        )
        .children(unclaimed(view, index, key, cx))
        .into_any_element()
}

/// How many experiences that are no game yet a key row offers to add.
const UNCLAIMED_SHOWN: usize = 4;

/// The experiences `key` reaches that are none of the account's games, each a link. While the
/// current game lacks a live or test experience, it links the experience there (a new user's
/// game usually has none yet); otherwise it adds a game with it as the live experience. None when
/// there are none.
fn unclaimed(view: &Hangar, index: usize, key: &Key, cx: &mut Context<Hangar>) -> Option<Div> {
    let ids: Vec<u64> = key.unclaimed(&view.account).collect();
    if ids.is_empty() {
        return None;
    }
    let game = (!view.account.workspaces.is_empty()).then(|| view.workspace());
    let free = game.and_then(|g| {
        let env = Env::ALL.into_iter().find(|e| g.experience(*e).is_none())?;
        Some((g.id, g.name.clone(), env))
    });
    let links = ids.iter().take(UNCLAIMED_SHOWN).enumerate().map(|(n, &universe)| {
        let name = key.experience_names.get(&universe).cloned().unwrap_or_else(|| format!("Experience {universe}"));
        let id = eid("add-unclaimed", index * 100 + n);
        match free.clone() {
            Some((game, game_name, env)) => {
                let env_name = env.label().to_lowercase();
                link(id, format!("+ {name} as {game_name} {env_name}"))
                    .text_size(TEXT_SM)
                    .tip(tip(format!("Link universe {universe} as {game_name}'s {env_name} experience")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(g) = this.account.workspaces.iter().find(|g| g.id == game) else { return };
                        let keep = |e: Env| g.experience(e).map(|x| x.universe_id);
                        let (live, test) = match env {
                            Env::Live => (Some(universe), keep(Env::Test)),
                            Env::Test => (keep(Env::Live), Some(universe)),
                        };
                        let (name, folder) = (g.name.clone(), g.folder.clone());
                        this.run(Command::SaveWorkspace { workspace: Some(game), name, live, test, folder });
                        this.toast(format!("Linked to {game_name}"), cx);
                    }))
            }
            None => link(id, format!("+ {name}"))
                .text_size(TEXT_SM)
                .tip(tip(format!("Add a game with universe {universe} as its live experience")))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run(Command::SaveWorkspace {
                        workspace: None,
                        name: name.clone(),
                        live: Some(universe),
                        test: None,
                        folder: None,
                    });
                    this.toast(format!("Added {name} as a game"), cx);
                })),
        }
    });
    let more = ids.len().saturating_sub(UNCLAIMED_SHOWN);
    Some(
        div()
            .pl(px(24.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(time(format!("Reaches {} not in Hangar", plural(ids.len(), "experience"))))
            .children(links)
            .when(more > 0, |d| d.child(time(format!("{more} more")))),
    )
}

/// "1 experience", "3 experiences".
fn plural(count: usize, noun: &str) -> String {
    if count == 1 { format!("1 {noun}") } else { format!("{count} {noun}s") }
}

/// The experiences a key reaches, by game, this game's first and brighter: "MyGame live, Obby live".
fn reach_text(view: &Hangar, key: &Key) -> AnyElement {
    let mut order: Vec<usize> = (0..view.account.workspaces.len()).collect();
    order.sort_by_key(|&index| index != view.current);
    let mut parts: Vec<(String, bool)> = Vec::new();
    for index in order {
        let workspace = &view.account.workspaces[index];
        for experience in workspace.experiences.iter().filter(|e| key.reaches(e.universe_id)) {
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
        .tip(tip(raw.join("\n")))
        .into_any_element()
}

/// Width of a rule cell: the Allow, Ask, Deny track and the key under it.
const RULE_CELL: f32 = 200.;

/// The game's rules, or the default ones every game follows: what agents may do to its live and
/// test experience. An Allow on live shows in orange. Under each of a game's rules is the key
/// Hangar uses for it (`rule_key`), and beside that a way back to the default for one of its own.
fn rules(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let game = view.ruled().map(|_| view.workspace());
    let defaults = &view.account.rules;
    let header = card_row()
        .py(px(8.))
        .min_h(px(48.))
        .text_size(TEXT_SM)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().faint))
        .child(div().flex_1().child("Action"))
        .children(Env::ALL.map(|env| {
            let label = div().text_color(rgb(c().muted)).child(env.label());
            let head = column_stack().w(px(RULE_CELL)).items_center().child(label);
            let Some(workspace) = game else { return head };
            // The experience's name from Roblox when a key check gave one, else its universe ID.
            let universe = workspace.experience(env).map(|e| {
                let named = view.account.keys.iter().find_map(|k| k.experience_names.get(&e.universe_id));
                match named {
                    Some(name) => div().child(name.clone()),
                    None => mono(e.universe_id.to_string()),
                }
            });
            let set = match env {
                Env::Live => "set-live-universe",
                Env::Test => "set-test-universe",
            };
            let universe = universe.unwrap_or_else(|| {
                let link = link(set, "Not set").on_click(cx.listener(|this, _, _, cx| this.go(Page::Game, cx)));
                div().child(link.tip(tip("Set it on the Game page")))
            });
            head.child(
                universe
                    .max_w(px(RULE_CELL - 16.))
                    .truncate()
                    .text_size(px(11.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(rgb(c().faint)),
            )
        }));
    let mut rows = vec![header.into_any_element()];
    for (action_index, action) in Action::ALL.into_iter().enumerate() {
        let mut row = card_row().py(px(6.)).min_h(px(56.)).child(row_title(action.label()).flex_1());
        for (env_index, env) in Env::ALL.into_iter().enumerate() {
            let default = defaults.get(env, action);
            let rule_now = game.map_or(default, |w| w.rule(defaults, env, action));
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
                        this.set_rule(env, action, Some(rule), cx)
                    }))
            });
            let track = segmented(key.clone(), items, current, view.slid(&key));
            let used = game.and_then(|w| w.experience(env)).map(|e| {
                let id = eid("rule-key", action_index * 10 + env_index);
                rule_key(&view.account.keys, e.universe_id, action, rule_now, now, id)
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Keys, cx)))
            });
            let own = game.is_some_and(|w| w.rules.get(env, action).is_some()).then(|| {
                let hint = format!("This game's own rule. The default is {}.", default.label());
                link(eid("rule-default", action_index * 10 + env_index), "Use default")
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .tip(tip(hint))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.slide_from(key.clone(), current);
                        this.set_rule(env, action, None, cx)
                    }))
            });
            let under =
                row_with_gap(8.).max_w(px(RULE_CELL - 16.)).children(used.map(|used| used.min_w_0())).children(own);
            row = row.child(column_stack().w(px(RULE_CELL)).items_center().gap(px(3.)).child(track).child(under));
        }
        rows.push(row.into_any_element());
    }
    let (title, about) = match game {
        Some(_) => (
            "Rules",
            "What agents may do to this game. Ask puts an approval in your Inbox; you can allow once or for the session. \
             A rule you set here is this game's own; the rest follow the default rules.",
        ),
        None => (
            "Default rules",
            "What agents may do to every game, new ones too. A game's Rules page can set its own instead.",
        ),
    };
    let top = top_bar(icon("shield", 16., c().muted), title, None)
        .child(info("rules-info", about))
        .child(div().flex_1())
        .child(
            menu_button(button("rule-presets", "Presets", Tone::Secondary, None), "rule-presets")
                .pr(px(8.))
                .child(icon("chevron-down", 14., c().muted))
                .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                    let at = under("rule-presets", Anchor::TopRight, e.position());
                    this.open_menu(MenuKind::RulePresets, at, Anchor::TopRight, cx)
                })),
        );
    let Some(workspace) = game else {
        // The games a change here does not wholly reach.
        let own = view.account.workspaces.iter().enumerate().filter(|(_, w)| w.rules.count() > 0);
        let own = own.map(|(index, w)| {
            link(eid("own-rules", index), format!("{} sets {} of its own", w.name, plural(w.rules.count(), "rule")))
                .text_size(TEXT_SM)
                .on_click(cx.listener(move |this, _, _, cx| this.open_in(index, Page::Rules, cx)))
        });
        let own = div().flex().flex_wrap().gap_x(px(12.)).pt(px(10.)).px(px(4.)).children(own);
        return page(top, body("rules").child(column().child(card(rows)).child(own)));
    };
    let to_defaults = div().flex().pt(px(10.)).px(px(4.)).child(
        link("to-default-rules", "Default rules, shared by every game")
            .text_size(TEXT_SM)
            .on_click(cx.listener(|this, _, _, cx| this.go(Page::DefaultRules, cx))),
    );
    // Rules gate Open Cloud only. In a live place's own Studio, Luau and playtests use Studio's API
    // access instead, so while one is not Protected, say so with a way to its switch.
    let open: Vec<_> = (workspace.places.iter().enumerate())
        .filter(|(_, p)| !p.protected && workspace.published_env(p) == Some(Env::Live))
        .collect();
    let reach = match open.is_empty() {
        true => None,
        false => {
            let names: Vec<&str> = open.iter().map(|(_, p)| p.name.as_str()).collect();
            let text = format!(
                "Rules cover Open Cloud. In the Studio of {}, agents' Luau and playtests use Studio's own API \
                 access, such as live DataStore writes.",
                names.join(", ")
            );
            // Protected is a switch in a Hangar place's menu, opened where its link is clicked.
            let links = open.iter().filter(|(_, p)| p.mode == SyncMode::Hangar).map(|&(index, place)| {
                let open_menu = move |this: &mut Hangar, e: &ClickEvent, _: &mut Window, cx: &mut Context<Hangar>| {
                    this.open_menu(MenuKind::Place(index), e.position(), Anchor::TopLeft, cx)
                };
                link(eid("rules-protect", index), format!("Protect {}", place.name))
                    .text_size(TEXT_SM)
                    .on_click(cx.listener(open_menu))
            });
            let text = meta(text).min_w_0();
            Some(div().flex().flex_wrap().gap_x(px(12.)).pt(px(10.)).px(px(4.)).child(text).children(links))
        }
    };
    page(top, body("rules").child(column().child(card(rows)).child(to_defaults).children(reach)))
}

/// The key Hangar uses for `action` in the universe, under its rule: its name, "+N" when other
/// keys reach the experience too, and on hover every key that reaches it, with its owner and
/// whether it can do the action. A gap (no key, or none with the scope) shows in orange unless
/// the rule denies the action anyway.
fn rule_key(keys: &[Key], universe: u64, action: Action, rule: Rule, now: SystemTime, id: ElementId) -> Stateful<Div> {
    let used = coverage(keys, universe, action, now);
    let reaching: Vec<&Key> = keys.iter().filter(|k| k.reaches(universe)).collect();
    let others = reaching.len().saturating_sub(usize::from(used.key().is_some()));
    let label = match used {
        Coverage::Covered(key) | Coverage::Unknown(key) => match others {
            0 => key.name.clone(),
            n => format!("{} +{n}", key.name),
        },
        Coverage::Lacking(_) => "No key has the scope".into(),
        Coverage::NoKey => "No key".into(),
    };
    let mut lines = vec![match used {
        Coverage::Covered(key) => format!("Hangar uses {} for {}.", key.name, action.label()),
        Coverage::Unknown(key) => format!("Hangar uses {}; its scopes are unknown, so Roblox decides.", key.name),
        Coverage::Lacking(_) | Coverage::NoKey => format!("No key here can {}.", action.label().to_lowercase()),
    }];
    for key in reaching {
        let can = match key.can(action, universe) {
            _ if key.expired(now) => "expired",
            Some(true) => "can",
            Some(false) => "lacks the scope",
            None => "scopes unknown",
        };
        lines.push(format!("{} ({}): {can}", key.name, key.owner));
    }
    let color = if used.gap() && rule != Rule::Deny { c().orange } else { c().faint };
    div()
        .id(id)
        .max_w(px(RULE_CELL - 16.))
        .truncate()
        .cursor_pointer()
        .text_size(px(11.))
        .text_color(rgb(color))
        .hover(|s| s.text_color(rgb(c().muted)))
        .tip(tip(lines.join("\n")))
        .child(label)
}

/// A Skills page: the game's own skills (`SkillScope::Game`), with a link to the global ones, or
/// the user's global skills, which need no game. Each lists its skills with Add skill and From
/// GitHub, Check for updates for linked ones, and what Claude Code and Codex keep for that scope.
fn skills(view: &Hangar, scope: SkillScope, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let (title, heading, about, place, none) = match scope {
        SkillScope::Game => (
            "Skills",
            "This game",
            "Agents read AGENTS.md or CLAUDE.md, at the repo's root, whenever they work in it. Each skill is a folder \
             with a SKILL.md; Hangar hands this game's, in its repo's .agents/skills, to its agents.",
            ".agents/skills",
            "No skills for this game yet.",
        ),
        SkillScope::Global => (
            "Global skills",
            "Global",
            "Each skill is a folder with a SKILL.md. Global ones, in ~/.agents/skills, are shared by every game, and \
             agents read them by themselves.",
            "~/.agents/skills",
            "No global skills yet.",
        ),
    };
    let top = top_bar(icon("book", 16., c().muted), title, None).child(info("skills-info", about));
    let linked = workspace.skills.iter().any(|s| s.scope == scope && s.source.is_some());
    let top = top.child(div().flex_1()).when(linked, |top| {
        top.child(match view.checking {
            true => button("check-skills", "Checking", Tone::Off, Some("refresh")),
            false => button("check-skills", "Check for updates", Tone::Ghost, Some("refresh"))
                .on_click(cx.listener(|this, _, _, cx| this.check_skills(true, cx))),
        })
    });
    let rows: Vec<AnyElement> = (workspace.skills.iter().enumerate())
        .filter(|(_, skill)| skill.scope == scope)
        .map(|(index, skill)| skill_row(view, index, skill, cx))
        .collect();
    let open = scope == SkillScope::Global || workspace.folder.is_some();
    let actions = div()
        .flex()
        .gap(px(6.))
        .child(
            button_sm("github-skills", "From GitHub", Tone::Ghost)
                .on_click(cx.listener(move |this, _, window, cx| this.open_github(scope, window, cx))),
        )
        .child(button_sm("add-skill", "Add skill", Tone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
            let skills = &mut this.workspace_mut().skills;
            skills.push(Skill { scope, ..Skill::default() });
            let index = skills.len() - 1;
            this.go(Page::Skill(index), cx);
        })));
    let head = row_with_gap(10.)
        .mb(px(12.))
        .child(h2_count(heading, rows.len()).my_0())
        .child(mono(place).text_color(rgb(c().faint)))
        .child(div().flex_1())
        .when(open, |head| head.child(actions));
    let content = match (open, rows.is_empty()) {
        (false, _) => {
            let set = button("skills-game", "Set game folder", Tone::Secondary, Some("folder"))
                .on_click(cx.listener(|this, _, _, cx| this.go(Page::Game, cx)));
            empty("Set the game folder to keep skills in its repo.", Some(set))
        }
        (true, true) => empty(none, None),
        (true, false) => list_card(rows),
    };
    let mut list = column();
    if scope == SkillScope::Game && workspace.folder.is_some() {
        list = list
            .child(h2("Instructions").mt_0())
            .child(list_card(crate::instructions::rows(view, cx)))
            .child(div().h(px(32.)));
    }
    list = list.child(head).child(content);
    if scope == SkillScope::Game {
        let global = workspace.skills.iter().filter(|s| s.scope == SkillScope::Global).count();
        let label = match global {
            1 => "1 global skill, shared by every game".to_string(),
            n => format!("{n} global skills, shared by every game"),
        };
        list = list.child(
            div().flex().mt(px(12.)).child(
                link("to-global-skills", label)
                    .text_color(rgb(c().muted))
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::GlobalSkills, cx))),
            ),
        );
    }
    let found: Vec<AnyElement> = (view.found.iter().enumerate())
        .filter(|(_, found)| found.skill.scope == scope)
        .map(|(index, found)| {
            list_row(eid("found-skill", index))
                .child(icon("book", 14., c().faint))
                .child(row_title(found.skill.name.clone()).min_w_0().truncate())
                .child(meta(found.skill.summary.clone()).flex_1().min_w_0().truncate())
                .child(meta(found.tool).text_color(rgb(c().faint)).flex_shrink_0())
                .child(
                    button_sm(eid("add-found", index), "Add", Tone::Secondary)
                        .on_click(cx.listener(move |this, _, _, cx| this.add_found(index, cx))),
                )
                .into_any_element()
        })
        .collect();
    if !found.is_empty() {
        let head = row_with_gap(10.)
            .mt(px(32.))
            .mb(px(12.))
            .child(h2_count("Found on this computer", found.len()).my_0())
            .child(meta("Adding copies a skill in; the original stays").text_color(rgb(c().faint)));
        list = list.child(head).child(list_card(found));
    }
    page(top, body("skills").child(list))
}

/// One of the game's or the user's skills on the Skills page.
fn skill_row(view: &Hangar, index: usize, skill: &Skill, cx: &mut Context<Hangar>) -> AnyElement {
    let state = view.source_state(skill);
    let update = matches!(state, Some(SourceState::Available { .. }));
    link_row(eid("skill", index))
        .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Skill(index), cx)))
        .child(icon("book", 14., c().muted))
        .child(row_title(skill_name(skill)).min_w_0().truncate())
        .child(meta(skill.summary.clone()).flex_1().min_w_0().truncate())
        .when(update, |row| row.child(meta("Update available").text_color(rgb(c().yellow))))
        .when(state.is_some(), |row| {
            row.child(div().id(eid("skill-linked", index)).tip(tip("Linked to GitHub")).child(icon(
                "link",
                14.,
                c().faint,
            )))
        })
        .into_any_element()
}

/// A skill's SKILL.md as the page shows it: from the game folder, or from `~` for the user's own.
fn shown_path(folder: Option<&std::path::Path>, path: &std::path::Path) -> String {
    if let Some(rest) = folder.and_then(|folder| path.strip_prefix(folder).ok()) {
        return rest.display().to_string();
    }
    let home = skills::global_dir().and_then(|dir| Some(dir.parent()?.parent()?.to_path_buf()));
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => std::path::Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// Skills and instruction files share the same reading and editing layout.
pub fn document_bar(
    list: Page,
    title: impl Into<SharedString>,
    open: impl IntoElement,
    cx: &mut Context<Hangar>,
) -> Div {
    let crumb_label = if list == Page::GlobalSkills { "Global skills" } else { "Skills" };
    bar()
        .child(icon("book", 16., c().muted))
        .child(crumb("crumb-skills", crumb_label).on_click(cx.listener(move |this, _, _, cx| this.go(list, cx))))
        .child(crumb_sep())
        .child(bar_title(title))
        .child(div().flex_1())
        .child(open)
}

pub fn document_panel() -> Div {
    column_stack()
        .w(px(300.))
        .flex_shrink_0()
        .h_full()
        .border_l_1()
        .border_color(rgb(c().border))
        .pl(px(24.))
        .pr(px(16.))
        .pt(px(24.))
        .pb(px(16.))
}

pub fn document_header() -> Div {
    flex_cell().h_full().flex().flex_col().pr(px(48.)).pt(px(28.)).pb(px(24.))
}

pub fn document_page(top: Div, header: Div, body: &Entity<TextareaState>, panel: Div) -> AnyElement {
    let doc = header.child(div().h(px(1.)).my(px(16.)).bg(rgb(c().divider))).child(
        div().flex_1().min_h_0().mx(px(-10.)).child(
            Textarea::new(body)
                .appearance(false)
                .h(relative(1.))
                .text_size(px(14.))
                .line_height(px(24.))
                .text_color(rgb(c().text)),
        ),
    );
    page(
        top,
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .justify_center()
            .pl(px(48.))
            .child(div().flex().w_full().max_w(px(720. + 48. + 300.)).h_full().child(doc).child(panel)),
    )
}

/// One skill as a document beside its properties, like the agent page: the name as its title, the
/// summary under it, and the instructions filling the page, every edit saved as it is typed. The
/// panel says where it came from, its file and who has it.
fn skill(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let skill = &workspace.skills[index];
    // The crumb goes back to the list the skill sits on.
    let list = skills_page(skill.scope);
    let open = |kind| button("open-skill", "Open file", kind, Some("file"));
    let open = match skills::path(workspace.folder.as_deref(), skill) {
        Some(path) => open(Tone::Secondary).on_click(move |_, _, cx| cx.open_with_system(&path)),
        None => open(Tone::Off).tip(tip("The file is written once the skill has a name")),
    };
    let top = document_bar(list, skill_name(skill), open, cx);
    let Some(editor) = &view.skill_editor else {
        return page(top, div());
    };
    let doc = document_header()
        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child(
            Input::new(&editor.name).appearance(false).px_0().py_0().h(px(36.)).text_size(px(24.)).line_height(px(32.)),
        ))
        .child(
            div().text_color(rgb(c().muted)).child(
                Input::new(&editor.summary)
                    .appearance(false)
                    .px_0()
                    .py_0()
                    .h(px(26.))
                    .text_size(px(14.))
                    .line_height(px(22.)),
            ),
        );
    document_page(top, doc, &editor.body, skill_panel(view, index, cx))
}

/// The skill page's properties: its GitHub source and update state, its file, size,
/// who has it, whether it is saved, and Delete at the bottom.
fn skill_panel(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> Div {
    let workspace = view.workspace();
    let skill = &workspace.skills[index];
    let path = match skills::path(workspace.folder.as_deref(), skill) {
        Some(path) => link("skill-file", shown_path(workspace.folder.as_deref(), &path))
            .flex_shrink(1.)
            .min_w_0()
            .font_family(MONO)
            .text_size(TEXT_SM)
            .font_weight(FontWeight::NORMAL)
            .text_color(rgb(c().text))
            .truncate()
            .tip(tip("Open the file"))
            .on_click(move |_, _, cx| cx.open_with_system(&path))
            .into_any_element(),
        None => meta("Written once it has a name").text_color(rgb(c().faint)).into_any_element(),
    };
    // Roughly what it costs an agent to read: four characters a token.
    let tokens = (skill.name.len() + skill.summary.len() + skill.body.len()).div_ceil(4);
    let users: Vec<(AgentId, String)> = workspace
        .agents
        .iter()
        .filter(|agent| agent.skills.contains(&skill.name))
        .map(|a| (a.id, a.title.clone()))
        .collect();
    let last = users.len().saturating_sub(1);
    let unused = match skill.scope {
        SkillScope::Game => "No agent yet",
        SkillScope::Global => "Agents read it by themselves",
    };
    let users = div()
        .flex()
        .flex_wrap()
        .gap_x(px(5.))
        .when(users.is_empty(), |d| d.child(meta(unused).text_color(rgb(c().faint))))
        .children(users.into_iter().enumerate().map(|(n, (agent, title))| {
            link(eid("skill-user", agent.0 as usize), if n < last { format!("{title},") } else { title })
                .flex_shrink(1.)
                .min_w_0()
                .truncate()
                .text_color(rgb(c().text))
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(agent), cx)))
        }));
    let saved = save_state(view, skill.file.is_empty());

    let props = column_stack()
        .children(
            source_props(view, skill, index, cx)
                .map(|source| source.child(div().h(px(1.)).my(px(10.)).bg(rgb(c().divider)))),
        )
        .child(prop_row("File", path))
        .child(prop_row(
            "Size",
            meta(format!("~{tokens} tokens")).text_color(rgb(c().text)).font_weight(FontWeight::NORMAL),
        ))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .py(px(6.))
                .child(meta("Used by").w(px(72.)).flex_shrink_0().mt(px(1.)))
                .child(flex_cell().font_weight(FontWeight::MEDIUM).child(users)),
        )
        .child(prop_row("Changes", saved));
    document_panel().child(props).child(div().flex_1()).child(
        div().flex().mt(px(12.)).pt(px(16.)).border_t_1().border_color(rgb(c().divider)).child(
            button("delete-skill", "Delete skill", Tone::Danger, Some("trash")).on_click(
                cx.listener(move |this, _, window, cx| this.confirm(Confirm::DeleteSkill(index), window, cx)),
            ),
        ),
    )
}

/// Where writing the open skill's or instruction file's edits stands, for its panel's Changes row;
/// `unwritten` before its file is first written.
pub fn save_state(view: &Hangar, unwritten: bool) -> AnyElement {
    match view.skill_save.as_ref() {
        Some((SkillSave::Pending, seq)) => fade(meta("Saving").text_color(rgb(c().faint)), *seq),
        Some((SkillSave::Saved, seq)) => fade(meta("Saved").text_color(rgb(c().muted)), *seq),
        // Cut to the panel's width, so the whole error is on hover.
        Some((SkillSave::Failed(error), seq)) => {
            let text = format!("Not saved: {error}");
            let line = div().id("skill-save-error").min_w_0().truncate().text_size(TEXT_SM).text_color(rgb(c().red));
            fade(div().min_w_0().child(line.tip(tip(text.clone())).child(text)), *seq)
        }
        None if unwritten => meta("Not yet").text_color(rgb(c().faint)).into_any_element(),
        None => meta("Saved").text_color(rgb(c().muted)).into_any_element(),
    }
}

/// `el` fading in once under `seq`.
fn fade(el: Div, seq: usize) -> AnyElement {
    el.with_animation(eid("skill-save", seq), ease(140), |el, t| el.opacity(t)).into_any_element()
}

/// The panel's source rows for a skill linked to GitHub: where it came from, and whether GitHub
/// has a newer version, with Review, Check now and Unlink. None for a skill written here.
fn source_props(view: &Hangar, skill: &Skill, index: usize, cx: &mut Context<Hangar>) -> Option<Div> {
    let source = skill.source.as_ref()?;
    let state = view.source_state(skill)?;
    let url = source.url.clone();
    let from = link("skill-source", source_repo(&source.url))
        .flex_shrink(1.)
        .min_w_0()
        .text_color(rgb(c().text))
        .truncate()
        .tip(tip(short_source(&source.url)))
        .on_click(move |_, _, cx| cx.open_url(&url));
    let quiet = |text: String, color: u32| meta(text).text_color(rgb(color)).font_weight(FontWeight::NORMAL);
    let status = match &state {
        SourceState::Unchecked => quiet("Not checked yet".into(), c().faint).into_any_element(),
        SourceState::Checking => quiet("Checking".into(), c().faint).into_any_element(),
        SourceState::Current => quiet("Up to date".into(), c().muted).into_any_element(),
        SourceState::Available { .. } => div()
            .flex()
            .flex_1()
            .items_center()
            .gap(px(8.))
            .child(quiet("Update available".into(), c().yellow).flex_1())
            .child(
                button_sm("review-update", "Review", Tone::Secondary)
                    .on_click(cx.listener(move |this, _, window, cx| this.open_skill_update(index, window, cx))),
            )
            .into_any_element(),
        SourceState::Failed(error) => div()
            .id("source-error")
            .min_w_0()
            .truncate()
            .text_size(TEXT_SM)
            .text_color(rgb(c().red))
            .tip(tip(error.clone()))
            .child(error.clone())
            .into_any_element(),
    };
    let edited = skills::edited_since_sync(skill)
        .then(|| div().pl(px(80.)).pb(px(4.)).child(quiet("Edited here since the last sync".into(), c().faint)));
    let actions = div()
        .flex()
        .gap(px(6.))
        .pl(px(80.))
        .pt(px(4.))
        .child(match view.checking {
            true => button_sm("check-skill", "Checking", Tone::Off),
            false => button_sm("check-skill", "Check now", Tone::Secondary)
                .on_click(cx.listener(|this, _, _, cx| this.check_skills(true, cx))),
        })
        .child(
            button_sm("unlink-skill", "Unlink", Tone::Ghost)
                .tip(tip("Stop tracking GitHub; the skill stays as it is"))
                .on_click(cx.listener(move |this, _, _, cx| this.unlink_source(index, cx))),
        );
    Some(
        column_stack()
            .child(div().h(px(1.)).my(px(10.)).bg(rgb(c().divider)))
            .child(prop_row("Source", from))
            .child(prop_row("Updates", status))
            .children(edited)
            .child(actions),
    )
}

/// The game: its live and test experiences with the key that reaches each, its folder, and a way
/// to delete it. In Workspaces mode also its setup checklist and its workspace, which Overview
/// leaves to each game.
fn game(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let current = view.current;
    let fields = view.game_fields.as_ref();
    let universe = |env: Env, hint: &'static str| {
        let state = fields.map(|f| if env == Env::Live { &f.live } else { &f.test });
        let id = state.map(|state| div().w(px(170.)).child(field(state).font_family(MONO)));
        let key = workspace.experience(env).map(|experience| {
            match pick_key(&view.account.keys, experience.universe_id, now) {
                Some(key) => div()
                    .id(eid("game-key", usize::from(env == Env::Test)))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_color(rgb(c().text))
                    .hover(|s| s.text_color(rgb(c().title)))
                    .tip(tip("The key Hangar uses here. Click to open Keys."))
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Keys, cx)))
                    .child(icon("key", 14., c().muted))
                    .child(key.name.clone())
                    .into_any_element(),
                None => div().text_color(rgb(c().red)).child("No key reaches it").into_any_element(),
            }
        });
        // What is wrong with the ID just typed takes the key's place until the next save.
        let problem = fields.and_then(|f| f.problem.clone()).filter(|(at, _)| *at == env);
        let problem = problem.map(|(_, text)| div().text_size(TEXT_SM).text_color(rgb(c().red)).child(text));
        let key = problem.map(IntoElement::into_any_element).or(key);
        let control = row_with_gap(14.).children(key).children(id);
        setting(format!("{} universe", env.label()), Some(hint), control).into_any_element()
    };
    let rows =
        [universe(Env::Live, "The experience players use."), universe(Env::Test, "A copy agents can work on freely.")];
    let delete = button("delete-workspace", "Delete game", Tone::Danger, Some("trash"))
        .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::DeleteWorkspace(current), window, cx)));
    let grouped = view.grouped();
    let steps = overview::steps(view, now);
    let checklist = (grouped && overview::show_checklist(view, &steps)).then(|| overview::checklist(view, steps, cx));
    let group = fields.filter(|_| grouped).map(|fields| {
        let pick = menu_button(tool_button("game-group-pick", "chevron-down"), "game-group-pick")
            .tip(tip("Pick a workspace"))
            .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                let at = under("game-group-pick", Anchor::TopRight, e.position());
                this.open_menu(MenuKind::GameGroup, at, Anchor::TopRight, cx);
            }));
        let control = row_with_gap(4.).child(div().w(px(200.)).child(field(&fields.group)));
        setting("Workspace", Some("Its games show together. Type a name to start a new one."), control.child(pick))
            .into_any_element()
    });
    let top = top_bar(icon("gamepad", 16., c().muted), "Game", None);
    // The name is the heading, and a field: click it to rename the game.
    let name = match fields {
        // A well under it on hover says it can be edited; the margin keeps the text where a plain
        // heading would sit.
        Some(fields) => div()
            .id("game-name")
            .mx(px(-8.))
            .px(px(8.))
            .rounded(px(6.))
            .hover(|s| s.bg(rgba(c().well)))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(c().title))
            .child(
                Input::new(&fields.name)
                    .appearance(false)
                    .px_0()
                    .py_0()
                    .h(px(32.))
                    .text_size(px(24.))
                    .line_height(px(32.)),
            )
            .into_any_element(),
        None => h1(workspace.name.clone()).into_any_element(),
    };
    page(
        top,
        body("game").child(
            column()
                .children(checklist.map(|list| list.mb(px(32.))))
                .child(name)
                .child(
                    div().mt(px(20.)).child(card(rows.into_iter().chain([
                        setting(
                            "Game folder",
                            Some("The game's repo. Its skills live in its .agents/skills."),
                            folder_row(workspace.folder.as_ref(), FolderFor::Game, "Not set", cx)
                                .max_w(px(480.))
                                .when(workspace.folder.is_some(), |row| {
                                    row.child(
                                        button("clear-game-folder", "Clear", Tone::Ghost, None)
                                            .h(px(32.))
                                            .tip(tip("Forget the folder; its files stay"))
                                            .on_click(cx.listener(|this, _, _, cx| this.clear_game_folder(cx))),
                                    )
                                }),
                        )
                        .into_any_element(),
                        setting("Icon", Some("Shown in place of the game's letter."), icon_row(view, cx))
                            .into_any_element(),
                    ]
                    .into_iter()
                    .chain(group)))),
                )
                .child(
                    div()
                        .mt(px(32.))
                        .px(px(16.))
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .child(
                            meta("Deleting the game takes its places, rules, skills and agents out of Hangar. Nothing changes on Roblox.")
                                .flex_1()
                                .min_w_0(),
                        )
                        .child(delete),
                ),
        ),
    )
}

/// The game's mark beside Choose picture, and Remove once it has an icon.
fn icon_row(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let workspace = view.workspace();
    let id = workspace.id;
    let choose = button_sm("game-icon", "Choose picture", Tone::Secondary)
        .on_click(cx.listener(|this, _, window, cx| this.pick_icon(window, cx)));
    let remove = workspace.icon.is_some().then(|| {
        button_sm("game-icon-remove", "Remove", Tone::Ghost)
            .on_click(cx.listener(move |this, _, _, cx| this.set_icon(id, None, cx)))
    });
    row_with_gap(10.).child(game_mark(&workspace.name, workspace.icon.as_deref(), 28.)).child(choose).children(remove)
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
            this.flipped = Some(id.into());
            this.update_settings(|s| set(s, !on), cx)
        }))
        .child(switch(on, (view.flipped.as_deref() == Some(id)).then(|| eid("switch-slide", on as usize))))
}

/// A setting's state beside its control, set apart from its description: a status icon and a
/// line of small text. `glyph` None draws the text alone.
fn status_line(glyph: Option<(&'static str, u32)>, text: impl Into<SharedString>) -> Div {
    row_with_gap(6.).min_w_0().children(glyph.map(|(name, color)| icon(name, 14., color))).child(meta(text).truncate())
}

/// Connect an agent: per client, whether Hangar MCP is in its config and pointing at this Hangar,
/// with Add, Update or Remove, which run the client's own CLI (or edit its config when only its
/// editor extension is installed), and a copy of the add line.
pub fn connect(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let server = crate::connect::server();
    // Any other MCP client (Cursor, Claude Desktop, VS Code) takes the server as JSON.
    let json = serde_json::json!({ "mcpServers": { "hangar": { "command": server.display().to_string() } } });
    let json = json.to_string();
    let copied = view.copied.is_some_and(|(copied, _)| copied == "Other clients");
    let copy = ghost_icon("copy-setup-other", if copied { "check" } else { "copy" }, 26., 14., c().title)
        .tip(tip_command("Copy the server as JSON", json.clone()))
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
            this.copy_seq += 1;
            this.copied = Some(("Other clients", this.copy_seq));
            this.toast("Server JSON copied", cx);
        }));
    let other = setting("Other clients", Some("Add HangarMCP to their MCP servers."), copy).into_any_element();
    let rows = Client::ALL.into_iter().zip(&view.hookups).enumerate().map(|(index, (client, row))| {
        let status = match (&row.error, &row.hookup) {
            (Some(error), _) => div()
                .id(eid("hookup-error", index))
                .min_w_0()
                .tip(tip(error.clone()))
                .child(status_line(Some(("status-x", c().red)), error.clone())),
            (None, None) => div().id(eid("hookup", index)).child(status_line(None, "Checking")),
            (None, Some(Hookup::Missing)) => {
                row_with_gap(6.).id(eid("hookup", index)).child(status_line(None, "Not installed")).child(
                    link(eid("hookup-get", index), format!("Get {}", client.label()))
                        .text_size(TEXT_SM)
                        .on_click(move |_, _, cx| cx.open_url(client.home())),
                )
            }
            (None, Some(Hookup::NotAdded)) => div().id(eid("hookup", index)).child(status_line(None, "Not added")),
            (None, Some(Hookup::Added)) => {
                div().id(eid("hookup", index)).child(status_line(Some(("status-check", c().green)), "Added"))
            }
            (None, Some(Hookup::Elsewhere(path))) => div()
                .id(eid("hookup", index))
                .min_w_0()
                .tip(tip(path.clone()))
                .child(status_line(Some(("status-alert", c().yellow)), "Points at another copy of HangarMCP")),
        };
        let hook = match row.hookup {
            Some(Hookup::NotAdded) => Some((Hook::Add, Tone::Primary)),
            Some(Hookup::Elsewhere(_)) => Some((Hook::Update, Tone::Primary)),
            Some(Hookup::Added) => Some((Hook::Remove, Tone::Ghost)),
            Some(Hookup::Missing) | None => None,
        };
        let action = match (row.busy, hook) {
            (Some(busy), _) => Some(button_sm(eid("hook", index), busy.running(), Tone::Off)),
            (None, Some((hook, tone))) => Some(
                button_sm(eid("hook", index), hook.label(), tone)
                    .on_click(cx.listener(move |this, _, _, cx| this.hook(index, hook, cx))),
            ),
            (None, None) => None,
        };
        let line = client.command_line(&server);
        let copied = view.copied.is_some_and(|(copied, _)| copied == client.label());
        let glyph = if copied { "check" } else { "copy" };
        let copy = ghost_icon(eid("copy-setup", index), glyph, 26., 14., c().title);
        let copy =
            copy.tip(tip_command("Copy the command", line.clone())).on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
                this.copy_seq += 1;
                this.copied = Some((client.label(), this.copy_seq));
                this.toast(format!("{} command copied", client.label()), cx);
            }));
        setting(
            client.label(),
            None,
            centered_row().justify_end().gap(px(10.)).min_w_0().child(status).children(action).child(copy),
        )
        .into_any_element()
    });
    card(rows.chain([other]))
}

impl Hangar {
    /// Reads what Settings > Agents shows about other tools: each client's Hangar MCP entry and
    /// the GitHub CLI's sign-in. Runs when the page opens and when the window comes back to the
    /// front on it, off the window's thread.
    pub fn read_agent_setup(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let server = crate::connect::server();
            let read = cx.background_spawn(async move { Client::ALL.map(|c| crate::connect::hookup(c, &server)) });
            let hookups = read.await;
            this.update(cx, |this, cx| {
                for (row, hookup) in this.hookups.iter_mut().zip(hookups) {
                    if row.busy.is_none() {
                        (row.hookup, row.error) = match hookup {
                            Ok(hookup) => (Some(hookup), None),
                            Err(error) => (None, Some(error)),
                        };
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.read_gh(cx);
    }

    /// Asks the GitHub CLI where it stands, for Settings > Agents.
    fn read_gh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let state = cx.background_spawn(async move { crate::gh::state() }).await;
            this.update(cx, |this, cx| {
                this.gh = Some(state);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs `hook` for client `index` (`Hook::run`), then reads its entry again.
    fn hook(&mut self, index: usize, hook: Hook, cx: &mut Context<Self>) {
        let client = Client::ALL[index];
        let row = &mut self.hookups[index];
        row.busy = Some(hook);
        row.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let server = crate::connect::server();
            let done = cx.background_spawn(async move {
                let result = hook.run(client, &server);
                (result, crate::connect::hookup(client, &server))
            });
            let (result, hookup) = done.await;
            this.update(cx, |this, cx| {
                let row = &mut this.hookups[index];
                row.busy = None;
                (row.hookup, row.error) = match hookup {
                    Ok(hookup) => (Some(hookup), None),
                    Err(error) => (None, Some(error)),
                };
                match result {
                    Ok(()) if hook == Hook::Remove => this.toast(format!("Hangar removed from {}", client.label()), cx),
                    Ok(()) => this.toast(format!("Added to {}. Restart open sessions to load it", client.label()), cx),
                    Err(error) => this.hookups[index].error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// The Studio bridge card: what is installed against what this Hangar carries, Install or Update,
/// and how the last one went.
pub fn bridge(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let b = &view.bridge;
    let waits = match b.update_waits {
        true => " It updates once no open Studio holds work its files do not or runs a playtest.",
        false => "",
    };
    let state = match b.version.filter(|_| b.installed) {
        _ if !b.installed => "Not installed. Studio cannot reach Hangar without it.".to_string(),
        None => format!("Installed, version unknown. This Hangar carries version {}.", b.bundled),
        Some(version) if version == b.bundled => format!("Version {version}, up to date."),
        Some(_) if b.older_build => {
            format!("An older build of version {}. This Hangar carries a newer one.{waits}", b.bundled)
        }
        Some(version) => format!("Version {version}. This Hangar carries version {}.{waits}", b.bundled),
    };
    let label = match () {
        _ if b.installing => "Installing",
        _ if !b.installed => "Install",
        _ if b.current() => "Reinstall",
        _ => "Update",
    };
    let kind = match () {
        _ if b.installing => Tone::Off,
        _ if b.current() => Tone::Secondary,
        _ => Tone::Primary,
    };
    let button = button("install-bridge", label, kind, None);
    let button = match b.installing {
        true => button,
        false => button.on_click(cx.listener(|this, _, _, cx| this.install_bridge(cx))),
    };
    let mut rows = vec![setting("Studio plugin", Some(&state), button).into_any_element()];
    rows.extend(install_note(&b.last));
    card(rows)
}

/// How a plugin's last install went, as a row under it.
fn install_note(last: &Option<Result<String, String>>) -> Option<AnyElement> {
    let (glyph, color, text) = match last.as_ref()? {
        Ok(done) => ("status-check", c().green, done),
        Err(error) => ("status-x", c().red, error),
    };
    let text = muted(text.clone()).flex_1().min_w_0().text_size(TEXT_SM);
    Some(card_row().child(icon(glyph, 14., color)).child(text).into_any_element())
}

/// The Rojo plugin card: Rojo's own plugin with Hangar's module, which connects Rojo in places whose
/// sync mode is Rojo. Settings > Agents shows it, and Setup's Connect step when Rojo is in use.
pub fn rojo_plugin(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let rojo = &view.bridge.rojo;
    let (state, label) = match &rojo.state {
        RojoPluginState::Missing => {
            let state = "Connects Rojo by itself in places that sync with Rojo. Replaces Rojo's own plugin.";
            (state.to_string(), "Install")
        }
        RojoPluginState::Installed { rojo, current: true } => (format!("Rojo {rojo}, up to date."), "Reinstall"),
        RojoPluginState::Installed { rojo, current: false } => {
            (format!("Rojo {rojo}. This Hangar carries a newer module."), "Update")
        }
        RojoPluginState::RojoManager => {
            ("Rojo Manager's Rojo plugin is installed, so Hangar leaves Rojo to it.".to_string(), "Replace")
        }
    };
    let button = match rojo.installing {
        true => button("install-rojo", "Installing", Tone::Off, None),
        false => button("install-rojo", label, Tone::Secondary, None).on_click(cx.listener(|this, _, window, cx| {
            match this.bridge.rojo.state {
                RojoPluginState::RojoManager => this.confirm(Confirm::ReplaceRojoManager, window, cx),
                _ => this.install_rojo_plugin(false, cx),
            }
        })),
    };
    let mut rows = vec![setting("Rojo plugin", Some(&state), button).into_any_element()];
    rows.extend(install_note(&rojo.last));
    card(rows)
}

/// What Settings pages show from disk and PATH: Rokit's global tools, whether the picked editor is
/// installed, and whether telemetry.log exists; and for the Places pages, which toolchain files
/// list Rojo. Read when the page opens, a setting changes or the window comes back to the front
/// (`read_disk`), never on each draw.
#[derive(Default)]
pub struct DiskReads {
    tools: Vec<crate::tools::GlobalTool>,
    editor: Option<EditorStatus>,
    log: Option<PathBuf>,
    /// The toolchain file listing Rojo for each Hangar place's folder, None when none does.
    rojo_listed: HashMap<PathBuf, Option<&'static str>>,
    /// The game's instruction files, for its Skills page.
    pub instructions: Vec<instructions::Listed>,
    /// Waiting approvals, as (agent, event), whose file changed since the agent asked to upload it.
    pub changed_uploads: HashSet<(AgentId, usize)>,
}

impl DiskReads {
    /// The toolchain file that lists Rojo for place folder `folder`, as last read.
    pub fn rojo_listed(&self, folder: &Path) -> Option<&'static str> {
        self.rojo_listed.get(folder).copied().flatten()
    }
}

impl Hangar {
    /// Reads what the page shows from disk again (see `DiskReads`); nothing on other pages.
    pub fn read_disk(&mut self) {
        let agents = self.account.workspaces.iter().flat_map(|w| &w.agents);
        self.disk.changed_uploads = agents
            .flat_map(|agent| {
                agent.events.iter().enumerate().filter_map(move |(index, event)| match &event.kind {
                    EventKind::Approval(approval)
                        if approval.state == ApprovalState::Pending
                            && approval.upload.as_ref().is_some_and(Upload::changed) =>
                    {
                        Some((agent.id, index))
                    }
                    _ => None,
                })
            })
            .collect();
        match self.page {
            Page::Settings(_) => {
                self.disk.tools = crate::tools::global_tools();
                self.disk.editor = Some(crate::editor::status(self.settings.editor));
                self.disk.log = crate::telemetry::log_file().filter(|log| log.is_file());
            }
            Page::Skills | Page::Instructions(_) => {
                self.disk.instructions =
                    self.workspace().folder.as_deref().map(instructions::listed).unwrap_or_default();
            }
            Page::Places | Page::AllPlaces => {
                self.disk.rojo_listed.clear();
                self.read_toolchains();
            }
            _ => {}
        }
    }

    /// Reads the toolchain files of the Hangar places the Places pages have not read yet, such as
    /// one an agent just added. Every snapshot asks while they show; known folders cost nothing.
    pub fn read_toolchains(&mut self) {
        for w in &self.account.workspaces {
            for place in w.places.iter().filter(|p| p.mode == SyncMode::Hangar) {
                if let Entry::Vacant(entry) = self.disk.rojo_listed.entry(place.folder.clone()) {
                    let found = discover::project(&place.folder, w.folder.as_deref()).mode;
                    entry.insert(found.filter(|(mode, _)| *mode == SyncMode::Rojo).map(|(_, file)| file));
                }
            }
        }
    }
}

/// Rokit's global tools as its manifest pins them, each with Update, then the common tools it
/// lacks with Install. Both open a console that runs Rokit; the manifest is read again when the
/// window comes back to the front.
fn tools(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let installed = view.disk.tools.clone();
    let missing = crate::tools::missing(&installed);
    let mut rows: Vec<AnyElement> = installed
        .into_iter()
        .enumerate()
        .map(|(index, tool)| {
            let hint = format!("{} {}", tool.repository, tool.version);
            let repository = tool.repository;
            let update = button_sm(eid("tool-update", index), "Update", Tone::Secondary)
                .on_click(cx.listener(move |this, _, _, cx| this.console(crate::tools::update(&repository), cx)));
            setting(tool.alias, Some(&hint), update).into_any_element()
        })
        .collect();
    rows.extend(missing.into_iter().enumerate().map(|(index, (alias, repository))| {
        let install = button_sm(eid("tool-install", index), "Install", Tone::Secondary)
            .on_click(cx.listener(move |this, _, _, cx| this.console(crate::tools::install(alias, repository), cx)));
        setting(alias, Some(&format!("{repository}, not installed")), install).into_any_element()
    }));
    card(rows)
}

/// The GitHub CLI's state for private skill repos: signed in as someone, signed out with Sign in,
/// or not installed with where to get it. Check asks again.
fn github(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let check = button_sm("gh-check", "Check", Tone::Ghost).on_click(cx.listener(|this, _, _, cx| {
        this.gh = None;
        this.read_gh(cx);
        cx.notify();
    }));
    let row = centered_row().justify_end().gap(px(10.)).min_w_0();
    match &view.gh {
        None => row.child(status_line(None, "Checking")),
        Some(GhState::SignedIn(login)) => {
            row.child(status_line(Some(("status-check", c().green)), format!("Signed in as {login}")))
        }
        Some(GhState::SignedOut) => row
            .child(status_line(Some(("status-alert", c().yellow)), "Not signed in"))
            .child(button_sm("gh-sign-in", "Sign in", Tone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                if let Err(error) = crate::gh::sign_in() {
                    this.show_notice(error);
                    cx.notify();
                }
            })))
            .child(check),
        Some(GhState::Missing) => row
            .child(status_line(None, "Not installed"))
            .child(
                link("gh-get", "Get GitHub CLI")
                    .text_size(TEXT_SM)
                    .on_click(|_, _, cx| cx.open_url("https://cli.github.com")),
            )
            .child(check),
    }
}

/// "Open files in": the editor picker, with what it finds beside it.
fn editor_row(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let editor = view.settings.editor;
    let warn = Some(("status-alert", c().yellow));
    let status = match view.disk.editor.unwrap_or(EditorStatus::System) {
        EditorStatus::Found(found) if editor == Editor::Detect => {
            status_line(Some(("status-check", c().green)), format!("Found {}", found.label()))
        }
        EditorStatus::Found(_) => status_line(Some(("status-check", c().green)), "Installed"),
        EditorStatus::Missing(missing) => {
            status_line(warn, format!("{} not found, opens without the line", missing.label()))
        }
        EditorStatus::NoneFound => status_line(warn, "No editor found, opens without the line"),
        EditorStatus::System => status_line(None, "Opens without the line"),
    };
    let picker = menu_button(button_sm("editor-menu", editor.label(), Tone::Secondary), "editor-menu")
        .pr(px(6.))
        .child(icon("chevron-down", 12., c().muted))
        .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
            let at = under("editor-menu", Anchor::TopRight, e.position());
            this.open_menu(MenuKind::Editor, at, Anchor::TopRight, cx)
        }));
    setting(
        "Open files in",
        Some("Where script links in Studio Output open."),
        centered_row().justify_end().gap(px(10.)).min_w_0().child(status).child(picker),
    )
}

/// What Start with Windows (Open at login on macOS) does, under its switch here and in the setup.
pub const STARTUP_HINT: &str = match cfg!(windows) {
    true => "Hangar starts in the tray when you sign in, so agents can always reach it.",
    false => "Hangar starts in the menu bar when you sign in, so agents can always reach it.",
};

/// "Start with Windows" ("Open at login" on macOS): a switch over the sign-in entry (`startup.rs`),
/// or a plain note in an isolated profile, which cannot start at sign-in.
pub fn startup_row(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let hint = Some(STARTUP_HINT);
    let Some(on) = view.startup else {
        return setting(crate::startup::LABEL, hint, status_line(None, "Unavailable in isolated profiles"));
    };
    let id = "start-with-windows";
    let control = div()
        .id(id)
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.flipped = Some(id.into());
            if let Err(error) = crate::startup::set(!on) {
                this.show_notice(format!("Could not change {}: {error}", crate::startup::LABEL));
            }
            this.startup = crate::startup::enabled();
            cx.notify();
        }))
        .child(switch(on, (view.flipped.as_deref() == Some(id)).then(|| eid("switch-slide", on as usize))));
    setting(crate::startup::LABEL, hint, control)
}

/// "Restart Hangar": quits the host cleanly and starts it again, window included.
fn restart_row(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let button = match view.restarting {
        true => button("restart-hangar", "Restarting", Tone::Off, None),
        false => button("restart-hangar", "Restart", Tone::Secondary, None).on_click(cx.listener(|this, _, _, cx| {
            this.restarting = true;
            this.link.send(&ToHost::Restart);
            cx.notify();
        })),
    };
    setting("Restart Hangar", Some("Quits cleanly and starts again."), button)
}

/// Privacy's See what's sent: opens telemetry.log, where every event sent is written.
fn sent_row(view: &Hangar) -> Div {
    let log = view.disk.log.clone();
    let (hint, button) = match log {
        Some(log) => (
            "Every event sent is written to telemetry.log.",
            button("open-telemetry-log", "Open", Tone::Secondary, None)
                .on_click(move |_, _, cx| cx.open_with_system(&log)),
        ),
        None => (
            "Nothing sent yet. Every event sent is written to telemetry.log.",
            button("open-telemetry-log", "Open", Tone::Off, None),
        ),
    };
    setting("See what's sent", Some(hint), button)
}

/// What Hangar may send, one switch each: in Settings > Privacy and in the setup.
pub fn sharing(view: &Hangar, cx: &mut Context<Hangar>) -> [AnyElement; 3] {
    let s = &view.settings;
    [
        setting(
            "Count active installs",
            Some(
                "Once a day: Hangar's version, roughly how old this install is, and whether it's the first count \
                 this week or month. No ID.",
            ),
            toggle(view, "count-installs", s.count_installs, |s, on| s.count_installs = on, cx),
        )
        .into_any_element(),
        setting(
            "Share anonymous usage data",
            Some(
                "Which pages and features get used, the sync tool and agent app, and a random install ID. Never \
                 your names, Roblox IDs, paths, code or keys.",
            ),
            toggle(view, "usage-data", s.usage_data, |s, on| s.usage_data = on, cx),
        )
        .into_any_element(),
        setting(
            "Send crash reports",
            Some(
                "Where in Hangar's code a crash happened, and the random install ID. A message that could hold \
                 your paths, names or IDs is left out.",
            ),
            toggle(view, "crash-reports", s.crash_reports, |s, on| s.crash_reports = on, cx),
        )
        .into_any_element(),
    ]
}

fn settings(view: &Hangar, section: Section, cx: &mut Context<Hangar>) -> AnyElement {
    let s = &view.settings;
    // Bind both the displayed value and the setter to the same field. Inverted switches
    // use toggle directly so the sign change stays visible.
    macro_rules! row {
        ($control:ident, $id:literal, $($field:ident).+, $label:literal, $hint:expr $(,)?) => {
            setting($label, $hint, $control(view, $id, s.$($field).+, |s, value| s.$($field).+ = value, cx))
                .into_any_element()
        };
    }
    // The top bar names the section, so each starts at its first group.
    let mut page = column();
    match section {
        Section::Appearance => {
            // The sidebar's settings come first; the themes follow, a long run of tiles.
            page = page.child(h2("Sidebar").mt_0()).child(card([row!(
                choice,
                "switcher",
                switcher,
                "Switch between",
                Some("Games shows one game at a time. Workspaces shows a group of games together."),
            )]));
            page = page.children(appearance::themes(view, cx));
        }
        Section::Agents => {
            page = page
                .child(h2("Connect an agent").mt_0())
                .child(connect(view, cx))
                .child(h2("Studio bridge"))
                .child(bridge(view, cx).mb(px(8.)))
                .child(rojo_plugin(view, cx))
                .child(h2("Studio"))
                .child(card(
                    [
                        row!(
                            choice, "new-studios", new_studios, "New Studio windows",
                            Some("Agent: shown unless the agent hides it. You can show or hide one any time."),
                        ),
                        row!(
                            choice, "studio-tools", studio_tools, "Studio tools",
                            Some("Whose tools agents use in Studio, from when they next connect. Hangar's own \
                                  tools for places, lanes and sync stay."),
                        ),
                        row!(
                            choice, "idle-close", idle_close, "Close an idle Studio after",
                            Some("Once no agent has used it for this long."),
                        ),
                        row!(
                            choice, "keep-cursor", keep_cursor, "Keep your cursor",
                            Some("Playtests in a hidden Studio leave your mouse alone. Agents can ask for it in a shown \
                                  one too, and with Agent turn it off."),
                        ),
                        editor_row(view, cx).into_any_element(),
                        row!(
                            toggle, "open-scripts", open_scripts, "Open synced scripts in your editor",
                            Some("A script Hangar syncs from a file opens there when you open it in Studio."),
                        ),
                    ]
                    .into_iter()
                    // Muting and video are Windows only.
                    .chain(cfg!(windows).then(|| {
                        setting(
                            "Mute hidden Studios",
                            Some("A hidden Studio makes no sound until you show it."),
                            toggle(view, "mute-hidden", !s.hidden_sound, |s, on| s.hidden_sound = !on, cx),
                        )
                        .into_any_element()
                    }))
                    .chain(cfg!(windows).then(|| {
                        row!(
                            toggle, "fullscreen-recordings", fullscreen_recordings, "Full-screen recordings",
                            Some("Agents may enlarge Studio's view to your screen's size while recording a video, \
                                  from when they next connect. Studio goes back after."),
                        )
                    })),
                ))
                .child(h2("Approvals"))
                .child(card([
                    row!(
                        choice, "unanswered", unanswered, "When nobody answers",
                        Some("An agent still waiting is denied after this long. One no agent waits on stays open."),
                    ),
                    row!(
                        toggle, "refuse-changed-uploads", refuse_changed_uploads, "Refuse changed uploads",
                        Some("Allow is off for a file changed after the agent asked to upload it. Off: the Inbox says so."),
                    ),
                ]))
                .child(h2("Agents may change"))
                .child(card([
                    row!(
                        choice, "agents-preferences", agent_changes.preferences, "Preferences and names",
                        Some("Theme, notifications, names, sync tools, and rules made stricter."),
                    ),
                    row!(
                        choice, "agents-places", agent_changes.places, "Places and IDs",
                        Some("Adding places, and changing place IDs, experience IDs and folders."),
                    ),
                    row!(
                        choice, "agents-safeguards", agent_changes.safeguards, "Rules and safeguards",
                        Some("Looser rules, Protected off, a new test experience, agent guidance, sharing usage data, \
                              and these four settings."),
                    ),
                    row!(
                        choice, "agents-removing", agent_changes.removing, "Removing",
                        Some("Places, games and finished tasks. Files stay, a task's activity does not."),
                    ),
                    setting(
                        "Default rules",
                        Some("What agents may do on Roblox with your keys, in every game that sets no rule of its own."),
                        button("open-default-rules", "Open", Tone::Secondary, None)
                            .on_click(cx.listener(|this, _, _, cx| this.go(Page::DefaultRules, cx))),
                    )
                    .into_any_element(),
                ]))
                .child(h2("Skills"))
                .child(card([setting(
                    "GitHub",
                    Some("Private skill repos use your GitHub CLI sign-in. Hangar keeps no token."),
                    github(view, cx),
                )
                .into_any_element()]));
        }
        Section::Places => {
            page = page.child(h2("New places").mt_0()).child(card([
                row!(
                    choice,
                    "new-sync",
                    new_places.sync,
                    "Sync with",
                    Some("Add place suggests the tool a folder's toolchain file lists."),
                ),
                row!(
                    toggle,
                    "new-two-way",
                    new_places.two_way,
                    "Two-way sync",
                    Some("Edits made in Studio are written back to the files."),
                ),
                row!(
                    toggle,
                    "new-protected",
                    new_places.protect_live,
                    "Protect live places",
                    Some("Files never reach a live place's Studio until you turn Protected off in its menu."),
                ),
            ]));
            page = page.child(h2("Advanced")).child(card([row!(
                toggle,
                "playtest-sync",
                playtest_sync,
                "Playtest sync",
                Some(
                    "Adds Playtest sync to each place's menu: file edits reach a running playtest's server. Scripts \
                      already running keep their old code until you restart."
                ),
            )]));
        }
        Section::Notifications => {
            page = page.child(h2("Notify me when").mt_0()).child(card([
                row!(
                    toggle,
                    "notify-approvals",
                    notify.approvals,
                    "An agent asks for approval",
                    Some("System notifications, shown while Hangar is not in front."),
                ),
                row!(toggle, "notify-finished", notify.finished, "An agent finishes", None),
                row!(toggle, "notify-failed", notify.failed, "An agent fails", None),
                row!(toggle, "notify-expiring", notify.expiring, "A key is about to expire", None),
            ]));
        }
        Section::Privacy => {
            let policy = setting(
                "Privacy policy",
                Some("What Hangar and its website process, why, and your rights."),
                button("privacy-policy", "Open", Tone::Secondary, None)
                    .on_click(|_, _, cx| cx.open_url(crate::setup::POLICY)),
            );
            let rows =
                sharing(view, cx).into_iter().chain([sent_row(view).into_any_element(), policy.into_any_element()]);
            page = page.child(h2("Data").mt_0()).child(card(rows));
        }
        Section::Tools => page = page.child(h2("Rokit global tools").mt_0()).child(tools(view, cx)),
        Section::Advanced => page = page.child(crate::guidance_view::section(view, cx)),
        Section::Labs => {
            page = page.child(h2("Beta features").mt_0()).child(card([
                row!(
                    toggle,
                    "hidden-desktop",
                    hidden_desktop,
                    "Open hidden Studios on their own desktop",
                    Some(
                        "They never flash up, take your focus or move your cursor. Showing one closes it and opens \
                         it again, which ends its playtest. Studios already open stay as they are.",
                    ),
                ),
                row!(
                    toggle,
                    "rest-all-studios",
                    rest_all_studios,
                    "Rest every hidden Studio",
                    Some(
                        "Hidden lane Studios already use almost no processor once idle. This rests your other hidden \
                         Studios too. One in Team Create may lose its connection.",
                    ),
                ),
            ]));
        }
        Section::About => {
            let data = hangar_core::data_dir().map_or("Unknown".to_string(), |dir| dir.display().to_string());
            let [version, auto, beta, logs] = crate::update_view::settings_rows(view, cx);
            page = page.child(h2("Hangar").mt_0()).child(card([
                version,
                auto,
                beta,
                startup_row(view, cx).into_any_element(),
                logs,
                restart_row(view, cx).into_any_element(),
                setting(
                    "Setup",
                    Some("The steps Hangar opened with the first time."),
                    button("run-setup", "Run again", Tone::Secondary, None)
                        .on_click(cx.listener(|this, _, _, cx| this.open_setup(cx))),
                )
                .into_any_element(),
                setting(
                    "Data folder",
                    Some("Settings, games and agent history live here."),
                    row_with_gap(12.)
                        .min_w_0()
                        .child(mono(data).min_w_0().truncate().text_color(rgb(c().muted)))
                        .child(button("open-data", "Open", Tone::Secondary, None).on_click(|_, _, cx| {
                            if let Some(dir) = hangar_core::data_dir() {
                                let _ = std::fs::create_dir_all(&dir);
                                cx.open_with_system(&dir);
                            }
                        })),
                )
                .into_any_element(),
            ]));
        }
    }
    column_stack()
        .size_full()
        .child(top_bar(icon(section.icon(), 16., c().muted), "Settings", Some(section.label().into())))
        .child(body("settings").child(page))
        .into_any_element()
}

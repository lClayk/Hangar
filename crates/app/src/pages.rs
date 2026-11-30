//! What the main panel shows for each page: a top bar, then the page body.

use std::ops::Range;
use std::time::SystemTime;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Action, Agent, ApprovalState, Choice, Command, Decision, Env, Event, EventKind, Finish, Key, Level, Place, Rule,
    Settings, Skill, SkillKind, Status, Studio, StudioTools, SyncMode, SyncState, Theme, ago, pick_key,
};

use crate::forms::{Confirm, FolderFor, folder_row};
use crate::hub::verb;
use crate::menu::MenuKind;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Output, Page, Section, TITLE_BAR, eid};

pub fn render(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    match view.page {
        Page::Agent(index) if index < view.workspace().agents.len() => agent(view, index, now, cx),
        Page::Agent(_) | Page::Overview => overview(view, now, cx),
        Page::Inbox => inbox(view, now, cx),
        Page::Activity => activity(view, now, cx),
        Page::Places => places(view, cx),
        Page::Studio => studio(view, cx),
        Page::Keys => keys(view, now, cx),
        Page::Rules => rules(view, now, cx),
        Page::Skill(index) if index < view.workspace().skills.len() => skill(view, index, cx),
        Page::Skill(_) | Page::Skills => skills(view, cx),
        Page::Game => game(view, cx),
        Page::Settings(section) => settings(view, section, cx),
    }
}

/// The 46px bar across the panel's top: a lead icon, the title, a muted note, and actions.
fn top_bar(lead: impl IntoElement, title: impl Into<SharedString>, note: Option<String>) -> Div {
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
        .child(lead)
        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child(title.into()))
        .when_some(note, |d, note| d.child(muted(note)))
}

/// A scrolling page body with a centered reading column.
fn body(id: &'static str) -> Stateful<Div> {
    div().id(id).flex_1().min_h_0().overflow_y_scroll().px(px(72.)).pt(px(28.)).pb(px(48.))
}

fn column() -> Div {
    div().flex().flex_col().w_full().max_w(px(760.)).mx_auto()
}

/// Text where the `true` parts stand out (brighter, medium weight) from the muted rest.
fn rich(parts: &[(&str, bool)]) -> StyledText {
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for (part, strong) in parts {
        let start = text.len();
        text.push_str(part);
        if *strong {
            let style = HighlightStyle {
                color: Some(rgb(c().text).into()),
                font_weight: Some(FontWeight::MEDIUM),
                ..Default::default()
            };
            highlights.push((start..text.len(), style));
        }
    }
    StyledText::new(text).with_highlights(highlights)
}

fn place_label(agent: &Agent) -> String {
    if agent.lane == 0 { agent.place.clone() } else { format!("{}, lane {}", agent.place, agent.lane) }
}

/// "Codex in Lobby, lane 2"; just the place for a task no agent has claimed yet.
fn who_where(agent: &Agent) -> String {
    match agent.client.as_str() {
        "" => place_label(agent),
        client => format!("{client} in {}", place_label(agent)),
    }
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

/// A single-line activity entry: an icon and a sentence.
fn event_line(name: &'static str, color: u32, text: StyledText) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .min_h(px(30.))
        .text_color(rgb(c().muted))
        .child(div().py(px(3.)).bg(rgb(c().panel)).child(icon(name, 14., color)))
        .child(div().flex_1().min_w_0().child(text))
}

/// The card for the approval at event `event` of agent `agent_index`, still waiting: what the agent
/// wants, the whole call folded under Show when there is more to it, and Allow, Allow for session,
/// Deny. The `top` one is what the approval shortcuts answer, and its buttons say so.
fn approval_card(
    view: &Hangar,
    agent_index: usize,
    event: usize,
    context: Option<&str>,
    top: bool,
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> Div {
    let agent = &view.workspace().agents[agent_index];
    let Event { at, kind: EventKind::Approval(approval) } = &agent.events[event] else { return div() };
    let (at, shown) = (*at, view.details.contains(&(agent.id, event)));
    let id = agent_index * 1000 + event;
    let hint = |pill: Stateful<Div>, text: &'static str| if top { pill.tooltip(tip(text)) } else { pill };
    let decide = |decision: Decision| {
        cx.listener(move |this: &mut Hangar, _: &ClickEvent, _, cx| this.decide(agent_index, event, decision, cx))
    };
    let mut title =
        vec![("Wants to ", false), (verb(approval.action), true), (" ", false), (approval.target.as_str(), true)];
    if let Some(context) = context {
        title.insert(0, (context, true));
        title.insert(1, (" · ", false));
    }
    let env = approval.env.label().to_lowercase();
    title.extend([(" on ", false), (env.as_str(), true)]);
    let when = format!("with {} · {}", approval.key, ago(at, now));
    let fold = approval.detail.as_ref().map(|_| {
        pill(eid("approval-detail", id), if shown { "Hide" } else { "Show" }, Pill::Outline, None)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_detail(agent_index, event, cx)))
    });
    let detail = approval.detail.clone().filter(|_| shown).map(|detail| {
        div()
            .id(eid("approval-detail-text", id))
            .max_h(px(260.))
            .overflow_y_scroll()
            .px(px(14.))
            .py(px(10.))
            .text_color(rgb(c().text))
            // Tabs draw as nothing; code keeps its indent as spaces.
            .child(mono(detail.replace('\t', "    ")))
            .into_any_element()
    });
    card(
        [card_row()
            .text_color(rgb(c().muted))
            .child(icon("shield", 16., c().orange))
            .child(div().flex_1().min_w_0().child(rich(&title)))
            .child(meta(when))
            .children(fold)
            .into_any_element()]
        .into_iter()
        .chain(detail)
        .chain([card_row()
            .child(
                hint(pill(eid("allow", id), "Allow", Pill::Primary, None), "Ctrl Shift A")
                    .on_click(decide(Decision::Allow)),
            )
            .child(
                pill(eid("allow-session", id), "Allow for session", Pill::Outline, None)
                    .on_click(decide(Decision::AllowForSession)),
            )
            .child(
                hint(pill(eid("deny", id), "Deny", Pill::Danger, None), "Ctrl Shift D")
                    .on_click(decide(Decision::Deny)),
            )
            .child(div().flex_1())
            .child(muted(format!("{} on {env} is set to Ask", approval.action.label())).text_size(TEXT_SM))
            .into_any_element()]),
    )
    .my(px(10.))
}

/// Event `index` of agent `agent_index` as an activity entry; `context` names the agent when shown
/// across agents, and `top` is the approval the shortcuts answer.
fn event_view(
    view: &Hangar,
    agent_index: usize,
    index: usize,
    context: Option<&str>,
    top: Option<(usize, usize)>,
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> AnyElement {
    let agent = &view.workspace().agents[agent_index];
    let event = &agent.events[index];
    let when = format!(" · {}", ago(event.at, now));
    let place = place_label(agent);
    let prefix: Vec<(&str, bool)> = context.map(|c| vec![(c, true), (" · ", false)]).unwrap_or_default();
    let line = |name: &'static str, color: u32, parts: &[(&str, bool)]| {
        let mut all = prefix.clone();
        all.extend_from_slice(parts);
        all.push((when.as_str(), false));
        event_line(name, color, rich(&all)).into_any_element()
    };
    match &event.kind {
        EventKind::Queued => {
            line("compose", c().muted, &[("You created this task in ", false), (place.as_str(), true)])
        }
        EventKind::Started => line("bot", c().muted, &[(agent.client.as_str(), true), (" took the task", false)]),
        EventKind::ReadData { store, env } => {
            let env = env.label().to_lowercase();
            line(
                "database",
                c().muted,
                &[("Read DataStore ", false), (store.as_str(), true), (" on ", false), (env.as_str(), true)],
            )
        }
        EventKind::Changed { files, added, removed } => {
            let count =
                if files.len() == 1 { "Changed 1 file".to_string() } else { format!("Changed {} files", files.len()) };
            let mut paths = card_row().gap(px(12.)).text_color(rgb(c().muted));
            for file in files {
                paths = paths.child(mono(file.clone()));
            }
            card([
                card_row()
                    .child(icon("file", 16., c().muted))
                    .when_some(context, |d, c| d.child(div().font_weight(FontWeight::MEDIUM).child(format!("{c} ·"))))
                    .child(div().font_weight(FontWeight::MEDIUM).child(count))
                    .child(div().text_color(rgb(c().green)).child(format!("+{added}")))
                    .child(div().text_color(rgb(c().red)).child(format!("-{removed}")))
                    .child(div().flex_1())
                    .child(time(ago(event.at, now)))
                    .into_any_element(),
                paths.into_any_element(),
            ])
            .my(px(10.))
            .into_any_element()
        }
        EventKind::Playtest { players, result } => {
            let players = if *players == 1 {
                "Playtest with 1 player, ".to_string()
            } else {
                format!("Playtest with {players} players, ")
            };
            line("play", c().muted, &[(players.as_str(), false), (result.as_str(), true)])
        }
        EventKind::Approval(approval) => match approval.state {
            ApprovalState::Pending => {
                let top = top == Some((agent_index, index));
                approval_card(view, agent_index, index, context, top, now, cx).into_any_element()
            }
            ApprovalState::NoKey => {
                let env = approval.env.label().to_lowercase();
                line(
                    "key",
                    c().red,
                    &[
                        ("Couldn't ", false),
                        (verb(approval.action), true),
                        (" ", false),
                        (approval.target.as_str(), true),
                        (": no key reaches ", false),
                        (env.as_str(), true),
                    ],
                )
            }
            state => {
                let env = approval.env.label().to_lowercase();
                let (word, color) = match state {
                    ApprovalState::Allowed | ApprovalState::ByRule(Rule::Allow) => ("Allowed ", c().green),
                    ApprovalState::AllowedForSession => ("Allowed for this session: ", c().green),
                    _ => ("Denied ", c().red),
                };
                let by = if matches!(state, ApprovalState::ByRule(_)) { " by the game's rule" } else { "" };
                line(
                    "shield",
                    color,
                    &[
                        (word, false),
                        (verb(approval.action), true),
                        (" ", false),
                        (approval.target.as_str(), true),
                        (" on ", false),
                        (env.as_str(), true),
                        (by, false),
                    ],
                )
            }
        },
        EventKind::Cloud { action, env, target, error } => {
            let env = env.label().to_lowercase();
            let mut parts = vec![(verb(*action), true), (" ", false), (target.as_str(), true), (" on ", false)];
            parts.push((env.as_str(), true));
            match error {
                None => {
                    parts.insert(0, ("Did ", false));
                    line("check", c().green, &parts)
                }
                Some(error) => {
                    parts.insert(0, ("Couldn't ", false));
                    parts.extend([(": ", false), (error.as_str(), false)]);
                    line("status-x", c().red, &parts)
                }
            }
        }
        EventKind::StudioTool { tool } => {
            line("window", c().muted, &[("Used Studio tool ", false), (tool.as_str(), true)])
        }
        EventKind::RanLuau { code, error } => {
            let first = code.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            let mut short: String = first.chars().take(80).collect();
            if short.len() < first.len() || code.trim().lines().count() > 1 {
                short.push_str("...");
            }
            match error {
                None => line("terminal", c().muted, &[("Ran Luau in Studio: ", false), (short.as_str(), true)]),
                Some(error) => line(
                    "terminal",
                    c().red,
                    &[
                        ("Luau failed in Studio: ", false),
                        (short.as_str(), true),
                        (": ", false),
                        (error.as_str(), false),
                    ],
                ),
            }
        }
        EventKind::Lane { place, lane, open } => {
            let lane = format!("{place}, lane {lane}");
            let word = if *open { "Opened " } else { "Closed " };
            line("cube", c().muted, &[(word, false), (lane.as_str(), true)])
        }
        EventKind::Ended => {
            line("stop", c().muted, &[("You ended the session. Its tools are revoked and its Studio closed", false)])
        }
        EventKind::Finished { finish, summary } => {
            let summary = summary.as_deref().map(|s| format!(": {s}")).unwrap_or_default();
            match finish {
                Finish::Done => line("status-check", c().green, &[("Finished", true), (summary.as_str(), false)]),
                Finish::Failed => line("status-x", c().red, &[("Failed", true), (summary.as_str(), false)]),
                Finish::Disconnected => {
                    line("stop", c().muted, &[(agent.client.as_str(), true), (" disconnected without ending", false)])
                }
            }
        }
    }
}

fn agent(view: &Hangar, index: usize, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let agent = &workspace.agents[index];
    let status = agent.status();
    let visible = view.visible_agents();
    let position = visible.iter().position(|&i| i == index).unwrap_or(0);
    let top_approval = view.top_approval();
    let live = agent.live();
    // A lane syncs on its own, in its place's mode.
    let place = workspace.places.iter().find(|p| p.name == agent.place);
    let sync = match agent.lane {
        0 => place.map(|p| p.sync.clone()),
        lane => {
            Some(view.studios.iter().find(|s| s.workspace == workspace.id && s.place == agent.place && s.lane == lane))
                .map(|studio| studio.map(|s| s.sync.clone()).unwrap_or_default())
        }
    };
    let sync = sync.zip(place.map(|p| p.mode.clone()));

    // A thin rail joins the activity icons, Linear-style; icons and cards sit on top of it.
    let mut events = div()
        .relative()
        .flex()
        .flex_col()
        .child(div().absolute().left(px(6.5)).top(px(15.)).bottom(px(15.)).w(px(1.)).bg(rgb(c().border_2)));
    for event_index in 0..agent.events.len() {
        let entry = event_view(view, index, event_index, None, top_approval, now, cx);
        events = events.child(view.settle(index, event_index, entry));
    }

    let nav = |id: &'static str, name: &'static str, to: usize, hint: &'static str, keys: &'static str| {
        div()
            .id(id)
            .tooltip(tip_keys(hint, keys))
            .p(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(c().input)))
            .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(to), cx)))
            .child(icon(name, 16., c().muted))
    };
    let top = top_bar(view.glyph(index, status, 16.), agent.title.clone(), Some(who_where(agent)))
        .child(div().flex_1())
        .child(
            div()
                .id("agent-more")
                .p(px(4.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(c().input)))
                .when(view.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Agent(index)), |d| d.bg(rgb(c().input)))
                .tooltip(tip("More"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    // Under the dots, right-aligned with them.
                    let at = point(window.viewport_size().width - px(138.), px(TITLE_BAR + 40.));
                    this.open_menu(MenuKind::Agent(index), at, Anchor::TopRight, cx);
                }))
                .child(icon("dots", 16., c().muted)),
        )
        .child(div().mx(px(6.)).text_color(rgb(c().muted)).child(format!("{} / {}", position + 1, visible.len())))
        .child(nav("prev-agent", "arrow-up", view.agent_after(-1).unwrap_or(index), "Previous agent", "Alt Up"))
        .child(nav("next-agent", "arrow-down", view.agent_after(1).unwrap_or(index), "Next agent", "Alt Down"));

    let actions = div()
        .flex()
        .flex_shrink_0()
        .justify_end()
        .gap(px(8.))
        .h(px(44.))
        .items_center()
        .px(px(14.))
        .when(view.output == Output::Closed && !agent.output.is_empty(), |d| {
            d.child(
                pill("show-output", "Output", Pill::Outline, Some("terminal"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_output(Output::Open, cx))),
            )
        })
        .when(status == Status::Queued, |d| {
            // What to tell an agent so it takes this task.
            let prompt = format!("Claim Hangar task {}", agent.id.0);
            d.child(
                pill("copy-prompt", "Copy prompt", Pill::Outline, Some("copy"))
                    .tooltip(tip("Copy a line that hands this task to an agent"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(prompt.clone()));
                        this.toast("Prompt copied", cx);
                    })),
            )
            .child(pill("remove-task", "Remove task", Pill::Danger, Some("trash")).on_click(
                cx.listener(move |this, _, window, cx| this.confirm(Confirm::RemoveAgent(index), window, cx)),
            ))
        })
        .when(live, |d| {
            let (studio, lane, place) = (agent.studio, agent.lane, agent.place.clone());
            // Only a lane has a Studio of its own to show.
            d.when(lane > 0, |d| {
                d.child(
                    pill(
                        "toggle-studio",
                        if studio == Studio::Shown { "Hide Studio" } else { "Show Studio" },
                        Pill::Outline,
                        Some("window"),
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_studio(place.clone(), lane, studio.toggled(), cx)),
                    ),
                )
            })
            .child(
                pill("end-session", "End session", Pill::Danger, Some("stop")).on_click(
                    cx.listener(move |this, _, window, cx| this.confirm(Confirm::EndSession(index), window, cx)),
                ),
            )
        });

    let skills = if agent.skills.is_empty() { "None".to_string() } else { agent.skills.join(", ") };
    let properties = div()
        .w(px(250.))
        .flex_shrink_0()
        .pt(px(12.))
        .px(px(22.))
        .child(prop("Status", [prop_value(view.glyph(index, status, 14.), status_label(status))]))
        .child(prop(
            "Place",
            [
                Some(prop_value(icon("cube", 14., c().muted), place_label(agent))),
                sync.map(|(sync, mode)| {
                    prop_value(view.sync_dot(&agent.place, agent.lane, sync.state), sync_label(&sync, &mode))
                }),
            ]
            .into_iter()
            .flatten(),
        ))
        .child(prop(
            "Studio",
            [prop_value(
                icon("window", 14., c().muted),
                match agent.studio {
                    Studio::Closed => "Closed",
                    Studio::Hidden => "Hidden",
                    Studio::Shown => "Shown",
                },
            )],
        ))
        .child(prop("Skills", [prop_value(icon("book", 14., c().muted), skills)]))
        .child(prop(
            "Agent",
            [prop_value(
                icon("bot", 14., c().muted),
                if agent.client.is_empty() { "Not claimed yet".into() } else { agent.client.clone() },
            )],
        ));

    let output = (view.output != Output::Closed && !agent.output.is_empty()).then(|| output_panel(view, agent, cx));

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top)
        .child(actions)
        .child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("agent-doc")
                        .flex_1()
                        .min_w_0()
                        .overflow_y_scroll()
                        .pl(px(72.))
                        .pr(px(40.))
                        .pt(px(14.))
                        .pb(px(220.))
                        .child(
                            column()
                                .max_w(px(620.))
                                .child(h1(agent.title.clone()))
                                .child(
                                    div()
                                        .mt(px(6.))
                                        .text_size(px(14.))
                                        .line_height(px(22.))
                                        .text_color(rgb(c().text))
                                        .child(agent.goal.clone()),
                                )
                                .child(h2("Activity"))
                                .child(events),
                        ),
                )
                .child(properties),
        )
        .children(output.map(|panel| {
            panel.with_animation("output-in", ease(220), |el, t| el.opacity(t).bottom(px(12. - 10. * (1. - t))))
        }))
        .into_any_element()
}

/// Studio's Output for the agent's lane, floating at the bottom right of the panel.
fn output_panel(view: &Hangar, agent: &Agent, cx: &mut Context<Hangar>) -> Div {
    let minimized = view.output == Output::Minimized;
    let mut log = div()
        .flex()
        .flex_col()
        .px(px(14.))
        .pt(px(4.))
        .pb(px(12.))
        .font_family(MONO)
        .text_size(TEXT_SM)
        .line_height(px(21.));
    for line in &agent.output {
        let color = match line.level {
            Level::Output | Level::Info => c().text,
            Level::Warning => c().yellow,
            Level::Error => c().red,
        };
        log = log.child(
            div()
                .flex()
                .gap(px(10.))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(c().faint))
                        .child(ago(line.at, SystemTime::now()).trim_end_matches(" ago").to_string()),
                )
                .child(div().min_w_0().truncate().text_color(rgb(color)).child(line.text.clone())),
        );
    }
    let button = |id: &'static str, name: &'static str, hint: &'static str| {
        div()
            .id(id)
            .tooltip(tip(hint))
            .p(px(3.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(c().input)))
            .child(icon(name, 14., c().muted))
    };
    div()
        .absolute()
        .right(px(12.))
        .bottom(px(12.))
        .w(px(420.))
        .flex()
        .flex_col()
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(c().edge))
        .bg(rgb(c().pop))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .pt(px(10.))
                .pb(px(if minimized { 10. } else { 6. }))
                .child(icon("terminal", 16., c().muted))
                .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child("Output"))
                .child(tag(place_label(agent)))
                .child(div().flex_1())
                .child(
                    button(
                        "output-min",
                        if minimized { "chevron-up" } else { "minus" },
                        if minimized { "Expand" } else { "Minimize" },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_output(if minimized { Output::Open } else { Output::Minimized }, cx)
                    })),
                )
                .child(
                    button("output-close", "x", "Close")
                        .on_click(cx.listener(|this, _, _, cx| this.set_output(Output::Closed, cx))),
                ),
        )
        .when(!minimized, |d| d.child(log))
}

fn overview(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let summary = format!(
        "{} places · {} keys · {} agents",
        workspace.places.len(),
        view.account.keys.iter().filter(|k| workspace.uses(k)).count(),
        workspace.agents.len()
    );

    let mut waiting = column();
    let approvals = approvals(view, now, cx);
    if approvals.is_empty() {
        waiting = waiting.child(muted("Nothing is waiting on you."));
    }
    waiting = waiting.children(approvals);

    let agents: Vec<AnyElement> = workspace
        .agents
        .iter()
        .enumerate()
        .map(|(index, agent)| {
            let last = agent.events.last().map(|e| ago(e.at, now)).unwrap_or_default();
            card_row()
                .id(eid("overview-agent", index))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(c().card_hover)))
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Agent(index), cx)))
                .child(status_glyph(agent.status(), 16.))
                .child(row_title(agent.title.clone()))
                .child(muted(who_where(agent)))
                .child(div().flex_1())
                .child(muted(format!("{} · {last}", status_label(agent.status()))))
                .into_any_element()
        })
        .collect();

    let warn = view.settings.expiry_warning.days();
    let expiring: Vec<AnyElement> = view
        .account
        .keys
        .iter()
        .filter(|key| workspace.uses(key))
        .filter_map(|key| key.days_left(now).filter(|days| *days < warn).map(|days| (key, days)))
        .map(|(key, days)| {
            card_row()
                .child(icon("key", 16., if days <= 3 { c().red } else { c().orange }))
                .child(div().font_weight(FontWeight::MEDIUM).child(key.name.clone()))
                .child(muted(view.reach(key)))
                .child(div().flex_1())
                .child(muted(expiry(key, days, now)))
                .into_any_element()
        })
        .collect();

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon("home", 16., c().muted), "Overview", None))
        .child(
            body("overview").child(
                column()
                    .child(h1(workspace.name.clone()))
                    .child(muted(summary).mt(px(4.)))
                    .child(h2("Needs you"))
                    .child(waiting)
                    .child(h2_count("Agents", workspace.agents.len()))
                    .child(if agents.is_empty() {
                        muted("No agents yet. Point one at Hangar's MCP to start.")
                    } else {
                        card(agents)
                    })
                    .when(!expiring.is_empty(), |d| d.child(h2("Keys expiring soon")).child(card(expiring))),
            ),
        )
        .into_any_element()
}

/// When a key expires, from its exact expiry: "Expires today" through its last day, then "Expired".
fn expiry(key: &Key, days: u64, now: SystemTime) -> String {
    match days {
        _ if key.expired(now) => "Expired".into(),
        0 => "Expires today".into(),
        1 => "Expires tomorrow".into(),
        days => format!("Expires in {days} days"),
    }
}

/// The game's waiting approvals as cards, each entering when it just arrived, with the ones
/// decided since the last navigation left in place as their one-line result.
fn approvals(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    let workspace = view.workspace();
    let top = view.top_approval();
    let mut shown = Vec::new();
    for (agent_index, agent) in workspace.agents.iter().enumerate() {
        for event in 0..agent.events.len() {
            let EventKind::Approval(approval) = &agent.events[event].kind else { continue };
            let title = Some(agent.title.as_str());
            if approval.state == ApprovalState::Pending {
                let card = approval_card(view, agent_index, event, title, top == Some((agent_index, event)), now, cx);
                shown.push(view.enter(agent_index, event, card.into_any_element()));
            } else if view.motion.decided.contains(&(agent.id, event)) {
                let line = event_view(view, agent_index, event, title, None, now, cx);
                shown.push(view.settle(agent_index, event, div().my(px(10.)).child(line).into_any_element()));
            }
        }
    }
    shown
}

fn inbox(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let pending = view.workspace().pending().count();
    let mut list = column();
    let approvals = approvals(view, now, cx);
    if approvals.is_empty() {
        list = list.child(muted("You're all caught up. Approvals agents ask for show up here."));
    }
    list = list.children(approvals);
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon("inbox", 16., c().muted), "Inbox", Some(format!("{pending} waiting"))))
        .child(body("inbox").child(list))
        .into_any_element()
}

fn activity(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let mut all: Vec<(usize, usize)> = workspace
        .agents
        .iter()
        .enumerate()
        .flat_map(|(agent, a)| (0..a.events.len()).map(move |event| (agent, event)))
        .collect();
    all.sort_by_key(|&(agent, event)| std::cmp::Reverse(workspace.agents[agent].events[event].at));
    let mut list = column();
    if all.is_empty() {
        list = list.child(muted("Nothing yet. What agents do here shows up as they work."));
    }
    let top = view.top_approval();
    for (agent_index, event) in all {
        let title = &workspace.agents[agent_index].title;
        let entry = event_view(view, agent_index, event, Some(title), top, now, cx);
        list = list.child(view.settle(agent_index, event, entry));
    }
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon("pulse", 16., c().muted), "Activity", Some("Everything agents did in this game".into())))
        .child(body("activity").child(list))
        .into_any_element()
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

/// The account's keys: credentials that reach experiences across games.
fn keys(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let warn = view.settings.expiry_warning.days();
    let rows: Vec<AnyElement> =
        view.account
            .keys
            .iter()
            .enumerate()
            .map(|(index, key)| {
                let days = key.days_left(now);
                let expiry_color = match days {
                    Some(0..=3) => c().red,
                    Some(days) if days < warn => c().orange,
                    _ => c().muted,
                };
                let used = key.last_used.map_or("Never used".to_string(), |at| format!("Used {}", ago(at, now)));
                card_row()
                    .items_start()
                    .child(div().pt(px(2.)).child(icon("key", 16., c().muted)))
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
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(c().title))
                                            .child(key.name.clone()),
                                    )
                                    .child(muted(key.owner.clone())),
                            )
                            .child(muted(format!("Reaches {}", view.reach(key))).text_size(TEXT_SM))
                            .when(!key.scopes.is_empty(), |d| {
                                let scopes: Vec<String> = key
                                    .scopes
                                    .iter()
                                    .map(|s| format!("{} {}", s.name, s.operations.join(", ")).trim().to_string())
                                    .collect();
                                d.child(muted(scopes.join(" · ")).text_size(TEXT_SM).truncate())
                            }),
                    )
                    .child(muted(used))
                    .child(
                        div()
                            .w(px(130.))
                            .flex()
                            .justify_end()
                            .text_color(rgb(expiry_color))
                            .child(days.map_or("No expiry".into(), |days| expiry(key, days, now))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .child(icon_button(eid("edit-key", index), "pencil", "Edit").on_click(
                                cx.listener(move |this, _, window, cx| this.open_key(Some(index), window, cx)),
                            ))
                            .child(icon_button(eid("remove-key", index), "trash", "Remove").on_click(cx.listener(
                                move |this, _, window, cx| this.confirm(Confirm::RemoveKey(index), window, cx),
                            ))),
                    )
                    .into_any_element()
            })
            .collect();
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            top_bar(icon("key", 16., c().muted), "Keys", Some("Shared by all your games".into()))
                .child(div().flex_1())
                .child(
                    pill("add-key", "Add key", Pill::Outline, Some("plus"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_key(None, window, cx))),
                ),
        )
        .child(
            body("keys").child(
                column()
                    .child(h1("Keys"))
                    .child(
                        muted("Open Cloud keys are only credentials. One key can reach many games, and each game's Rules decide what agents may do with it. Agents never see a key.")
                            .mt(px(4.)),
                    )
                    .child(div().mt(px(24.)).child(if rows.is_empty() {
                        empty(
                            "No keys yet. Add one from Creator Hub so agents can use Open Cloud.",
                            Some(
                                pill("empty-add-key", "Add key", Pill::Primary, Some("plus"))
                                    .on_click(cx.listener(|this, _, window, cx| this.open_key(None, window, cx))),
                            ),
                        )
                    } else {
                        card(rows)
                    }))
                    .child(h2("Expiry"))
                    .child(card([setting(
                        "Warn before a key expires",
                        Some("Keys this close to expiring show in Overview."),
                        choice(view, "expiry", view.settings.expiry_warning, |s, v| s.expiry_warning = v, cx),
                    )
                    .into_any_element()])),
            ),
        )
        .into_any_element()
}

/// The game's rules: what agents may do to its live and test experience, and the key Hangar uses for each.
fn rules(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let mut rows = vec![
        card_row()
            .py(px(8.))
            .min_h(px(36.))
            .text_size(TEXT_SM)
            .text_color(rgb(c().muted))
            .child(div().flex_1().child("Action"))
            .children(Env::ALL.map(|env| div().w(px(176.)).flex().justify_center().child(env.label())))
            .into_any_element(),
    ];
    for (action_index, action) in Action::ALL.into_iter().enumerate() {
        let mut row = card_row().py(px(7.)).min_h(px(40.)).child(div().flex_1().child(action.label()));
        for (env_index, env) in Env::ALL.into_iter().enumerate() {
            let current = Rule::ALL.iter().position(|r| *r == workspace.rules.get(env, action));
            let key = format!("rule-{action_index}-{env_index}");
            let items = Rule::ALL.into_iter().enumerate().map(|(rule_index, rule)| {
                let id = (action_index * 10 + env_index) * 10 + rule_index;
                let key = key.clone();
                segment(eid("rule", id), rule.label(), current == Some(rule_index)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.slide_from(key.clone(), current);
                        this.set_rule(env, action, rule, cx)
                    },
                ))
            });
            let track = segmented(key.clone(), items, current, view.slid(&key));
            row = row.child(div().w(px(176.)).flex().justify_center().child(track));
        }
        rows.push(row.into_any_element());
    }

    let used: Vec<AnyElement> = Env::ALL
        .into_iter()
        .map(|env| {
            let experience = workspace.experience(env);
            let key = experience.and_then(|e| pick_key(&view.account.keys, e.universe_id, now));
            card_row()
                .child(div().w(px(60.)).font_weight(FontWeight::MEDIUM).child(env.label()))
                .child(
                    mono(experience.map_or("Not set".into(), |e| e.universe_id.to_string())).text_color(rgb(c().muted)),
                )
                .child(div().flex_1())
                .child(match key {
                    Some(key) => div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon("key", 14., c().muted))
                        .child(key.name.clone()),
                    None => div().text_color(rgb(c().red)).child("No key reaches it"),
                })
                .into_any_element()
        })
        .collect();

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon("shield", 16., c().muted), "Rules", Some(workspace.name.clone())))
        .child(
            body("rules").child(
                column()
                    .child(h1("Rules"))
                    .child(
                        muted("What agents may do to this game. Ask puts an approval in your Inbox; you can allow once or for the session.")
                            .mt(px(4.)),
                    )
                    .child(div().mt(px(24.)).child(card(rows)))
                    .child(h2("Keys used"))
                    .child(card(used)),
            ),
        )
        .into_any_element()
}

fn skills(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    if workspace.folder.is_none() {
        return div()
            .flex()
            .flex_col()
            .size_full()
            .child(top_bar(icon("book", 16., c().muted), "Skills", None))
            .child(
                body("skills").child(
                    column()
                        .child(h1("Skills"))
                        .child(
                            muted("Skills live in the game's repo, in .hangar/skills. Set the game folder first.")
                                .mt(px(4.)),
                        )
                        .child(
                            div().mt(px(16.)).flex().child(
                                pill("skills-game", "Set game folder", Pill::Outline, Some("folder"))
                                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Game, cx))),
                            ),
                        ),
                ),
            )
            .into_any_element();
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
                let role = if role.is_empty() { "No role".to_string() } else { role.clone() };
                roles.push(row.child(tag(role)).into_any_element());
            }
        }
    }
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top_bar(icon("book", 16., c().muted), "Skills", None).child(div().flex_1()).child(
            pill("add-skill", "Add skill", Pill::Outline, Some("plus")).on_click(cx.listener(|this, _, _, cx| {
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
            })),
        ))
        .child(
            body("skills").child(
                column()
                    .child(h1("Skills"))
                    .child(
                        muted("General skills go to every agent. Role skills go to agents working in that role. Each is a file in the game's .hangar/skills.")
                            .mt(px(4.)),
                    )
                    .child(h2("General"))
                    .child(if general.is_empty() { muted("No general skills.") } else { card(general) })
                    .child(h2("Roles"))
                    .child(if roles.is_empty() { muted("No role skills.") } else { card(roles) }),
            ),
        )
        .into_any_element()
}

/// One skill, edited in place; every change saves as it is typed.
fn skill(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> AnyElement {
    let skill = &view.workspace().skills[index];
    let general = skill.kind == SkillKind::General;
    let top = top_bar(icon("book", 16., c().muted), "Skills", Some(skill_name(skill))).child(div().flex_1()).child(
        pill("delete-skill", "Delete", Pill::Danger, Some("trash"))
            .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::DeleteSkill(index), window, cx))),
    );
    let Some(editor) = &view.skill_editor else {
        return div().flex().flex_col().size_full().child(top).into_any_element();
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
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top)
        .child(
            body("skill").child(
                column()
                    .gap(px(18.))
                    .child(labeled("Name", field(&editor.name)))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap(px(12.))
                            .child(labeled("Given to", kind))
                            .when(!general, |d| d.child(labeled("Role", field(&editor.role)).flex_1())),
                    )
                    .child(labeled("Summary", field(&editor.summary)))
                    .child(labeled("Instructions", text_area(&editor.body, 320.)))
                    .child(muted("Saved to the game's repo as you type.").text_size(TEXT_SM)),
            ),
        )
        .into_any_element()
}

/// The game: its live and test experiences, its folder, and a way to delete it.
fn game(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let workspace = view.workspace();
    let current = view.current;
    let only = view.account.workspaces.len() == 1;
    let universe = |env: Env| {
        mono(workspace.experience(env).map_or("Not set".into(), |e| e.universe_id.to_string()))
            .text_color(rgb(c().muted))
    };
    let delete = pill("delete-workspace", "Delete game", Pill::Danger, Some("trash"));
    let delete = if only {
        disabled(delete).tooltip(tip("Your only game can't be deleted"))
    } else {
        delete.on_click(
            cx.listener(move |this, _, window, cx| this.confirm(Confirm::DeleteWorkspace(current), window, cx)),
        )
    };
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            top_bar(icon("gamepad", 16., c().muted), "Game", None).child(div().flex_1()).child(
                pill("edit-game", "Edit", Pill::Outline, Some("pencil"))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_workspace(Some(current), window, cx))),
            ),
        )
        .child(
            body("game").child(
                column()
                    .child(h1(workspace.name.clone()))
                    .child(
                        muted("The live experience players use, and a test copy agents can work on freely.").mt(px(4.)),
                    )
                    .child(
                        div().mt(px(24.)).child(card([
                            setting("Live universe", None, universe(Env::Live)).into_any_element(),
                            setting("Test universe", None, universe(Env::Test)).into_any_element(),
                            setting(
                                "Game folder",
                                Some("The game's repo. Skills live in its .hangar/skills."),
                                folder_row(workspace.folder.as_ref(), FolderFor::Game, "Not set", cx).max_w(px(420.)),
                            )
                            .into_any_element(),
                        ])),
                    )
                    .child(h2("Delete"))
                    .child(card([setting(
                        "Delete this game",
                        Some("Its places, rules, skills and agents leave Hangar. Nothing changes on Roblox."),
                        delete,
                    )
                    .into_any_element()])),
            ),
        )
        .into_any_element()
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
        let copied = view.copied == Some(client);
        card_row()
            .child(div().w(px(96.)).flex_shrink_0().font_weight(FontWeight::MEDIUM).child(client))
            .child(mono(line.clone()).flex_1().min_w_0().text_color(rgb(c().muted)))
            .child(
                pill(eid("copy-setup", cli.len()), if copied { "Copied" } else { "Copy" }, Pill::Outline, Some("copy"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
                        this.copied = Some(client);
                        cx.notify();
                    })),
            )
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
    let mut page = column().child(h1(section.label()));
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
            page = page.child(h2("Theme")).child(card(themes)).child(h2("Sidebar")).child(card([setting(
                "Hide finished agents",
                Some("Done and ended agents leave the sidebar. They stay in Overview and Activity."),
                toggle(view, "hide-finished", s.hide_finished, |s, on| s.hide_finished = on, cx),
            )
            .into_any_element()]));
        }
        Section::Agents => {
            page = page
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
                .child(h2("Studio bridge"))
                .child(bridge(view, cx))
                .child(h2("Approvals"))
                .child(card([setting(
                    "When nobody answers",
                    Some("An agent still waiting is denied after this long. One no agent waits on stays open."),
                    choice(view, "unanswered", s.unanswered, |s, v| s.unanswered = v, cx),
                )
                .into_any_element()]))
                .child(h2("Connect an agent"))
                .child(connect(view, cx));
        }
        Section::Notifications => {
            let n = &s.notify;
            page = page
                .child(muted("Windows notifications, shown while Hangar is not in front.").mt(px(4.)))
                .child(h2("Notify me when"))
                .child(card([
                    setting(
                        "An agent asks for approval",
                        None,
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
            page = page.child(h2("Data")).child(card([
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
                .child(h2("Profile"))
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
            page = page.child(h2("Hangar")).child(card([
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

//! The agent page: the task as a document (goal, summary, timeline) beside a 300px panel of its
//! properties, session allowances, actions and Studio's Output; and the read-only diff sheet its
//! changed files open.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{Agent, AgentId, ApprovalState, Command, EventKind, Level, Status, Studio, SyncState, ago};

use crate::forms::Confirm;
use crate::menu::MenuKind;
use crate::overview::{approval_card, entries, event_row, finished, line_of, link, place_label, plain, rich};
use crate::pages::top_bar;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, TITLE_BAR, eid};

/// The read-only diff of one changed file, floating over the window.
pub struct DiffSheet {
    pub agent: AgentId,
    pub files: Vec<String>,
    pub selected: usize,
    /// Numbers the requests to the host, so a late answer for another file is dropped.
    pub request: u64,
    /// The diff once the host answered, or why it could not.
    pub diff: Option<Result<String, String>>,
    /// The file on disk, from the host's answer, for Open in editor.
    pub path: Option<PathBuf>,
}

/// "14 min", "2 h 5 min": how long something took.
fn span(duration: Duration) -> String {
    let mins = duration.as_secs() / 60;
    match mins {
        0 => format!("{} s", duration.as_secs()),
        1..60 => format!("{mins} min"),
        _ if mins.is_multiple_of(60) => format!("{} h", mins / 60),
        _ => format!("{} h {} min", mins / 60, mins % 60),
    }
}

/// What the agent did in a line of numbers: files changed with lines added and removed (its latest
/// change counts, as its working copy's diff), playtests, and how long it has worked.
fn summary(agent: &Agent, now: SystemTime) -> Option<Div> {
    let started = agent.events.iter().find(|e| matches!(e.kind, EventKind::Started))?.at;
    let end = if agent.live() { now } else { agent.events.last().map_or(now, |e| e.at) };
    let changed = agent.events.iter().rev().find_map(|e| match &e.kind {
        EventKind::Changed { files, added, removed } => Some((files.len(), *added, *removed)),
        _ => None,
    });
    let playtests = agent.events.iter().filter(|e| matches!(e.kind, EventKind::Playtest { .. })).count();
    let stat = |value: String, label: &'static str| {
        div().flex().items_baseline().gap(px(5.)).child(row_title(value)).child(meta(label))
    };
    let (files, added, removed) = changed.unwrap_or_default();
    Some(
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_x(px(20.))
            .gap_y(px(6.))
            .mt(px(16.))
            .child(stat(files.to_string(), if files == 1 { "file" } else { "files" }))
            .when(changed.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(div().text_color(rgb(c().green)).child(format!("+{added}")))
                        .child(div().text_color(rgb(c().red)).child(format!("-{removed}"))),
                )
            })
            .child(stat(playtests.to_string(), if playtests == 1 { "playtest" } else { "playtests" }))
            .child(stat(span(end.duration_since(started).unwrap_or_default()), "working")),
    )
}

/// The agent's timeline: each entry on one rail, cards indented to the text, runs of repetitive
/// events folded until clicked open.
fn timeline(view: &Hangar, index: usize, now: SystemTime, cx: &mut Context<Hangar>) -> Div {
    let agent = &view.workspace().agents[index];
    let top = view.top_approval();
    let mut rows = div()
        .relative()
        .flex()
        .flex_col()
        .child(div().absolute().left(px(6.5)).top(px(15.)).bottom(px(15.)).w(px(1.)).bg(rgb(c().border_2)));
    for range in entries(&agent.events) {
        let first = range.start;
        if range.len() > 1 {
            let open = view.unfolded.contains(&(agent.id, first));
            let last = &agent.events[range.end - 1];
            let line = line_of(agent, &agent.events[first]);
            let what = match &agent.events[first].kind {
                EventKind::StudioTool { .. } => "Used Studio tools",
                _ => "Ran Luau in Studio",
            };
            let mut tools: Vec<&str> = Vec::new();
            for event in &agent.events[range.clone()] {
                if let EventKind::StudioTool { tool } = &event.kind
                    && !tools.contains(&tool.as_str())
                {
                    tools.push(tool);
                }
            }
            let (id, count) = (agent.id, range.len());
            let head = div()
                .id(eid("run", first))
                .flex()
                .gap(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.unfolded.remove(&(id, first)) {
                        this.unfolded.insert((id, first));
                    }
                    cx.notify();
                }))
                .child(rich(&[(what.to_string(), true), (format!(" {count} times"), false)]))
                .when(!tools.is_empty(), |d| d.child(meta(tools.join(", ")).text_color(rgb(c().faint)).truncate()))
                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint).mt(px(3.)));
            rows = rows.child(event_row(line.icon, line.color, head, Some(ago(last.at, now))));
            if open {
                for event in range {
                    rows = rows.child(entry(view, index, event, top, now, cx));
                }
            }
        } else {
            rows = rows.child(entry(view, index, first, top, now, cx));
        }
    }
    rows
}

/// One event in the timeline, settling in when it just arrived.
fn entry(
    view: &Hangar,
    index: usize,
    event: usize,
    top: Option<(usize, usize, usize)>,
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> AnyElement {
    let agent = &view.workspace().agents[index];
    let e = &agent.events[event];
    let at = Some(ago(e.at, now));
    let row = match &e.kind {
        EventKind::Approval(approval) if approval.state == ApprovalState::Pending => {
            let at = (view.current, index, event);
            let card = approval_card(view, at, None, top == Some(at), false, now, cx);
            event_row("shield", c().orange, card.my(px(4.)), None)
        }
        EventKind::Changed { files, added, removed } => {
            let line = line_of(agent, e);
            let names = files.iter().enumerate().map(|(i, file)| {
                let files = files.clone();
                link(eid("changed-file", event * 1000 + i), file.clone())
                    .font_family(MONO)
                    .text_size(TEXT_SM)
                    .tooltip(tip("Show the diff"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_diff(index, files.clone(), i, window, cx)),
                    )
            });
            let card = card([
                card_row()
                    .min_h(px(38.))
                    .py(px(8.))
                    .child(row_title(plain(&line.parts)))
                    .child(div().text_color(rgb(c().green)).child(format!("+{added}")))
                    .child(div().text_color(rgb(c().red)).child(format!("-{removed}")))
                    .into_any_element(),
                card_row().flex_wrap().gap(px(12.)).min_h(px(38.)).py(px(8.)).children(names).into_any_element(),
            ]);
            event_row(line.icon, line.color, card.my(px(4.)), at)
        }
        EventKind::StudioWrote { files, skipped } => {
            let line = line_of(agent, e);
            let (id, open) = (agent.id, view.unfolded.contains(&(agent.id, event)));
            let head = card_row()
                .id(eid("wrote", event))
                .min_h(px(38.))
                .py(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.unfolded.remove(&(id, event)) {
                        this.unfolded.insert((id, event));
                    }
                    cx.notify();
                }))
                .child(rich(&line.parts))
                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint));
            let mut rows = vec![head.into_any_element()];
            if open {
                let lines = files
                    .iter()
                    .map(|f| meta(f.clone()).font_family(MONO).text_color(rgb(c().text)))
                    .chain(skipped.iter().map(|s| meta(s.clone()).text_color(rgb(c().orange))));
                rows.push(
                    card_row().flex_col().items_start().gap(px(4.)).py(px(8.)).children(lines).into_any_element(),
                );
            }
            event_row(line.icon, line.color, card(rows).my(px(4.)), at)
        }
        _ => {
            let line = line_of(agent, e);
            event_row(line.icon, line.color, rich(&line.parts), at)
        }
    };
    view.settle(agent.id, event, row.into_any_element())
}

/// A property row of the side panel: a 72px muted label, then the value.
fn prop_row(label: &'static str, value: impl IntoElement) -> Div {
    div().flex().items_center().gap(px(8.)).min_h(px(28.)).child(meta(label).w(px(72.)).flex_shrink_0()).child(
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(c().text))
            .child(value),
    )
}

/// A 22px outlined button for a property row, such as Studio's Show.
pub fn small(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(22.))
        .px(px(8.))
        .rounded(px(5.))
        .border_1()
        .border_color(rgb(c().border_2))
        .text_size(TEXT_SM)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().text))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(c().input)).border_color(rgb(c().edge)))
        .active(|s| s.bg(rgb(c().border_2)))
        .child(label)
}

/// The side panel: properties, what the user allowed for the session, the task's actions, Studio's
/// Output, and what ends or removes it at the bottom.
fn panel(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> Div {
    let workspace = view.workspace();
    let agent = &workspace.agents[index];
    let status = agent.status();
    let live = agent.live();
    // A lane syncs on its own, in its place's mode.
    let place = workspace.places.iter().find(|p| p.name == agent.place);
    let sync = match agent.lane {
        0 => place.map(|p| p.sync.clone()),
        lane => Some(
            view.studios
                .iter()
                .find(|s| s.workspace == workspace.id && s.place == agent.place && s.lane == lane)
                .map(|s| s.sync.clone())
                .unwrap_or_default(),
        ),
    };
    let sync = sync.zip(place.map(|p| p.mode.clone()));

    let mut props = div()
        .flex()
        .flex_col()
        .child(prop_row(
            "Status",
            div().flex().items_center().gap(px(6.)).child(view.glyph(index, status, 14.)).child(status_label(status)),
        ))
        .child(prop_row(
            "Agent",
            if agent.client.is_empty() {
                meta("Not claimed yet").text_color(rgb(c().faint))
            } else {
                div().child(agent.client.clone())
            },
        ))
        .child(prop_row(
            "Place",
            link("agent-place", place_label(agent))
                .text_color(rgb(c().text))
                .truncate()
                .on_click(cx.listener(|this, _, _, cx| this.go(Page::Places, cx))),
        ));
    if let Some((sync, mode)) = sync {
        let label = if sync.state == SyncState::Off { "Sync off".to_string() } else { sync_label(&sync, &mode) };
        props = props.child(prop_row(
            "Sync",
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .child(view.sync_dot(&agent.place, agent.lane, sync.state))
                .child(div().min_w_0().truncate().child(label)),
        ));
    }
    let (studio, lane, place_name) = (agent.studio, agent.lane, agent.place.clone());
    props = props.child(prop_row(
        "Studio",
        div()
            .flex()
            .flex_1()
            .items_center()
            .child(div().flex_1().child(match studio {
                Studio::Closed => "Closed",
                Studio::Hidden => "Hidden",
                Studio::Shown => "Shown",
            }))
            // Only a working lane has a Studio of its own to show.
            .when(live && lane > 0, |d| {
                d.child(small("toggle-studio", if studio == Studio::Shown { "Hide" } else { "Show" }).on_click(
                    cx.listener(move |this, _, _, cx| this.set_studio(place_name.clone(), lane, studio.toggled(), cx)),
                ))
            }),
    ));
    let skills = agent.skills.iter().enumerate().map(|(i, name)| {
        let found = workspace.skills.iter().position(|s| &s.name == name);
        let label = if i + 1 < agent.skills.len() { format!("{name},") } else { name.clone() };
        let skill = link(eid("agent-skill", i), label).text_color(rgb(c().text));
        match found {
            Some(skill_index) => skill
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Skill(skill_index), cx)))
                .into_any_element(),
            None => skill.cursor_default().into_any_element(),
        }
    });
    props = props.child(
        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .py(px(5.))
            .child(meta("Skills").w(px(72.)).flex_shrink_0().mt(px(1.)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_wrap()
                    .gap_x(px(5.))
                    .font_weight(FontWeight::MEDIUM)
                    .when(agent.skills.is_empty(), |d| d.child(meta("None").text_color(rgb(c().faint))))
                    .children(skills),
            ),
    );

    // What the user allowed for the rest of the session, each pair revocable.
    let id = agent.id;
    let allows = (live && !agent.session_allows.is_empty()).then(|| {
        div().flex().flex_col().mt(px(14.)).child(meta("Allowed for this session").mb(px(4.))).children(
            agent.session_allows.iter().enumerate().map(|(i, &(action, env))| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(28.))
                    .child(icon("shield", 14., c().green))
                    .child(div().flex_1().child(format!("{} · {}", action.label(), env.label().to_lowercase())))
                    .child(icon_button(eid("revoke-allow", i), "x", "Revoke").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.run(Command::RevokeAllow { workspace: this.workspace_id(), agent: id, action, env });
                            this.toast("Allowance revoked", cx);
                        },
                    )))
            }),
        )
    });

    let actions = match status {
        Status::Queued => {
            // What to tell an agent so it takes this task.
            let prompt = format!("Claim Hangar task {}", agent.id.0);
            Some(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .mt(px(16.))
                    .child(
                        pill("copy-prompt", "Copy prompt", Pill::Outline, Some("copy"))
                            .tooltip(tip("Copy a line that hands this task to an agent"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(prompt.clone()));
                                this.toast("Prompt copied", cx);
                            })),
                    )
                    .child(pill("edit-task", "Edit task", Pill::Outline, Some("pencil")).on_click(
                        cx.listener(move |this, _, window, cx| this.open_task_from(index, true, window, cx)),
                    )),
            )
        }
        status if finished(status) => Some(
            div().flex().mt(px(16.)).child(
                pill("run-again", "Run again", Pill::Outline, Some("play"))
                    .tooltip(tip("A new task with the same goal"))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_task_from(index, false, window, cx))),
            ),
        ),
        _ => None,
    };

    let output = (!agent.output.is_empty()).then(|| output(view, agent, cx));
    let open = output.is_some() && view.output_open;
    let end = if live {
        pill("end-session", "End session", Pill::Danger, Some("stop"))
            .tooltip(tip("Revoke its tools and close its Studio"))
            .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::EndSession(index), window, cx)))
    } else {
        pill(
            "remove-task",
            if status == Status::Queued { "Remove task" } else { "Remove" },
            Pill::Danger,
            Some("trash"),
        )
        .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::RemoveAgent(index), window, cx)))
    };
    div()
        .w(px(300.))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(rgb(c().border))
        .pl(px(24.))
        .pr(px(16.))
        .pt(px(20.))
        .pb(px(14.))
        .child(props)
        .children(allows)
        .children(actions)
        .children(output)
        .when(!open, |d| d.child(div().flex_1()))
        .child(div().flex().mt(px(12.)).pt(px(12.)).border_t_1().border_color(rgb(c().divider)).child(end))
}

/// Studio's Output for the agent's lane, docked in the panel: counts in its header, a filter for
/// warnings or errors, Copy all, and lines that unfold when clicked. It keeps to the newest line.
fn output(view: &Hangar, agent: &Agent, cx: &mut Context<Hangar>) -> Div {
    let open = view.output_open;
    let count = |level: Level| agent.output.iter().filter(|l| l.level == level).count();
    let (warnings, errors) = (count(Level::Warning), count(Level::Error));
    let mut counts = div().flex().gap(px(6.)).text_size(TEXT_SM);
    if errors > 0 {
        counts = counts.child(div().text_color(rgb(c().red)).child(if errors == 1 {
            "1 error".into()
        } else {
            format!("{errors} errors")
        }));
    }
    if warnings > 0 {
        counts = counts.child(div().text_color(rgb(c().yellow)).child(if warnings == 1 {
            "1 warn".into()
        } else {
            format!("{warnings} warn")
        }));
    }
    let text: String = agent.output.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    let header = div()
        .id("output-head")
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(30.))
        .cursor_pointer()
        .on_click(cx.listener(|this, _, _, cx| {
            this.output_open = !this.output_open;
            if this.output_open {
                this.output_scroll.scroll_to_bottom();
            }
            cx.notify();
        }))
        .child(icon("terminal", 14., c().muted))
        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child("Output"))
        .child(counts)
        .child(div().flex_1())
        .child(icon_button("output-copy", "copy", "Copy all").on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            this.toast("Output copied", cx);
        })))
        .child(icon(if open { "chevron-down" } else { "chevron-up" }, 14., c().muted));
    let drawer =
        div().flex().flex_col().mt(px(14.)).pt(px(8.)).border_t_1().border_color(rgb(c().divider)).child(header);
    if !open {
        return drawer;
    }
    let filters = [
        (None, "All", agent.output.len()),
        (Some(Level::Warning), "Warn", warnings),
        (Some(Level::Error), "Err", errors),
    ];
    let on = filters.iter().position(|(level, ..)| *level == view.output_filter);
    let filter = segmented(
        "output-filter",
        filters.into_iter().enumerate().map(|(i, (level, label, n))| {
            segment(eid("output-filter", i), format!("{label} {n}"), on == Some(i)).min_w(px(0.)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.slide_from("output-filter", on);
                    this.output_filter = level;
                    this.output_scroll.scroll_to_bottom();
                    cx.notify();
                },
            ))
        }),
        on,
        view.slid("output-filter"),
    );
    let now = SystemTime::now();
    let mut log = div()
        .id("output-log")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .mt(px(8.))
        .overflow_y_scroll()
        .track_scroll(&view.output_scroll)
        .font_family(MONO)
        .text_size(TEXT_SM)
        .line_height(px(19.));
    for (i, line) in agent.output.iter().enumerate() {
        if view.output_filter.is_some_and(|level| line.level != level) {
            continue;
        }
        let color = match line.level {
            Level::Output | Level::Info => c().text,
            Level::Warning => c().yellow,
            Level::Error => c().red,
        };
        let unfolded = view.output_lines.contains(&i);
        log = log.child(
            div()
                .id(eid("output-line", i))
                .flex()
                .gap(px(8.))
                .py(px(1.))
                .cursor_pointer()
                .rounded(px(4.))
                .hover(|s| s.bg(rgb(c().card_hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.output_lines.remove(&i) {
                        this.output_lines.insert(i);
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(c().faint))
                        .child(ago(line.at, now).trim_end_matches(" ago").to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(color))
                        .when(!unfolded, |d| d.truncate())
                        .child(line.text.clone()),
                ),
        );
    }
    drawer.flex_1().min_h_0().child(div().flex().child(filter)).child(log)
}

pub fn agent(view: &Hangar, index: usize, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let agent = &view.workspace().agents[index];
    let status = agent.status();
    let order = view.visible_agents();
    let position = order.iter().position(|&i| i == index).unwrap_or(0);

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
    let top = top_bar(view.glyph(index, status, 16.), agent.title.clone(), None)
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
        .child(div().mx(px(6.)).child(time(format!("{} / {}", position + 1, order.len()))))
        .child(nav("prev-agent", "arrow-up", view.agent_after(-1).unwrap_or(index), "Previous agent", "["))
        .child(nav("next-agent", "arrow-down", view.agent_after(1).unwrap_or(index), "Next agent", "]"));

    let doc = div()
        .id("agent-doc")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .pr(px(48.))
        .pt(px(28.))
        .pb(px(64.))
        .child(
            div()
                .flex()
                .flex_col()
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
                .children(summary(agent, now))
                .child(h2("Activity"))
                .child(timeline(view, index, now, cx)),
        );
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top)
        .child(div().flex().flex_1().min_h_0().justify_center().pl(px(48.)).child(
            div().flex().w_full().max_w(px(620. + 48. + 300.)).h_full().child(doc).child(panel(view, index, cx)),
        ))
        .into_any_element()
}

/// The diff sheet's body: a switcher between the changed files, then the diff with added lines
/// green and removed ones red.
pub fn diff_sheet(sheet: &DiffSheet, cx: &mut Context<Hangar>) -> Div {
    let file = sheet.files.get(sheet.selected).cloned().unwrap_or_default();
    let tabs = (sheet.files.len() > 1).then(|| {
        div().flex().flex_wrap().gap(px(4.)).px(px(16.)).pb(px(10.)).children(sheet.files.iter().enumerate().map(
            |(i, name)| {
                let on = i == sheet.selected;
                div()
                    .id(eid("diff-file", i))
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .font_family(MONO)
                    .text_size(TEXT_SM)
                    .cursor_pointer()
                    .text_color(rgb(if on { c().title } else { c().muted }))
                    .when(on, |d| d.bg(rgb(c().input)))
                    .when(!on, |d| d.hover(|s| s.bg(rgb(c().card_hover))))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_diff(i, cx)))
                    .child(name.clone())
            },
        ))
    });
    let body = match &sheet.diff {
        None => meta("Reading the diff").px(px(16.)).py(px(14.)),
        Some(Err(error)) => meta(error.clone()).text_color(rgb(c().red)).px(px(16.)).py(px(14.)),
        Some(Ok(diff)) if diff.trim().is_empty() => meta("No changes in this file now.").px(px(16.)).py(px(14.)),
        Some(Ok(diff)) => {
            let mut lines =
                div().flex().flex_col().py(px(8.)).font_family(MONO).text_size(TEXT_SM).line_height(px(19.));
            // Git's header lines say what the switcher already does.
            for line in diff.lines().skip_while(|l| !l.starts_with("@@")) {
                let (color, bg) = match line.as_bytes().first() {
                    Some(b'+') => (c().green, Some(c().card)),
                    Some(b'-') => (c().red, Some(c().card)),
                    Some(b'@') => (c().faint, None),
                    _ => (c().text, None),
                };
                lines = lines.child(
                    div()
                        .px(px(16.))
                        .min_h(px(19.))
                        .text_color(rgb(color))
                        .when_some(bg, |d, bg| d.bg(rgb(bg)))
                        .child(line.replace('\t', "    ")),
                );
            }
            lines
        }
    };
    div()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(16.))
                .pt(px(14.))
                .pb(px(10.))
                .child(icon("file", 16., c().muted))
                .child(div().flex_1().min_w_0().truncate().font_family(MONO).text_color(rgb(c().title)).child(file))
                .children(sheet.path.clone().map(|path| {
                    pill("diff-open", "Open in editor", Pill::Outline, Some("pencil"))
                        .on_click(move |_, _, cx| cx.open_with_system(&path))
                }))
                .child(time("Esc"))
                .child(
                    icon_button("diff-close", "x", "Close")
                        .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
                ),
        )
        .children(tabs)
        .child(
            div()
                .id("diff-body")
                .max_h(px(520.))
                .pb(px(8.))
                .overflow_y_scroll()
                .border_t_1()
                .border_color(rgb(c().border_2))
                .child(body),
        )
}

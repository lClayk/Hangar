//! The agent page: a session's task, or the session until it names one, as a document (goal,
//! summary, what it changed in Studio, timeline) beside a 300px panel of its properties, session
//! allowances and Studio's Output; and the read-only diff sheet its changed files open.

use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::changes::{shown_value, summary as change_summary};
use hangar_core::{
    Agent, AgentId, ApprovalState, ChangeOp, Command, EventKind, Level, Studio, StudioChange, SyncState, ago,
};

use crate::forms::Confirm;
use crate::ipc::ToHost;
use crate::menu::{MenuKind, menu_button, under};
use crate::overview::{approval_card, entries, event_row, line_of, link, place_label, plain, rich};
use crate::pages::top_bar;
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, Page, eid};

/// The read-only diff of one changed file, floating over the window.
pub struct DiffSheet {
    pub agent: AgentId,
    pub files: Vec<String>,
    /// The file the switcher has picked.
    pub selected: usize,
    /// Numbers the requests to the host, so a late answer for another file is dropped.
    pub request: u64,
    /// Each file's diff and its path on disk (for Open in editor) once the host answered, by index
    /// into `files`. Switching back to a file shows it at once while it is read again.
    pub loaded: HashMap<usize, (FileDiff, Option<PathBuf>)>,
    /// The file whose diff the body shows: `selected` once it has loaded, until then the one
    /// shown before, so a switch never blanks or resizes the sheet.
    pub shown: usize,
}

/// What the host found for one file's diff.
#[derive(Clone)]
pub enum FileDiff {
    /// Git's diff against HEAD; empty when the file has no changes now.
    Text(String),
    /// The folder has no git history to compare with.
    NoHistory,
    /// Reading it failed, in a line.
    Failed(String),
}

impl FileDiff {
    /// The host's answer: a diff, None outside a git repository, or an error, which reads as its
    /// first line without git's "fatal:".
    pub fn from_answer(result: Result<Option<String>, String>) -> FileDiff {
        match result {
            Ok(Some(text)) => FileDiff::Text(text),
            Ok(None) => FileDiff::NoHistory,
            Err(error) => {
                let line = error.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Could not read the diff");
                let line = line.trim_start_matches("fatal:").trim_start_matches("error:").trim();
                FileDiff::Failed(line.trim_end_matches('.').to_string())
            }
        }
    }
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
/// change counts, as its working copy's diff), playtests, and how long it has worked. Counts that
/// are zero are left out.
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
    // Only what happened: no "0 files" or "0 playtests".
    Some(
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_x(px(20.))
            .gap_y(px(6.))
            .mt(px(16.))
            .when_some(changed, |d, (files, added, removed)| {
                d.child(stat(files.to_string(), if files == 1 { "file" } else { "files" })).child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(div().text_color(rgb(c().green)).child(format!("+{added}")))
                        .child(div().text_color(rgb(c().red)).child(format!("-{removed}"))),
                )
            })
            .when(playtests > 0, |d| {
                d.child(stat(playtests.to_string(), if playtests == 1 { "playtest" } else { "playtests" }))
            })
            .child(stat(span(end.duration_since(started).unwrap_or_default()), "working")),
    )
}

/// Studio changes listed before "Show older" unfolds the rest.
const RECENT_CHANGES: usize = 10;
/// The `unfolded` key under an agent that shows all its Studio changes.
const ALL_CHANGES: usize = usize::MAX;

/// What the agent changed in Studio through its tools: a line summing up what still stands, with
/// Revert all, then one row per tool call, newest first, unfolding to before and after values, each
/// revertible while its lane's Studio runs. Luau runs are counted, not listed: Hangar cannot see
/// what they changed. None when its tools changed nothing.
fn studio_changes(view: &Hangar, index: usize, now: SystemTime, cx: &mut Context<Hangar>) -> Option<Div> {
    let agent = &view.workspace().agents[index];
    let changes: Vec<(usize, SystemTime, &StudioChange)> = agent
        .events
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, e)| match &e.kind {
            EventKind::StudioTool { change: Some(change), .. } => Some((i, e.at, change)),
            _ => None,
        })
        .collect();
    if changes.is_empty() {
        return None;
    }
    let id = agent.id;
    let standing: Vec<String> = changes.iter().filter(|(.., c)| !c.reverted).map(|(.., c)| c.id.clone()).collect();
    // Its session's Studio reverts them, after the task finished too; one revert at a time.
    let live = agent.connected;
    let reverting = view.reverting.contains(&id);
    let luau = agent.events.iter().filter(|e| matches!(e.kind, EventKind::RanLuau { error: None, .. })).count();
    // While any row has Revert or Reverted, every row keeps that column, so the times line up.
    let actions = live || changes.iter().any(|(.., c)| c.reverted);

    let head = div()
        .flex()
        .items_center()
        .mt(px(32.))
        .mb(px(4.))
        .child(h2_count("Studio changes", changes.len()).mt_0().mb_0())
        .child(div().flex_1())
        .when(live && standing.len() > 1, |d| {
            let ids = standing.clone();
            d.child(match reverting {
                true => button_sm("revert-all", "Reverting", Tone::Off),
                false => button_sm("revert-all", "Revert all", Tone::Secondary)
                    .tip(tip("Take back every change below in one undo step in Studio"))
                    .on_click(cx.listener(move |this, _, _, cx| this.revert_studio(id, ids.clone(), cx))),
            })
        });
    let line = match standing.len() {
        0 => "All reverted".to_string(),
        _ => change_summary(changes.iter().filter(|(.., c)| !c.reverted).map(|(.., c)| *c)),
    };

    let all = view.unfolded.contains(&(id, ALL_CHANGES));
    let shown = if all { changes.len() } else { changes.len().min(RECENT_CHANGES) };
    let mut rows: Vec<AnyElement> = Vec::new();
    for &(event, at, change) in &changes[..shown] {
        let open = view.unfolded.contains(&(id, event));
        let action = if change.reverted {
            tag("Reverted").into_any_element()
        } else if live && reverting {
            button_sm(eid("revert", event), "Revert", Tone::Off).into_any_element()
        } else if live {
            let ids = vec![change.id.clone()];
            button_sm(eid("revert", event), "Revert", Tone::Ghost)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.revert_studio(id, ids.clone(), cx);
                }))
                .into_any_element()
        } else {
            div().into_any_element()
        };
        let head = hover_fill(card_row().id(eid("studio-change", event)), c().lift, c().lift_press)
            .rounded(px(8.))
            .min_h(px(38.))
            .py(px(6.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.unfolded.remove(&(id, event)) {
                    this.unfolded.insert((id, event));
                }
                cx.notify();
            }))
            .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(if change.reverted { c().faint } else { c().text }))
                    .child(change_summary([change])),
            )
            .child(time(ago(at, now)))
            .when(actions, |d| d.child(div().flex_shrink_0().min_w(px(64.)).flex().justify_end().child(action)));
        rows.push(head.into_any_element());
        if open {
            let mut ops = div().flex().flex_col().gap(px(4.)).px(px(16.)).pt(px(2.)).pb(px(10.)).pl(px(40.));
            for op in &change.ops {
                ops = ops.child(op_line(op));
            }
            if change.more > 0 {
                ops = ops.child(meta(format!("{} more not listed", change.more)).text_color(rgb(c().faint)));
            }
            rows.push(ops.into_any_element());
        }
    }
    if changes.len() > shown {
        let older = changes.len() - shown;
        rows.push(
            hover_fill(card_row().id("studio-changes-older"), c().lift, c().lift_press)
                .rounded(px(8.))
                .min_h(px(34.))
                .py(px(6.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.unfolded.insert((id, ALL_CHANGES));
                    cx.notify();
                }))
                .child(meta(format!("Show {older} older")))
                .into_any_element(),
        );
    }
    let mut notes = Vec::new();
    if !live && !standing.is_empty() {
        notes.push("Its session ended, so these can no longer be reverted from Hangar.".to_string());
    }
    if luau > 0 {
        let times = if luau == 1 { "once".to_string() } else { format!("{luau} times") };
        notes.push(format!("It also ran Luau {times}; Hangar can't see what Luau changes, so they aren't listed."));
    }
    Some(
        div()
            .flex()
            .flex_col()
            .child(head)
            .child(meta(line).mb(px(12.)))
            .child(card(rows))
            .children(notes.into_iter().map(|note| meta(note).mt(px(8.)).text_color(rgb(c().faint)))),
    )
}

/// One thing a change did, as a line under it: what, where, and before and after for a value. A
/// long path or value wraps.
fn op_line(op: &ChangeOp) -> Div {
    let (glyph, color, detail) = match op {
        ChangeOp::Created { class, count, .. } => {
            let more = if *count > 1 { format!(", {count} instances") } else { String::new() };
            ("plus", c().green, format!("Created {class}{more}"))
        }
        ChangeOp::Removed { class, .. } => ("minus", c().red, format!("Removed {class}")),
        ChangeOp::Moved { from, .. } => ("pencil", c().muted, format!("Moved from {from}")),
        ChangeOp::Set { name, before, after, .. } => {
            ("pencil", c().muted, format!("{name}: {} \u{2192} {}", shown_value(before), shown_value(after)))
        }
        ChangeOp::Source { .. } => ("pencil", c().muted, "Edited its source".to_string()),
    };
    div().flex().items_start().gap(px(8.)).child(icon(glyph, 12., color).mt(px(3.)).flex_shrink_0()).child(
        div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .gap_x(px(8.))
            .child(mono(op.path().to_string()).min_w_0().text_color(rgb(c().text)))
            .child(meta(detail).min_w_0()),
    )
}

impl Hangar {
    /// Asks the host to revert the agent's Studio changes `ids`; its answer is a toast, or the
    /// notice banner saying why nothing was reverted. Its buttons wait for that answer.
    pub fn revert_studio(&mut self, agent: AgentId, ids: Vec<String>, cx: &mut Context<Hangar>) {
        let workspace = self.workspace_id();
        self.reverting.insert(agent);
        self.link.send(&ToHost::Revert { workspace, agent, changes: ids });
        cx.notify();
    }
}

/// How many of the timeline's newest entries show at first, and how many more each "Show earlier"
/// adds.
pub const TIMELINE_PAGE: usize = 200;

/// The agent page's timeline as its list draws it: `prepare_timeline` once per frame. The list's
/// first item is the page's head (title, goal, summary, Studio changes), then "Show earlier" while
/// entries are left out, then the entries.
#[derive(Default)]
pub struct TimelineRows {
    agent: Option<AgentId>,
    /// Entries left out before the first shown.
    earlier: usize,
    /// The entries shown, newest last, each a range of the agent's events (see `entries`).
    entries: Vec<Range<usize>>,
    /// The approval Ctrl+Shift+A and D answer (`Hangar::top_approval`).
    top: Option<(usize, usize, usize)>,
}

impl Hangar {
    /// Brings the open agent's timeline list up to date. Another agent starts at the top; for the
    /// same one, the entries in view stay put as new ones come and old ones leave the page.
    pub fn prepare_timeline(&mut self) {
        let Page::Agent(id) = self.page else { return };
        let Some(agent) = self.workspace().agents.iter().find(|a| a.id == id) else { return };
        let all = entries(&agent.events);
        let earlier = all.len().saturating_sub(self.timeline_shown);
        let shown: Vec<Range<usize>> = all.into_iter().skip(earlier).collect();
        let (list, old) = (&self.timeline_list, &self.timeline_rows);
        let (had, has) = (usize::from(old.earlier > 0), usize::from(earlier > 0));
        if old.agent != Some(id) {
            list.reset(1 + has + shown.len());
        } else {
            list.splice(1..1 + had, has);
            sync_list(list, 1 + has, &old.entries, &shown);
        }
        self.timeline_rows = TimelineRows { agent: Some(id), earlier, entries: shown, top: self.top_approval() };
    }

    /// Forgets the timeline list, so the agent page opens at the top next time.
    pub fn forget_timeline(&mut self) {
        self.timeline_rows = TimelineRows::default();
    }

    /// Item `item` of the timeline list of agent `index`: the head, "Show earlier", or an entry on
    /// the rail, a run of repetitive events folded until clicked open.
    fn timeline_item(&mut self, index: usize, item: usize, cx: &mut Context<Hangar>) -> AnyElement {
        let now = SystemTime::now();
        let Some(row) = item.checked_sub(1) else {
            return div().flex().flex_col().max_w(px(620.)).child(doc_head(self, index, now, cx)).into_any_element();
        };
        // The rows on the rail: "Show earlier" while entries are left out, then the entries.
        let rows = &self.timeline_rows;
        let (earlier, link) = (rows.earlier, usize::from(rows.earlier > 0));
        let content = match row.checked_sub(link) {
            Some(at) => match rows.entries.get(at) {
                Some(range) => timeline_entry(self, index, range.clone(), rows.top, now, cx),
                None => return div().into_any_element(),
            },
            None => {
                let more = div()
                    .id("timeline-earlier")
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(c().text)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.timeline_shown += TIMELINE_PAGE;
                        cx.notify();
                    }))
                    .child(format!("Show {} earlier of {earlier}", earlier.min(TIMELINE_PAGE)));
                event_row("chevron-up", c().faint, more, None).into_any_element()
            }
        };
        // The rail runs behind the rows, from the first row's icon to the last's.
        let last = (link + rows.entries.len()).saturating_sub(1);
        let rail = div()
            .absolute()
            .left(px(6.5))
            .top(px(if row == 0 { 15. } else { 0. }))
            .bottom(px(if row == last { 15. } else { 0. }))
            .w(px(1.))
            .bg(rgb(c().border_2));
        div().relative().max_w(px(620.)).child(rail).child(content).into_any_element()
    }
}

/// One timeline entry of agent `index`: an event, or a folded run of them.
fn timeline_entry(
    view: &Hangar,
    index: usize,
    range: Range<usize>,
    top: Option<(usize, usize, usize)>,
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> AnyElement {
    let agent = &view.workspace().agents[index];
    let first = range.start;
    if range.len() == 1 {
        return entry(view, index, first, top, now, cx);
    }
    let open = view.unfolded.contains(&(agent.id, first));
    let last = &agent.events[range.end - 1];
    let line = line_of(agent, &agent.events[first]);
    let what = match &agent.events[first].kind {
        EventKind::StudioTool { .. } => "Used Studio tools",
        _ => "Ran Luau in Studio",
    };
    let mut tools: Vec<&str> = Vec::new();
    for event in &agent.events[range.clone()] {
        if let EventKind::StudioTool { tool, .. } = &event.kind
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
        .hover(|s| s.text_color(rgb(c().text)))
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.unfolded.remove(&(id, first)) {
                this.unfolded.insert((id, first));
            }
            cx.notify();
        }))
        .child(rich(&[(what.to_string(), true), (format!(" {count} times"), false)]))
        .when(!tools.is_empty(), |d| d.child(meta(tools.join(", ")).text_color(rgb(c().faint)).min_w_0().truncate()))
        .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint).mt(px(3.)));
    let run = div().flex().flex_col().child(event_row(line.icon, line.color, head, Some(ago(last.at, now))));
    match open {
        true => run.children(range.map(|event| entry(view, index, event, top, now, cx))).into_any_element(),
        false => run.into_any_element(),
    }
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
        // The file names stay folded until the card is opened: a long run lists dozens.
        EventKind::Changed { files, added, removed } => {
            let line = line_of(agent, e);
            let (id, open) = (agent.id, view.unfolded.contains(&(agent.id, event)));
            let head = hover_fill(card_row().id(eid("changed", event)), c().lift, c().lift_press)
                .rounded(px(8.))
                .min_h(px(38.))
                .py(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.unfolded.remove(&(id, event)) {
                        this.unfolded.insert((id, event));
                    }
                    cx.notify();
                }))
                .child(row_title(plain(&line.parts)))
                .child(div().text_color(rgb(c().green)).child(format!("+{added}")))
                .child(div().text_color(rgb(c().red)).child(format!("-{removed}")))
                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint));
            let mut rows = vec![head.into_any_element()];
            // A path too long for the card wraps instead of running past its edge.
            let names = files.iter().enumerate().map(|(i, file)| {
                let files = files.clone();
                link(eid("changed-file", event * 1000 + i), file.clone())
                    .flex_shrink(1.)
                    .min_w_0()
                    .font_family(MONO)
                    .text_size(TEXT_SM)
                    .tip(tip("Show the diff"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_diff(index, files.clone(), i, window, cx)),
                    )
            });
            if open {
                rows.push(
                    card_row().flex_wrap().gap(px(12.)).min_h(px(38.)).py(px(8.)).children(names).into_any_element(),
                );
            }
            event_row(line.icon, line.color, card(rows).my(px(4.)), at)
        }
        EventKind::StudioWrote { files, skipped } => {
            let line = line_of(agent, e);
            let (id, open) = (agent.id, view.unfolded.contains(&(agent.id, event)));
            let head = hover_fill(card_row().id(eid("wrote", event)), c().lift, c().lift_press)
                .rounded(px(8.))
                .min_h(px(38.))
                .py(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.unfolded.remove(&(id, event)) {
                        this.unfolded.insert((id, event));
                    }
                    cx.notify();
                }))
                .child(div().min_w_0().child(rich(&line.parts)))
                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint));
            let mut rows = vec![head.into_any_element()];
            if open {
                let lines = files
                    .iter()
                    .map(|f| meta(f.clone()).w_full().font_family(MONO).text_color(rgb(c().text)))
                    .chain(skipped.iter().map(|s| meta(s.clone()).w_full().text_color(rgb(c().orange))));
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
pub fn prop_row(label: &'static str, value: impl IntoElement) -> Div {
    div().flex().items_center().gap(px(8.)).min_h(px(30.)).child(meta(label).w(px(72.)).flex_shrink_0()).child(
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

/// The side panel: properties, what the user allowed for the session, Studio's Output, and what
/// ends or removes it at the bottom.
fn panel(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> Div {
    let workspace = view.workspace();
    let agent = &workspace.agents[index];
    let status = agent.status();
    let live = agent.live();
    // Its session goes on after a finished task, with its lane's Studio and allowances.
    let connected = agent.connected;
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
        .child(prop_row("Agent", div().min_w_0().truncate().child(agent.client.clone())))
        .child(prop_row(
            "Place",
            // A session has no place until it opens a lane.
            match agent.place.is_empty() {
                true => meta("None yet").text_color(rgb(c().faint)).into_any_element(),
                false => link("agent-place", place_label(agent))
                    .flex_shrink(1.)
                    .min_w_0()
                    .text_color(rgb(c().text))
                    .truncate()
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Places, cx)))
                    .into_any_element(),
            },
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
    // Lane 0 is the place's own Studio, the user's, which Hangar knows by the place it syncs.
    let studio = match agent.lane {
        0 => view
            .place_studios
            .iter()
            .find(|s| s.workspace == workspace.id && s.place == agent.place)
            .map_or(Studio::Closed, |s| s.studio),
        _ => agent.studio,
    };
    let (lane, place_name) = (agent.lane, agent.place.clone());
    let pending = view.studio_pending(workspace.id, &agent.place, lane);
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
            // Only an open session's lane has a Studio of its own to show.
            .when(connected && lane > 0, |d| {
                let label = if studio == Studio::Shown { "Hide" } else { "Show" };
                d.child(match pending {
                    true => button_sm("toggle-studio", label, Tone::Off),
                    false => button_sm("toggle-studio", label, Tone::Secondary).on_click(cx.listener(
                        move |this, _, _, cx| this.set_studio(place_name.clone(), lane, studio.toggled(), cx),
                    )),
                })
            }),
    ));
    let skills = agent.skills.iter().enumerate().map(|(i, name)| {
        let found = workspace.skills.iter().position(|s| &s.name == name);
        let label = if i + 1 < agent.skills.len() { format!("{name},") } else { name.clone() };
        // Only a skill of this game's opens; any other is plain text, with no hover.
        match found {
            Some(skill_index) => link(eid("agent-skill", i), label)
                .text_color(rgb(c().text))
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Skill(skill_index), cx)))
                .into_any_element(),
            None => div().flex_shrink_0().text_color(rgb(c().text)).child(label).into_any_element(),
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
    let allows = ((live || connected) && !agent.session_allows.is_empty()).then(|| {
        div()
            .flex()
            .flex_col()
            .mt(px(16.))
            .child(meta("Allowed for this session").font_weight(FontWeight::MEDIUM).mb(px(4.)))
            .children(agent.session_allows.iter().enumerate().map(|(i, &(action, env))| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(30.))
                    .child(icon("shield", 14., c().green))
                    .child(div().flex_1().min_w_0().child(format!(
                        "{} · {}",
                        action.label(),
                        env.label().to_lowercase()
                    )))
                    .child(icon_button(eid("revoke-allow", i), "x", "Revoke").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.run(Command::RevokeAllow { workspace: this.workspace_id(), agent: id, action, env });
                            this.toast("Allowance revoked", cx);
                        },
                    )))
            }))
    });

    let output = (!agent.output.is_empty()).then(|| output(view, index, cx));
    let open = output.is_some() && view.output_open;
    let end = if live || connected {
        let closes = if lane > 0 { "Revoke its tools and close its lane's Studio" } else { "Revoke its tools" };
        button("end-session", "End session", Tone::Danger, Some("stop"))
            .tip(tip(closes))
            .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::EndSession(id), window, cx)))
    } else {
        button("remove-agent", "Remove", Tone::Danger, Some("trash"))
            .on_click(cx.listener(move |this, _, window, cx| this.confirm(Confirm::RemoveAgent(id), window, cx)))
    };
    // Settle sits beside End session or Remove: the way to clear an agent off the sidebar.
    let (id, settled) = (agent.id, agent.settled);
    let settle = button("settle-agent", if settled { "Unsettle" } else { "Settle" }, Tone::Secondary, Some("check"))
        .tip(tip(if settled {
            "Bring it back to the sidebar and Overview"
        } else {
            "Hide it from the sidebar and Overview"
        }))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.run(Command::SettleAgent { workspace: this.workspace_id(), agent: id, settled: !settled });
            cx.notify();
        }));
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
        .pt(px(24.))
        .pb(px(16.))
        .child(props)
        .children(allows)
        .children(output)
        .when(!open, |d| d.child(div().flex_1()))
        .child(
            div()
                .flex()
                .gap(px(8.))
                .mt(px(12.))
                .pt(px(16.))
                .border_t_1()
                .border_color(rgb(c().divider))
                .child(settle)
                .child(end),
        )
}

/// The Output lines picked for copying, by index into the agent's output: a drag from one line
/// to another or Shift+click picks the range between, Ctrl+click adds or removes one. A plain
/// click picks nothing; it unfolds the line.
#[derive(Default)]
pub struct LineSelection {
    lines: BTreeSet<usize>,
    anchor: Option<usize>,
    /// The left button went down on a line without Ctrl and is still held.
    held: bool,
    /// The held press reached another line, so its release is not a click.
    dragged: bool,
}

impl LineSelection {
    /// A plain or Shift press on `line`: Shift picks the range from the anchor, a plain press
    /// starts over from `line`.
    pub fn press(&mut self, line: usize, shift: bool) {
        if shift {
            self.extend(line);
        } else {
            self.lines.clear();
            self.anchor = Some(line);
        }
        self.held = true;
        self.dragged = false;
    }

    /// The mouse moved over `line`, `held` telling whether the left button is down; true when
    /// the selection changed.
    pub fn hover(&mut self, line: usize, held: bool) -> bool {
        if !self.held || !held {
            self.held = false;
            return false;
        }
        if !self.dragged && self.anchor == Some(line) {
            return false;
        }
        self.dragged = true;
        self.extend(line)
    }

    /// The press ended in a drag across lines, not a click.
    pub fn dragged(&self) -> bool {
        self.dragged
    }

    pub fn toggle(&mut self, line: usize) {
        if !self.lines.remove(&line) {
            self.lines.insert(line);
        }
        self.anchor = Some(line);
    }

    /// Every line from the anchor to `line`, in either direction; false when that changed nothing.
    fn extend(&mut self, line: usize) -> bool {
        let anchor = *self.anchor.get_or_insert(line);
        let lines: BTreeSet<usize> = (anchor.min(line)..=anchor.max(line)).collect();
        let changed = lines != self.lines;
        self.lines = lines;
        changed
    }

    pub fn clear(&mut self) {
        *self = LineSelection::default();
    }

    pub fn any(&self) -> bool {
        !self.lines.is_empty()
    }

    pub fn contains(&self, line: usize) -> bool {
        self.lines.contains(&line)
    }

    /// The output dropped `dropped` lines from its front: the rest stay selected.
    pub fn shift(&mut self, dropped: usize) {
        self.lines = self.lines.iter().filter_map(|i| i.checked_sub(dropped)).collect();
        self.anchor = self.anchor.and_then(|i| i.checked_sub(dropped));
    }

    /// The lines Copy takes from output lines of `levels`: the selected ones `filter` shows, or
    /// every one it shows when it shows none of those; and whether they are a selection.
    pub fn copied(&self, levels: impl IntoIterator<Item = Level>, filter: Option<Level>) -> (Vec<usize>, bool) {
        let shown: Vec<usize> = levels
            .into_iter()
            .enumerate()
            .filter(|(_, level)| filter.is_none_or(|f| f == *level))
            .map(|(i, _)| i)
            .collect();
        let picked: Vec<usize> = shown.iter().copied().filter(|i| self.lines.contains(i)).collect();
        if picked.is_empty() { (shown, false) } else { (picked, true) }
    }
}

impl Hangar {
    /// The lines the Output's copy button takes for the agent at `index`, with its tooltip.
    fn output_copy(&self, index: usize) -> (Vec<usize>, String) {
        let Some(agent) = self.workspace().agents.get(index) else { return Default::default() };
        let (lines, selected) = self.output_selection.copied(agent.output.iter().map(|l| l.level), self.output_filter);
        let hint = match (selected, lines.len(), self.output_filter) {
            (true, 1, _) => "Copy 1 selected line".to_string(),
            (true, n, _) => format!("Copy {n} selected lines"),
            (false, _, Some(Level::Warning)) => "Copy warnings".to_string(),
            (false, _, Some(Level::Error)) => "Copy errors".to_string(),
            (false, ..) => "Copy all".to_string(),
        };
        (lines, hint)
    }

    /// Copies the lines `output_copy` takes, one per line as shown; also Ctrl+C.
    pub fn copy_output(&mut self, index: usize, cx: &mut Context<Hangar>) {
        let (lines, _) = self.output_copy(index);
        let Some(agent) = self.workspace().agents.get(index) else { return };
        let text = lines.iter().map(|&i| agent.output[i].text.as_str()).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast("Output copied", cx);
    }
}

/// Studio's Output for the agent's lane, docked in the panel: counts in its header, a filter for
/// warnings or errors, a copy button for the selected or shown lines, and lines to select, which
/// also unfold when clicked. It keeps to the newest line.
fn output(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> Div {
    let agent = &view.workspace().agents[index];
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
    let (_, hint) = view.output_copy(index);
    let header = div()
        .id("output-head")
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(32.))
        .cursor_pointer()
        .on_click(cx.listener(|this, _, _, cx| {
            this.output_open = !this.output_open;
            if this.output_open {
                this.forget_output();
            }
            cx.notify();
        }))
        .child(icon("terminal", 14., c().muted))
        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child("Output"))
        .child(counts)
        .child(div().flex_1())
        .child(icon_button("output-copy", "copy", hint).on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.copy_output(index, cx);
        })))
        .child(icon(if open { "chevron-down" } else { "chevron-up" }, 14., c().muted));
    let drawer =
        div().flex().flex_col().mt(px(16.)).pt(px(8.)).border_t_1().border_color(rgb(c().divider)).child(header);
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
                    cx.notify();
                },
            ))
        }),
        on,
        view.slid("output-filter"),
    );
    // Only the lines in view are laid out (see `Hangar::prepare_output`). The list's own text
    // style does not reach its rows, so the box around it sets theirs. A list lays its rows out
    // across its whole width, so the box's right padding keeps them clear of the scrollbar.
    let log = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .mt(px(8.))
        .font_family(MONO)
        .text_size(TEXT_SM)
        .line_height(px(19.))
        // A press between or below the lines clears the selection; a line's press stops here.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.output_selection.clear();
                cx.notify();
            }),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .pr(px(12.))
                .child(
                    list(
                        view.output_list.clone(),
                        cx.processor(move |this, row, _, cx| this.output_item(index, row, cx)),
                    )
                    .size_full(),
                )
                .vertical_scrollbar(&view.output_list),
        );
    drawer.flex_1().min_h_0().child(div().flex().child(filter)).child(log)
}

/// Output line `i` of agent `index` of the current game, to select or unfold.
fn output_line(view: &Hangar, index: usize, i: usize, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let agent = &view.workspace().agents[index];
    let Some(line) = agent.output.get(i) else { return div().into_any_element() };
    let color = match line.level {
        Level::Output | Level::Info => c().text,
        Level::Warning => c().yellow,
        Level::Error => c().red,
    };
    let unfolded = view.output_lines.contains(&i);
    let selected = view.output_selection.contains(i);
    // Full width, so a folded line's text ends in an ellipsis instead of running past the list.
    div()
        .id(eid("output-line", i))
        .w_full()
        .flex()
        .gap(px(8.))
        .py(px(1.))
        .px(px(4.))
        .mx(px(-4.))
        .cursor_pointer()
        .rounded(px(4.))
        .when(selected, |d| d.bg(rgba(c().selection)))
        .when(!selected, |d| d.hover(|s| s.bg(rgba(c().lift))))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let sel = &mut this.output_selection;
                match e.modifiers.control || e.modifiers.platform {
                    true => sel.toggle(i),
                    false => sel.press(i, e.modifiers.shift),
                }
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
            if this.output_selection.hover(i, e.pressed_button == Some(MouseButton::Left)) {
                cx.notify();
            }
        }))
        // A plain click, not the end of a drag, unfolds the line.
        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
            let m = e.modifiers();
            if m.control || m.platform || m.shift || this.output_selection.dragged() {
                return;
            }
            if !this.output_lines.remove(&i) {
                this.output_lines.insert(i);
            }
            cx.notify();
        }))
        // Wide enough for "59 min", so the lines start in one column whatever their age.
        .child(
            div()
                .flex_shrink_0()
                .min_w(px(46.))
                .text_color(rgb(c().faint))
                .child(ago(line.at, now).trim_end_matches(" ago").to_string()),
        )
        .child(crate::places::output_text(view, agent, i, unfolded, color, cx))
        .into_any_element()
}

/// The Output drawer's lines as its list draws them: `prepare_output` once per frame.
#[derive(Default)]
pub struct OutputRows {
    /// Whose Output, at which level: another agent or filter starts over at the newest line.
    of: Option<(AgentId, Option<Level>)>,
    /// The lines shown, by index into the agent's Output.
    lines: Vec<usize>,
    /// Each one's time and a hash of its text, which outlast its index as old lines drop.
    keys: Vec<(SystemTime, u64)>,
}

impl Hangar {
    /// Brings the open agent's Output list up to date while its drawer shows. It keeps to the
    /// newest line while scrolled to the bottom; scrolled up, the lines in view stay put as new
    /// ones come and old ones drop.
    pub fn prepare_output(&mut self) {
        let Page::Agent(id) = self.page else { return };
        let Some(agent) = self.workspace().agents.iter().find(|a| a.id == id) else { return };
        if !self.output_open {
            return;
        }
        let filter = self.output_filter;
        let lines: Vec<usize> =
            (0..agent.output.len()).filter(|&i| filter.is_none_or(|level| agent.output[i].level == level)).collect();
        let key = |&i: &usize| {
            let mut text = DefaultHasher::new();
            agent.output[i].text.hash(&mut text);
            (agent.output[i].at, text.finish())
        };
        let keys: Vec<(SystemTime, u64)> = lines.iter().map(key).collect();
        let of = Some((id, filter));
        if self.output_rows.of != of {
            self.output_list.reset(lines.len());
            self.output_list.set_follow_mode(FollowMode::Tail);
        } else {
            sync_list(&self.output_list, 0, &self.output_rows.keys, &keys);
        }
        self.output_rows = OutputRows { of, lines, keys };
    }

    /// Forgets the Output list, so it opens at the newest line next time.
    pub fn forget_output(&mut self) {
        self.output_rows = OutputRows::default();
    }

    /// Row `row` of the Output list of agent `index`.
    fn output_item(&mut self, index: usize, row: usize, cx: &mut Context<Hangar>) -> AnyElement {
        match self.output_rows.lines.get(row) {
            Some(&i) => output_line(self, index, i, SystemTime::now(), cx),
            None => div().into_any_element(),
        }
    }
}

/// The agent page's head: its title, goal, summary and Studio changes, then the timeline's heading.
fn doc_head(view: &Hangar, index: usize, now: SystemTime, cx: &mut Context<Hangar>) -> Div {
    let agent = &view.workspace().agents[index];
    div()
        .flex()
        .flex_col()
        // Agents name their tasks, so a long title wraps under its status icon's line.
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(12.))
                .child(view.glyph(index, agent.status(), 32.))
                .child(div().flex_1().min_w_0().child(h1(agent.title.clone()))),
        )
        .when(!agent.goal.is_empty(), |d| {
            d.child(
                div()
                    .mt(px(8.))
                    .text_size(px(14.))
                    .line_height(px(22.))
                    .text_color(rgb(c().text))
                    .child(agent.goal.clone()),
            )
        })
        .children(summary(agent, now))
        .children(studio_changes(view, index, now, cx))
        .child(h2("Activity"))
}

pub fn agent(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> AnyElement {
    let agent = &view.workspace().agents[index];
    let status = agent.status();
    let order = view.visible_agents();
    let here = (view.current, index);
    let position = order.iter().position(|&key| key == here).unwrap_or(0);

    let nav =
        |id: &'static str, name: &'static str, (w, to): (usize, usize), hint: &'static str, keys: &'static str| {
            tool_button(id, name).tip(tip_keys(hint, keys)).on_click(cx.listener(move |this, _, _, cx| {
                let id = this.account.workspaces.get(w).and_then(|g| g.agents.get(to)).map(|a| a.id);
                if let Some(id) = id {
                    this.open_in(w, Page::Agent(id), cx);
                }
            }))
        };
    let id = agent.id;
    let open = view.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Agent(id));
    // In Workspaces mode agents of several games sit side by side, so the bar names the game.
    let game = view.grouped().then(|| view.workspace().name.clone());
    let top = top_bar(view.glyph(index, status, 16.), agent.title.clone(), game)
        .child(div().flex_1())
        .child(
            menu_button(tool_button("agent-more", "dots"), "agent-more")
                // While its menu is open, the tooltip would sit on top of it.
                .when(open, |d| d.bg(rgba(c().lift_hover)))
                .when(!open, |d| d.tip(tip("More")))
                .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                    let at = under("agent-more", Anchor::TopRight, e.position());
                    this.open_menu(MenuKind::Agent(id), at, Anchor::TopRight, cx);
                })),
        )
        .child(div().mx(px(8.)).child(time(format!("{} / {}", position + 1, order.len()))))
        .child(nav("prev-agent", "arrow-up", view.agent_after(-1).unwrap_or(here), "Previous agent", "["))
        .child(nav("next-agent", "arrow-down", view.agent_after(1).unwrap_or(here), "Next agent", "]"));

    // The page's document: its head, then the timeline, of which only the entries in view are
    // laid out (see `Hangar::prepare_timeline`). A list lays its rows out across its whole width,
    // whatever its side padding, so the box around it keeps them off the panel's edge.
    let item = cx.processor(move |this, item, _, cx| this.timeline_item(index, item, cx));
    let doc = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .pr(px(48.))
        .child(list(view.timeline_list.clone(), item).size_full().pt(px(32.)).pb(px(64.)))
        .vertical_scrollbar(&view.timeline_list);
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

/// A unified diff's lines from its first `@@`, added ones green and removed ones red on a card
/// shade, in monospace. Git's header lines say what the sheet's header already does.
pub fn diff_lines(diff: &str) -> Div {
    let mut lines = div().flex().flex_col().py(px(8.)).font_family(MONO).text_size(TEXT_SM).line_height(px(19.));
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

/// The diff sheet's body: a switcher between the changed files, then the diff with added lines
/// green and removed ones red, in a body `height` tall whatever the file, so switching files never
/// resizes the sheet. The switcher scrolls past two rows, so hundreds of files keep the diff on
/// screen.
pub fn diff_sheet(sheet: &DiffSheet, height: f32, cx: &mut Context<Hangar>) -> Div {
    let file = sheet.files.get(sheet.selected).cloned().unwrap_or_default();
    let tabs = (sheet.files.len() > 1).then(|| {
        let tabs = div().id("diff-files").flex().flex_wrap().gap(px(4.)).max_h(px(64.)).overflow_y_scroll();
        tabs.px(px(16.)).pb(px(12.)).children(sheet.files.iter().enumerate().map(|(i, name)| {
            let on = i == sheet.selected;
            let tab = div()
                .id(eid("diff-file", i))
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .font_family(MONO)
                .text_size(TEXT_SM)
                .cursor_pointer()
                .text_color(rgb(if on { c().title } else { c().muted }))
                .on_click(cx.listener(move |this, _, _, cx| this.select_diff(i, cx)))
                .child(name.clone());
            if on { tab.bg(rgba(c().lift_hover)) } else { hover_fill(tab, c().lift, c().lift_press) }
        }))
    });
    let quiet = |text: SharedString, color: u32| meta(text).text_color(rgb(color)).px(px(16.)).py(px(14.));
    let body = match sheet.loaded.get(&sheet.shown).map(|(diff, _)| diff) {
        None => quiet("Reading the diff".into(), c().faint),
        Some(FileDiff::NoHistory) => {
            quiet("No git history for this folder, so there is nothing to compare.".into(), c().muted)
        }
        Some(FileDiff::Failed(error)) => quiet(format!("Could not read the diff: {error}").into(), c().red),
        Some(FileDiff::Text(diff)) if diff.trim().is_empty() => quiet("No changes in this file now.".into(), c().muted),
        Some(FileDiff::Text(diff)) => diff_lines(diff),
    };
    // Open in editor stays put while a file loads, so the header never shifts.
    let path = sheet.loaded.get(&sheet.selected).and_then(|(_, path)| path.clone());
    let open = match path {
        Some(path) => button("diff-open", "Open in editor", Tone::Secondary, Some("pencil"))
            .on_click(move |_, _, cx| cx.open_with_system(&path)),
        None => button("diff-open", "Open in editor", Tone::Off, Some("pencil")),
    };
    div()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(56.))
                .pl(px(20.))
                .pr(px(12.))
                .child(icon("file", 16., c().muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(c().title))
                        .child(file),
                )
                .child(open)
                .child(
                    close_button("diff-close")
                        .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
                ),
        )
        .children(tabs)
        .child(
            div()
                .id("diff-body")
                .h(px(height))
                .overflow_y_scroll()
                .border_t_1()
                .border_color(rgb(c().border_2))
                .child(body),
        )
}

#[cfg(test)]
mod tests {
    use super::{Level, LineSelection};

    #[test]
    fn copy_takes_the_selected_lines_the_filter_shows() {
        use Level::{Error as E, Output as O, Warning as W};
        let levels = [O, W, E, O, W, O];
        let mut sel = LineSelection::default();
        // Nothing selected: everything the filter shows.
        assert_eq!(sel.copied(levels, None), (vec![0, 1, 2, 3, 4, 5], false));
        assert_eq!(sel.copied(levels, Some(W)), (vec![1, 4], false));
        // A click picks nothing.
        sel.press(4, false);
        assert!(!sel.hover(4, true));
        assert!(!sel.dragged() && !sel.any());
        // A drag up from 4 to 1, then Ctrl+click drops 2 and adds 5.
        sel.press(4, false);
        assert!(sel.hover(1, true));
        assert!(!sel.hover(1, true));
        assert!(sel.dragged());
        // Moving with the button up ends the drag.
        assert!(!sel.hover(5, false));
        assert!(!sel.hover(5, true));
        sel.toggle(2);
        sel.toggle(5);
        assert_eq!(sel.copied(levels, None), (vec![1, 3, 4, 5], true));
        // Warn on: only the selected warnings, even though the range spans other lines.
        assert_eq!(sel.copied(levels, Some(W)), (vec![1, 4], true));
        // None of the selected lines is an error: every error.
        assert_eq!(sel.copied(levels, Some(E)), (vec![2], false));
        // Two lines dropped from the front keep the rest selected.
        sel.shift(2);
        assert_eq!(sel.copied(levels[2..].iter().copied(), None).0, vec![1, 2, 3]);
    }
}

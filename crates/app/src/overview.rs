//! The game-level pages: Overview, Inbox and Activity, and how an agent's events read as rows,
//! which the agent page's timeline shares. In Workspaces mode they cover every game of the picked
//! workspace (`Hangar::scope`), each row naming its game.

use std::ops::Range;
use std::time::SystemTime;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{
    Account, Action, Agent, AgentId, ApprovalState, Decision, Event, EventKind, Finish, Rule, Status, Upload,
    UploadKind, ago, pick_key,
};

use crate::forms::FolderFor;
use crate::hub::verb;
use crate::menu::{MenuKind, menu_button, under};
use crate::pages::{body, column, expiry, top_bar};
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, Page, Section, eid};

/// Window widths from here up give Overview its side column.
const WIDE: f32 = 1200.;
/// How many decided approvals the Inbox keeps under Recently decided.
const DECIDED: usize = 10;

/// Text where the `true` parts stand out (brighter, medium weight) from the muted rest.
pub fn rich(parts: &[(String, bool)]) -> StyledText {
    let mut text = String::new();
    let mut highlights = Vec::new();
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

/// The parts of a sentence as plain text, for one-line summaries.
pub fn plain(parts: &[(String, bool)]) -> String {
    parts.iter().map(|(part, _)| part.as_str()).collect()
}

pub fn place_label(agent: &Agent) -> String {
    if agent.lane == 0 { agent.place.clone() } else { format!("{}, lane {}", agent.place, agent.lane) }
}

/// An event as one line: its icon and color, and its sentence in parts, the `true` ones strong.
pub struct Line {
    pub icon: &'static str,
    pub color: u32,
    pub parts: Vec<(String, bool)>,
}

fn line(icon: &'static str, color: u32, parts: &[(&str, bool)]) -> Line {
    Line { icon, color, parts: parts.iter().map(|(part, strong)| (part.to_string(), *strong)).collect() }
}

/// "Changed 1 file", "Changed 3 files".
fn changed_files(count: usize) -> String {
    if count == 1 { "Changed 1 file".into() } else { format!("Changed {count} files") }
}

/// What `event` of `agent` says, as a line. Changes and waiting approvals are cards on the agent
/// page; this is their one-line form for summaries and Activity.
pub fn line_of(agent: &Agent, event: &Event) -> Line {
    let p = c();
    let client = if agent.client.is_empty() { "An agent" } else { agent.client.as_str() };
    match &event.kind {
        EventKind::Started => line("bot", p.muted, &[(client, true), (" started", false)]),
        EventKind::Reconnected => line("bot", p.muted, &[(client, true), (" reconnected", false)]),
        EventKind::ReadData { store, env } => {
            let env = env.label().to_lowercase();
            line("database", p.muted, &[("Read DataStore ", false), (store, true), (" on ", false), (&env, true)])
        }
        EventKind::Changed { files, more, .. } => line("file", p.muted, &[(&changed_files(files.len() + more), true)]),
        EventKind::Playtest { players, result } => {
            let players = match players {
                0 => "Server-only playtest, ".to_string(),
                1 => "Playtest with 1 player, ".to_string(),
                n => format!("Playtest with {n} players, "),
            };
            line("play", p.muted, &[(&players, false), (result, true)])
        }
        EventKind::Approval(approval) => {
            let env = approval.env.label().to_lowercase();
            let (action, target) = (verb(approval.action), approval.target.as_str());
            // A change to Hangar itself is on no experience, and says so itself where it touches one.
            let (on, env) = match approval.action {
                Action::App => ("", String::new()),
                _ => (" on ", env),
            };
            match approval.state {
                ApprovalState::ByRule(Rule::Allow) if approval.action == Action::App => {
                    line("gear", p.muted, &[("Changed Hangar: ", false), (target, true)])
                }
                ApprovalState::Pending => line(
                    "shield",
                    p.orange,
                    &[("Wants to ", false), (action, true), (" ", false), (target, true), (on, false), (&env, true)],
                ),
                ApprovalState::NoKey => line(
                    "key",
                    p.red,
                    &[
                        ("Couldn't ", false),
                        (action, true),
                        (" ", false),
                        (target, true),
                        (": no key reaches ", false),
                        (&env, true),
                    ],
                ),
                state => {
                    let (word, color) = match state {
                        ApprovalState::Allowed | ApprovalState::ByRule(Rule::Allow) => ("Allowed ", p.green),
                        ApprovalState::AllowedForSession => ("Allowed for this session: ", p.green),
                        _ => ("Denied ", p.red),
                    };
                    let by = match (state, approval.action) {
                        (ApprovalState::ByRule(_), Action::Places) => " (Approve place changes is off)",
                        (ApprovalState::ByRule(_), _) => " by the game's rule",
                        _ => "",
                    };
                    line(
                        "shield",
                        color,
                        &[
                            (word, false),
                            (action, true),
                            (" ", false),
                            (target, true),
                            (on, false),
                            (&env, true),
                            (by, false),
                        ],
                    )
                }
            }
        }
        EventKind::Cloud { action, env, target, error } => {
            let env = env.label().to_lowercase();
            let what = [(verb(*action), true), (" ", false), (target.as_str(), true), (" on ", false), (&env, true)];
            match error {
                None => line("check", p.green, &[&[("Did ", false)], &what[..]].concat()),
                Some(error) => line(
                    "status-x",
                    p.red,
                    &[&[("Couldn't ", false)], &what[..], &[(": ", false), (error, false)]].concat(),
                ),
            }
        }
        // A change reads as what it did; a look as the tool's name.
        EventKind::StudioTool { change: Some(change), .. } => {
            let what = hangar_core::changes::summary([change]);
            line("window", p.muted, &[(&what, true), (if change.reverted { ", reverted" } else { "" }, false)])
        }
        EventKind::StudioTool { tool, change: None } => {
            line("window", p.muted, &[("Used Studio tool ", false), (tool, true)])
        }
        EventKind::StudioWrote { files, skipped } => {
            let wrote = match files.len() {
                1 => "Studio wrote 1 file".to_string(),
                n => format!("Studio wrote {n} files"),
            };
            let skipped = match skipped.len() {
                0 => String::new(),
                1 => ", 1 edit not written".to_string(),
                n => format!(", {n} edits not written"),
            };
            line("window", if files.is_empty() { p.orange } else { p.muted }, &[(&wrote, true), (&skipped, false)])
        }
        EventKind::RanLuau { code, error } => {
            let first = code.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            let mut short: String = first.chars().take(80).collect();
            if short.len() < first.len() || code.trim().lines().count() > 1 {
                short.push_str("...");
            }
            match error {
                None => line("terminal", p.muted, &[("Ran Luau in Studio: ", false), (&short, true)]),
                Some(error) => line(
                    "terminal",
                    p.red,
                    &[("Luau failed in Studio: ", false), (&short, true), (": ", false), (error, false)],
                ),
            }
        }
        EventKind::Lane { place, lane, open, saved } => {
            let lane = format!("{place}, lane {lane}");
            let verb = if *open { "Opened " } else { "Closed " };
            match saved {
                None => line("cube", p.muted, &[(verb, false), (&lane, true)]),
                Some(saved) => line("cube", p.muted, &[(verb, false), (&lane, true), (". ", false), (saved, false)]),
            }
        }
        EventKind::Ended => {
            // Lane 0 is the user's own Studio, which stays open.
            let text = match agent.lane {
                0 => "You ended the session. Its tools are revoked",
                _ => "You ended the session. Its tools are revoked and its lane's Studio closed",
            };
            line("stop", p.muted, &[(text, false)])
        }
        EventKind::Finished { finish, summary } => {
            let summary = summary.as_deref().map(|s| format!(": {s}")).unwrap_or_default();
            match finish {
                Finish::Done => line("status-check", p.violet, &[("Finished", true), (&summary, false)]),
                Finish::Failed => line("status-x", p.red, &[("Failed", true), (&summary, false)]),
                Finish::Disconnected => line("stop", p.muted, &[(client, true), (" disconnected", false)]),
            }
        }
    }
}

/// What Activity's kind filter sorts events into.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Approvals,
    Changes,
    Cloud,
    Playtests,
    Studio,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Approvals, Kind::Changes, Kind::Cloud, Kind::Playtests, Kind::Studio];

    fn label(self) -> &'static str {
        match self {
            Kind::Approvals => "Approvals",
            Kind::Changes => "Changes",
            Kind::Cloud => "Cloud",
            Kind::Playtests => "Playtests",
            Kind::Studio => "Studio",
        }
    }

    /// The kind of an event; None for the session's own (created, took, ended).
    fn of(event: &EventKind) -> Option<Kind> {
        match event {
            EventKind::Approval(_) => Some(Kind::Approvals),
            EventKind::Changed { .. } | EventKind::StudioWrote { .. } => Some(Kind::Changes),
            EventKind::Cloud { .. } | EventKind::ReadData { .. } => Some(Kind::Cloud),
            EventKind::Playtest { .. } => Some(Kind::Playtests),
            EventKind::StudioTool { .. } | EventKind::RanLuau { .. } | EventKind::Lane { .. } => Some(Kind::Studio),
            EventKind::Started | EventKind::Reconnected | EventKind::Ended | EventKind::Finished { .. } => None,
        }
    }
}

/// Whether an event is something that went wrong: a failed call, a refusal, a failed finish.
fn is_error(event: &EventKind) -> bool {
    match event {
        EventKind::Cloud { error, .. } | EventKind::RanLuau { error, .. } => error.is_some(),
        EventKind::Approval(approval) => {
            matches!(approval.state, ApprovalState::Denied | ApprovalState::NoKey | ApprovalState::ByRule(Rule::Deny))
        }
        EventKind::Finished { finish, .. } => *finish == Finish::Failed,
        _ => false,
    }
}

/// What Activity shows: one kind or all, one agent or all, and maybe only errors.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Filter {
    pub kind: Option<Kind>,
    pub agent: Option<AgentId>,
    pub errors: bool,
}

/// Where an agent stands for sorting: what needs the user first, finished last.
fn rank(status: Status) -> u8 {
    match status {
        Status::Waiting => 0,
        Status::Running => 1,
        Status::Done | Status::Failed | Status::Ended => 2,
    }
}

pub fn finished(status: Status) -> bool {
    rank(status) == 2
}

/// The agents of `games` as (game, agent), as Overview and the sidebar list them: Waiting,
/// Running, then finished, each group newest first. Activity never reorders a group, so a working
/// agent's row stays put under the pointer; only a status change moves it.
pub fn by_attention_in(account: &Account, games: &[usize]) -> Vec<(usize, usize)> {
    let agent = |&(w, a): &(usize, usize)| &account.workspaces[w].agents[a];
    let mut order: Vec<(usize, usize)> =
        games.iter().flat_map(|&w| (0..account.workspaces[w].agents.len()).map(move |a| (w, a))).collect();
    // Ids grow, so the newest agent has the highest.
    order.sort_by_key(|key| (rank(agent(key).status()), std::cmp::Reverse(agent(key).id)));
    order
}

/// The agent's events as timeline entries: one event each, except runs of three or more Studio
/// tool calls, or Luau runs that worked, in a row, which fold into one.
pub fn entries(events: &[Event]) -> Vec<Range<usize>> {
    let repeats = |kind: &EventKind| match kind {
        EventKind::StudioTool { .. } => Some(0),
        EventKind::RanLuau { error: None, .. } => Some(1),
        _ => None,
    };
    let mut entries = Vec::new();
    let mut start = 0;
    while start < events.len() {
        let key = repeats(&events[start].kind);
        let mut end = start + 1;
        while key.is_some() && end < events.len() && repeats(&events[end].kind) == key {
            end += 1;
        }
        if end - start >= 3 {
            entries.push(start..end);
        } else {
            entries.extend((start..end).map(|i| i..i + 1));
        }
        start = end;
    }
    entries
}

/// A row with a 14px icon in its left column, then `content`, then its time right-aligned in an
/// 80px column (left out without `at`, for a card that shows its own); Activity puts the agent
/// before it all. The icon sits on the panel so a timeline's
/// rail runs behind it.
pub fn event_row(icon_name: &'static str, color: u32, content: impl IntoElement, at: Option<String>) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .min_h(px(30.))
        .text_color(rgb(c().muted))
        .child(div().flex_shrink_0().mt(px(5.)).py(px(3.)).bg(rgb(c().panel)).child(icon(icon_name, 14., color)))
        .child(flex_cell().py(px(6.)).child(content))
        .when_some(at, |d, at| {
            d.child(div().w(px(80.)).flex_shrink_0().flex().justify_end().pt(px(7.)).child(time(at)))
        })
}

/// The approvals the Inbox lists, as (game, agent, event): those of the games in scope, or with
/// its All games switch on (Games mode), every game's.
pub fn pending(view: &Hangar) -> Vec<(usize, usize, usize)> {
    pending_in(view, view.inbox_all)
}

/// The games a page covers: those in scope (this game, or the picked workspace's), or with `all`
/// in Games mode, every one.
fn games(view: &Hangar, all: bool) -> Vec<usize> {
    match all && !view.grouped() {
        true => (0..view.account.workspaces.len()).collect(),
        false => view.scope(),
    }
}

/// The approvals waiting in the games `games(all)` covers, as (game, agent, event).
fn pending_in(view: &Hangar, all: bool) -> Vec<(usize, usize, usize)> {
    games(view, all)
        .into_iter()
        .flat_map(|w| view.account.workspaces[w].pending().map(move |(agent, event)| (w, agent, event)))
        .collect()
}

/// The keys about to expire, by index: those the games `games(all)` covers use.
pub fn expiring(view: &Hangar, all: bool, now: SystemTime) -> Vec<usize> {
    let warn = view.settings.expiry_warning.days();
    let account = &view.account;
    let games = games(view, all);
    (0..account.keys.len())
        .filter(|&k| {
            let key = &account.keys[k];
            let used = games.iter().any(|&w| account.workspaces[w].uses(key));
            used && key.days_left(now).is_some_and(|days| days < warn)
        })
        .collect()
}

/// The card for approval `event` of agent `agent` of game `w`, still waiting: what the agent wants
/// (`context` names the agent, and the game when it is another), the whole call folded under Show
/// when there is more to it, and Allow, Allow for session, Deny. The `top` one is what the approval
/// shortcuts answer; the Inbox rings its `focused` one.
#[allow(clippy::too_many_arguments)]
pub fn approval_card(
    view: &Hangar,
    (w, agent_index, event): (usize, usize, usize),
    context: Option<String>,
    top: bool,
    focused: bool,
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> Div {
    let workspace = &view.account.workspaces[w];
    let agent = &workspace.agents[agent_index];
    let agent_id = agent.id;
    let Event { at, kind: EventKind::Approval(approval) } = &agent.events[event] else { return div() };
    let (at, id, shown) = (*at, agent.id, view.details.contains(&(agent.id, event)));
    let key = (w * 1000 + agent_index) * 1000 + event;
    let hint = |pill: Stateful<Div>, text: &'static str| if top { pill.tip(tip(text)) } else { pill };
    let decide = |decision: Decision| {
        cx.listener(move |this: &mut Hangar, _: &ClickEvent, _, cx| this.decide_in(w, agent_index, event, decision, cx))
    };
    let env = approval.env.label().to_lowercase();
    let wants = line_of(agent, &agent.events[event]);
    let fold = approval.detail.as_ref().map(|_| {
        button_sm(eid("approval-detail", key), if shown { "Hide" } else { "Show" }, Tone::Ghost)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_detail(id, event, cx)))
    });
    let detail = approval.detail.clone().filter(|_| shown).map(|detail| {
        div()
            .id(eid("approval-detail-text", key))
            .max_h(px(260.))
            .overflow_y_scroll()
            .px(px(14.))
            .py(px(10.))
            .text_color(rgb(c().text))
            // Tabs draw as nothing; code keeps its indent as spaces.
            .child(mono(detail.replace('\t', "    ")))
            .into_any_element()
    });
    // A file changed since the agent asked shows so; with Refuse changed uploads on, it can only be
    // denied (`Hangar::decide_in`).
    let changed = view.disk.changed_uploads.contains(&(agent_id, event));
    let blocked = changed && view.settings.refuse_changed_uploads;
    let preview = approval.upload.as_ref().map(|upload| upload_row(upload, key, changed, blocked));
    let allow = |id, label, tone| match blocked {
        true => button(id, label, Tone::Off, None),
        false => button(id, label, tone, None),
    };
    // A place change asks by the user's setting, not a rule, and a change to Hangar itself always
    // does, one at a time. Neither needs a key.
    let (places, app) = (approval.action == Action::Places, approval.action == Action::App);
    let rule = match approval.action {
        Action::Places => "Approve place changes is on".to_string(),
        Action::App => "Always asks".to_string(),
        action => format!("{} on {env} is set to Ask", action.label()),
    };
    card(
        [card_row()
            .text_color(rgb(c().muted))
            .child(icon("shield", 14., c().orange))
            // The agent goes above what it wants, so the sentence wraps across the card's width
            // instead of a column squeezed beside the agent's name.
            .child(
                column_with_gap(2.)
                    .flex_1()
                    .min_w_0()
                    .children(context.map(|context| {
                        link(eid("approval-agent", key), context)
                            .max_w_full()
                            .truncate()
                            .text_size(TEXT_SM)
                            .on_click(cx.listener(move |this, _, _, cx| this.open_in(w, Page::Agent(agent_id), cx)))
                    }))
                    .child(div().w_full().child(rich(&wants.parts))),
            )
            .children((!places && !app).then(|| {
                div().flex().gap(px(4.)).text_size(TEXT_SM).child("with").child(
                    link(eid("approval-key", key), approval.key.clone())
                        .max_w(px(160.))
                        .truncate()
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Keys, cx))),
                )
            }))
            .child(time(ago(at, now)))
            .children(fold)
            .into_any_element()]
        .into_iter()
        .chain(preview)
        .chain(detail)
        .chain([card_row()
            .gap(px(8.))
            .child(
                hint(allow(eid("allow", key), "Allow", Tone::Primary), "Ctrl Shift A")
                    .when(!blocked, |b| b.on_click(decide(Decision::Allow))),
            )
            .children((!app).then(|| {
                allow(eid("allow-session", key), "Allow for session", Tone::Secondary)
                    .when(!blocked, |b| b.on_click(decide(Decision::AllowForSession)))
            }))
            .child(
                hint(button(eid("deny", key), "Deny", Tone::Danger, None), "Ctrl Shift D")
                    .on_click(decide(Decision::Deny)),
            )
            .child(div().flex_1())
            .child(
                link(eid("approval-rule", key), rule).flex_shrink(1.).min_w_0().truncate().text_size(TEXT_SM).on_click(
                    cx.listener(move |this, _, _, cx| match places || app {
                        true => this.go(Page::Settings(Section::Agents), cx),
                        false => this.open_in(w, Page::Rules, cx),
                    }),
                ),
            )
            .into_any_element()]),
    )
    // Cards have no border of their own: a clear one keeps the ring from moving the card.
    .border_1()
    .border_color(transparent_black())
    .when(focused, |d| d.border_color(rgb(c().focus)))
}

/// An approval's preview of the file it uploads: an image itself, else an icon for its kind,
/// beside its name, pixels, length, size and whose it becomes, with Open (in the user's app) or,
/// for a model or animation, which nothing opens, Show in folder. `changed` says the file was
/// written since the agent asked; `blocked`, that Allow is off for it.
fn upload_row(upload: &Upload, key: usize, changed: bool, blocked: bool) -> AnyElement {
    let path = upload.path.clone();
    let open_path = path.clone();
    let lead = match (upload.kind, upload.pixels) {
        // Its shape kept, from square to twice as wide as tall.
        (UploadKind::Image, Some((w, h))) if h > 0 => {
            let width = (88. * w as f32 / h as f32).clamp(88., 156.);
            div()
                .id(eid("upload-image", key))
                .flex_shrink_0()
                .w(px(width))
                .h(px(88.))
                .rounded(px(6.))
                .overflow_hidden()
                .bg(rgb(c().frame))
                .border_1()
                .border_color(rgb(c().border))
                .cursor_pointer()
                .child(img(path.clone()).size_full().object_fit(ObjectFit::Contain))
                .on_click(move |_, _, cx| cx.open_with_system(&open_path))
                .into_any_element()
        }
        (kind, _) => {
            let name = match kind {
                UploadKind::Audio => "music",
                UploadKind::Video => "video",
                UploadKind::Model => "cube",
                UploadKind::Animation => "figure",
                UploadKind::Image => "file",
            };
            centered_row()
                .flex_shrink_0()
                .justify_center()
                .size(px(40.))
                .rounded(px(6.))
                .bg(rgb(c().frame))
                .border_1()
                .border_color(rgb(c().border))
                .child(icon(name, 18., c().muted))
                .into_any_element()
        }
    };
    let mut facts = Vec::new();
    if let Some((w, h)) = upload.pixels {
        facts.push(format!("{w} × {h}"));
    }
    if let Some(ms) = upload.length_ms {
        let seconds = ms.div_ceil(1000);
        facts.push(format!("{}:{:02}", seconds / 60, seconds % 60));
    }
    facts.push(file_size(upload.size));
    let file = upload.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let note = changed.then(|| match blocked {
        true => {
            meta("Changed since the agent asked. Deny, and it can ask again with this file.").text_color(rgb(c().red))
        }
        false => meta("Changed since the agent asked. Allow uploads it as it is now.").text_color(rgb(c().orange)),
    });
    let reveal = matches!(upload.kind, UploadKind::Model | UploadKind::Animation);
    let open = match (reveal, upload.kind) {
        (true, _) => "Show in folder",
        (false, UploadKind::Audio) => "Play",
        (false, _) => "Open",
    };
    card_row()
        .items_start()
        .gap(px(14.))
        .py(px(12.))
        .child(lead)
        .child(
            column_with_gap(3.)
                .flex_1()
                .min_w_0()
                .child(mono(file).text_color(rgb(c().text)).truncate())
                .child(meta(facts.join(" · ")))
                .children(upload.to.as_ref().map(|to| meta(format!("Uploads to {to}")).text_color(rgb(c().faint))))
                .children(note.map(|note| note.mt(px(4.)))),
        )
        .child(button_sm(eid("upload-open", key), open, Tone::Ghost).on_click(move |_, _, cx| match reveal {
            true => cx.reveal_path(&path),
            false => cx.open_with_system(&path),
        }))
        .into_any_element()
}

/// A file's size as people read it: 48 KB, 1.4 MB.
fn file_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes.div_ceil(1_000)),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.),
    }
}

/// Muted text that brightens on hover and goes somewhere on click: an agent, a key, a rule.
pub fn link(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .text_color(rgb(c().muted))
        .hover(|s| s.text_color(rgb(c().title)))
        .child(text.into())
}

/// The waiting approvals as cards, each entering when it just arrived, then the ones decided since
/// the last navigation left in place as their one-line result (from the games `games(all)`
/// covers). Overview and Inbox show these.
fn approvals(
    view: &Hangar,
    items: &[(usize, usize, usize)],
    all: bool,
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> Vec<AnyElement> {
    let top = view.top_approval();
    let focus = (view.page == Page::Inbox).then(|| items.get(view.inbox_focus.min(items.len().saturating_sub(1))));
    let mut shown = Vec::new();
    let covered = games(view, all);
    for &(w, agent, event) in items {
        let a = &view.account.workspaces[w].agents[agent];
        let context = context(view, w, a);
        let focused = focus.flatten() == Some(&(w, agent, event)) && items.len() > 1;
        let card =
            approval_card(view, (w, agent, event), Some(context), top == Some((w, agent, event)), focused, now, cx);
        shown.push(view.enter(a.id, event, card.my(px(6.)).into_any_element()));
    }
    for &(id, event) in &view.motion.decided {
        let found = view
            .account
            .workspaces
            .iter()
            .enumerate()
            .find_map(|(w, ws)| ws.agents.iter().position(|a| a.id == id).map(|a| (w, a)));
        let Some((w, agent)) = found else { continue };
        if !covered.contains(&w) || view.account.workspaces[w].agents[agent].events.len() <= event {
            continue;
        }
        let row = activity_row(view, (w, agent, event), now, cx).my(px(6.));
        shown.push(view.settle(id, event, row.into_any_element()));
    }
    shown
}

/// "Shop fix", or "Obby Rush · Shop fix" for another game's agent and in Workspaces mode.
fn context(view: &Hangar, w: usize, agent: &Agent) -> String {
    if w == view.current && !view.grouped() {
        agent.title.clone()
    } else {
        format!("{} · {}", view.account.workspaces[w].name, agent.title)
    }
}

/// Keys about to expire as rows with Rotate, which opens the key at its secret, as Keys does.
fn expiring_rows(view: &Hangar, keys: &[usize], now: SystemTime, cx: &mut Context<Hangar>) -> Option<Div> {
    if keys.is_empty() {
        return None;
    }
    let rows = keys.iter().map(|&index| {
        let key = &view.account.keys[index];
        let days = key.days_left(now).unwrap_or_default();
        card_row()
            .child(icon("key", 14., if days <= 3 { c().red } else { c().orange }))
            .child(row_title(key.name.clone()).max_w(px(200.)).truncate())
            .child(meta(view.reach(key)).flex_1().min_w_0().truncate())
            .child(meta(expiry(key, days, now)))
            .child(
                button(eid("rotate-key", index), "Rotate", Tone::Secondary, None)
                    .tip(tip("Paste a new secret for this key"))
                    .on_click(cx.listener(move |this, _, window, cx| this.rotate_key(index, window, cx))),
            )
            .into_any_element()
    });
    Some(card(rows).my(px(6.)))
}

/// A step of setting a game up, for Overview's checklist.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Bridge,
    Folder,
    Places,
    Keys,
    Agent,
}

/// Each setup step and whether it is done.
pub fn steps(view: &Hangar, now: SystemTime) -> [(Step, bool); 5] {
    let w = view.workspace();
    let keyed = !w.experiences.is_empty()
        && w.experiences.iter().all(|e| pick_key(&view.account.keys, e.universe_id, now).is_some());
    [
        (Step::Bridge, view.bridge.current()),
        (Step::Folder, w.folder.is_some()),
        (Step::Places, !w.places.is_empty()),
        (Step::Keys, keyed),
        (Step::Agent, w.agents.iter().any(|a| !a.client.is_empty())),
    ]
}

impl Step {
    fn chip(self) -> &'static str {
        match self {
            Step::Bridge => "Bridge",
            Step::Folder => "Folder",
            Step::Places => "Places",
            Step::Keys => "Keys",
            Step::Agent => "Agent",
        }
    }
}

/// The checklist while setup is incomplete: each step, done or with the one click that does it.
/// It opens the page (Overview, or the Game page in Workspaces mode), so its heading sits at the
/// top.
pub fn checklist(view: &Hangar, steps: [(Step, bool); 5], cx: &mut Context<Hangar>) -> Div {
    let w = view.workspace();
    let rows = steps.into_iter().map(|(step, done)| {
        let (label, action): (String, Option<Stateful<Div>>) = match step {
            Step::Bridge => {
                let label =
                    if view.bridge.installed { "Update the Studio bridge" } else { "Install the Studio bridge" };
                let kind = if view.bridge.installing { Tone::Off } else { Tone::Secondary };
                let button =
                    button("setup-bridge", if view.bridge.installed { "Update" } else { "Install" }, kind, None);
                let button = if view.bridge.installing {
                    button.tip(tip("Installing the bridge"))
                } else {
                    button.on_click(cx.listener(|this, _, _, cx| this.install_bridge(cx)))
                };
                (label.into(), Some(button))
            }
            Step::Folder => (
                "Set the game folder".into(),
                Some(
                    button("setup-folder", "Set folder", Tone::Secondary, Some("folder"))
                        .on_click(cx.listener(|this, _, window, cx| this.pick_folder(FolderFor::Game, window, cx))),
                ),
            ),
            Step::Places => (
                "Add a place".into(),
                Some(
                    button("setup-place", "Add place", Tone::Secondary, Some("plus"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_place(None, window, cx))),
                ),
            ),
            Step::Keys if w.experiences.is_empty() => (
                "Set the live and test universes".into(),
                Some(
                    button("setup-universes", "Open Game", Tone::Secondary, None)
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Game, cx))),
                ),
            ),
            Step::Keys => (
                format!("A key reaches {}", if w.experiences.len() > 1 { "live and test" } else { "the game" }),
                Some(
                    button("setup-key", "Add key", Tone::Secondary, Some("plus"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_key(None, window, cx))),
                ),
            ),
            Step::Agent => (
                "Connect an agent".into(),
                Some(
                    button("setup-agent", "Connect", Tone::Secondary, None)
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Settings(Section::Agents), cx))),
                ),
            ),
        };
        list_row(eid("setup-step", step as usize))
            .h(px(40.))
            .child(if done { icon("status-check", 16., c().green) } else { icon("status-queued", 16., c().faint) })
            .child(
                div()
                    .flex_1()
                    .when(!done, |d| d.font_weight(FontWeight::MEDIUM))
                    .text_color(rgb(if done { c().muted } else { c().text }))
                    .child(label),
            )
            .when(!done, |d| d.children(action))
            .into_any_element()
    });
    div()
        .child(h2("Set up this game").mt_0().flex().items_center().child(div().flex_1()).child(
            icon_button("setup-dismiss", "x", "Hide").on_click(cx.listener(|this, _, _, cx| {
                let id = this.workspace_id();
                this.update_settings(|s| s.setup_hidden.push(id), cx);
            })),
        ))
        .child(list_card(rows))
}

/// Each setup step as a small chip: a check when done, an orange dot when not. Clicking a chip
/// brings the checklist back while something is left.
fn chips(steps: [(Step, bool); 5], cx: &mut Context<Hangar>) -> Div {
    let left = steps.iter().any(|(_, done)| !done);
    let mut row = div().flex().flex_wrap().gap(px(6.));
    for (index, (step, done)) in steps.into_iter().enumerate() {
        row = row.child(
            row_with_gap(5.)
                .id(eid("setup-chip", index))
                .h(px(22.))
                .px(px(7.))
                .rounded(px(4.))
                .bg(rgba(c().lift_hover))
                .text_size(TEXT_SM)
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(c().muted))
                .when(left, |d| {
                    d.cursor_pointer().hover(|s| s.bg(rgb(c().input))).tip(tip("Show the setup checklist")).on_click(
                        cx.listener(|this, _, _, cx| {
                            let id = this.workspace_id();
                            this.update_settings(|s| s.setup_hidden.retain(|w| *w != id), cx);
                        }),
                    )
                })
                .child(if done {
                    icon("check", 12., c().green).into_any_element()
                } else {
                    div().size(px(6.)).mx(px(3.)).rounded_full().bg(rgb(c().orange)).into_any_element()
                })
                .child(step.chip()),
        );
    }
    row
}

/// Agent `index` of game `w` as an Overview row: its status icon and title (with its game in Workspaces
/// mode), what it did last, and when.
fn agent_row(view: &Hangar, (w, index): (usize, usize), now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let agent = &view.account.workspaces[w].agents[index];
    let last = agent.events.last();
    let summary = last.map(|e| plain(&line_of(agent, e).parts)).unwrap_or_default();
    let id = agent.id;
    link_row(eid("overview-agent", w * 1000 + index))
        .on_click(cx.listener(move |this, _, _, cx| this.open_in(w, Page::Agent(id), cx)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, e: &MouseDownEvent, _, cx| this.menu_in(w, MenuKind::Agent(id), e.position, cx)),
        )
        .child(view.glyph_in(w, index, agent.status(), 16.))
        .child(row_title(context(view, w, agent)).max_w(px(240.)).truncate())
        .child(meta(summary).flex_1().min_w_0().truncate())
        .child(div().w(px(72.)).flex_shrink_0().flex().justify_end().children(last.map(|e| time(ago(e.at, now)))))
        .into_any_element()
}

/// The game at a glance, beside the lists: the setup `steps` as chips when given, its experiences
/// with the key Hangar picks for each, its places and their sync, and the keys it uses.
fn glance(view: &Hangar, steps: Option<[(Step, bool); 5]>, now: SystemTime, cx: &mut Context<Hangar>) -> Div {
    let w = view.workspace();
    let row = |id: ElementId| {
        hover_fill(div().id(id), c().lift, c().lift_press)
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(28.))
            .px(px(8.))
            .mx(px(-8.))
            .rounded(px(6.))
            .cursor_pointer()
    };
    let experiences = hangar_core::Env::ALL.into_iter().enumerate().map(|(index, env)| {
        let experience = w.experience(env);
        let key = experience.and_then(|e| pick_key(&view.account.keys, e.universe_id, now));
        row(eid("glance-env", index))
            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Game, cx)))
            .child(div().w(px(36.)).text_color(rgb(c().text)).child(env.label()))
            .child(mono(experience.map_or("Not set".into(), |e| e.universe_id.to_string())).text_color(rgb(c().faint)))
            .child(div().flex_1())
            .child(match (experience, key) {
                (None, _) => div(),
                (Some(_), Some(key)) => row_with_gap(6.)
                    .min_w_0()
                    .child(icon("key", 12., c().muted))
                    .child(meta(key.name.clone()).truncate()),
                (Some(_), None) => meta("No key reaches it").text_color(rgb(c().red)),
            })
    });
    let places = w.places.iter().enumerate().map(|(index, place)| {
        row(eid("glance-place", index))
            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Places, cx)))
            .child(view.sync_dot(&place.name, 0, place.sync.state))
            .child(flex_cell().truncate().text_color(rgb(c().text)).child(place.name.clone()))
            .child(meta(sync_label(&place.sync, &place.mode)).text_color(rgb(c().faint)).truncate())
    });
    let warn = view.settings.expiry_warning.days();
    let keys = view.account.keys.iter().enumerate().filter(|(_, k)| w.uses(k)).map(|(index, key)| {
        let days = key.days_left(now);
        let color = match days {
            Some(0..=3) => c().red,
            Some(days) if days < warn => c().orange,
            _ => c().faint,
        };
        let when = match days {
            None => "No expiry".to_string(),
            Some(_) if key.expired(now) => "Expired".into(),
            Some(days) => format!("{days} d left"),
        };
        row(eid("glance-key", index))
            .on_click(cx.listener(move |this, _, window, cx| this.open_key(Some(index), window, cx)))
            .child(icon("key", 14., c().muted))
            .child(flex_cell().truncate().text_color(rgb(c().text)).child(key.name.clone()))
            .child(meta(when).text_color(rgb(color)))
    });
    let (experiences, places, keys): (Vec<_>, Vec<_>, Vec<_>) =
        (experiences.collect(), places.collect(), keys.collect());
    let heading = |text: &'static str| meta(text).font_weight(FontWeight::MEDIUM).mt(px(24.)).mb(px(4.));
    column_stack()
        .when_some(steps, |d, steps| d.child(heading("Setup").mt_0()).child(chips(steps, cx)))
        .child(heading("Experiences").when(steps.is_none(), |d| d.mt_0()))
        .children(experiences)
        .child(heading("Places"))
        .when(w.places.is_empty(), |d| d.child(meta("None yet").text_color(rgb(c().faint))))
        .children(places)
        .child(heading("Keys"))
        .when(keys.is_empty(), |d| d.child(meta("None yet").text_color(rgb(c().faint))))
        .children(keys)
}

/// Whether the current game's setup checklist shows: setup is incomplete and the user has not put
/// it away.
pub fn show_checklist(view: &Hangar, steps: &[(Step, bool); 5]) -> bool {
    steps.iter().any(|(_, done)| !done) && !view.settings.setup_hidden.contains(&view.workspace_id())
}

/// What needs the user, then the agents, of the games in scope. In Games mode the game's setup
/// checklist leads and its glance sits beside; a workspace leaves those to each game's pages.
pub fn overview(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let grouped = view.grouped();
    let steps = steps(view, now);
    let show_list = !grouped && show_checklist(view, &steps);

    let items = pending_in(view, false);
    let waiting = approvals(view, &items, false, now, cx);
    let keys = expiring(view, false, now);
    let needs = waiting.len() + keys.len();

    let (games, at_work) = (&view.account.workspaces, view.at_work());
    let mut order = by_attention_in(&view.account, &view.scope());
    order.retain(|&(w, i)| at_work[w][i]);
    let (active, done): (Vec<_>, Vec<_>) =
        order.into_iter().partition(|&(w, i)| !finished(games[w].agents[i].status()));
    let count = active.len() + done.len();
    // Settled agents wait under the sidebar's Earlier; Connect is for a game no agent worked in yet.
    let worked = view.scope().iter().any(|&w| !games[w].agents.is_empty());
    let mut rows: Vec<AnyElement> = active.iter().map(|&key| agent_row(view, key, now, cx)).collect();
    if active.is_empty() {
        // With nothing going, the finished ones are all there is to show, so no fold.
        rows.extend(done.iter().map(|&key| agent_row(view, key, now, cx)));
    } else if !done.is_empty() {
        let open = view.show_finished;
        rows.push(
            link_row("overview-finished")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_finished = !this.show_finished;
                    cx.notify();
                }))
                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint))
                .child(meta(format!("Finished {}", done.len())).text_color(rgb(c().faint)))
                .into_any_element(),
        );
        if open {
            rows.extend(done.iter().map(|&key| agent_row(view, key, now, cx)));
        }
    }

    // The page opens at its first section; the agent list itself gives the counts.
    let main = column_stack()
        .flex_1()
        .min_w_0()
        .max_w(px(620.))
        .when(show_list, |d| d.child(checklist(view, steps, cx)))
        .when(needs > 0, |d| {
            d.child(h2_count("Needs you", needs).when(!show_list, |d| d.mt_0()))
                .children(waiting)
                .children(expiring_rows(view, &keys, now, cx))
        })
        .child(h2_count("Agents", count).when(!show_list && needs == 0, |d| d.mt_0()))
        .child(if !rows.is_empty() {
            list_card(rows)
        } else if worked {
            empty("No agents at work.", None)
        } else {
            empty(
                "No agents yet.",
                Some(
                    button("overview-connect", "Connect an agent", Tone::Primary, None)
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Settings(Section::Agents), cx))),
                ),
            )
        });
    // Games mode's glance sits beside or under; its chips stand in for the checklist while it is
    // put away or done.
    let wide = view.width >= px(WIDE);
    let page = if grouped {
        column().child(main)
    } else if wide {
        let side = glance(view, (!show_list).then_some(steps), now, cx);
        div()
            .flex()
            .items_start()
            .gap(px(32.))
            .w_full()
            .max_w(px(620. + 32. + 280.))
            .mx_auto()
            .child(main)
            .child(side.w(px(280.)).flex_shrink_0().pt(px(3.)))
    } else {
        column().child(main).child(glance(view, (!show_list).then_some(steps), now, cx).max_w(px(620.)).mt(px(28.)))
    };
    column_stack()
        .size_full()
        .child(top_bar(icon("home", 16., c().muted), "Overview", None))
        .child(body("overview").child(page))
        .into_any_element()
}

pub fn inbox(view: &Hangar, now: SystemTime, cx: &mut Context<Hangar>) -> AnyElement {
    let items = pending(view);
    let waiting = approvals(view, &items, view.inbox_all, now, cx);
    let keys = expiring(view, view.inbox_all, now);
    // Workspaces mode has no switch: the switcher picks the games.
    let on = Some(usize::from(view.inbox_all));
    let scope = segmented(
        "inbox-scope",
        [("inbox-game", "This game", false), ("inbox-all", "All games", true)].map(|(id, label, all)| {
            segment(id, label, view.inbox_all == all).on_click(cx.listener(move |this, _, _, cx| {
                this.slide_from("inbox-scope", on);
                this.inbox_all = all;
                this.inbox_focus = 0;
                cx.notify();
            }))
        }),
        on,
        view.slid("inbox-scope"),
    );

    // The last approvals the user or the host decided, newest first.
    let mut decided: Vec<(usize, usize, usize, SystemTime)> = games(view, view.inbox_all)
        .into_iter()
        .flat_map(|w| {
            view.account.workspaces[w].agents.iter().enumerate().flat_map(move |(a, agent)| {
                agent.events.iter().enumerate().filter_map(move |(e, event)| match &event.kind {
                    EventKind::Approval(approval)
                        if matches!(
                            approval.state,
                            ApprovalState::Allowed | ApprovalState::AllowedForSession | ApprovalState::Denied
                        ) =>
                    {
                        Some((w, a, e, event.at))
                    }
                    _ => None,
                })
            })
        })
        .collect();
    decided.sort_by_key(|&(.., at)| std::cmp::Reverse(at));
    decided.truncate(DECIDED);

    let mut list = column();
    if waiting.is_empty() && keys.is_empty() {
        list = list.child(empty(
            "Nothing waits on you. Approvals come from rules set to Ask.",
            Some(
                button("inbox-rules", "Open Rules", Tone::Secondary, Some("shield"))
                    .on_click(cx.listener(|this, _, _, cx| this.go(Page::Rules, cx))),
            ),
        ));
    }
    list = list.children(waiting).children(expiring_rows(view, &keys, now, cx));
    if !decided.is_empty() {
        let open = view.decided_open;
        list = list.child(
            row_with_gap(6.)
                .id("inbox-decided")
                .mt(px(24.))
                .h(px(28.))
                .cursor_pointer()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(c().faint))
                .hover(|s| s.text_color(rgb(c().text)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.decided_open = !this.decided_open;
                    cx.notify();
                }))
                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 14., c().faint))
                .child(div().text_size(TEXT_SM).child(format!("Recently decided {}", decided.len()))),
        );
        if open {
            for (w, agent, event, _) in decided {
                list = list.child(activity_row(view, (w, agent, event), now, cx));
            }
        }
    }
    column_stack()
        .size_full()
        .child(
            // Counts what the page lists, approvals and expiring keys, as the sidebar badge does.
            top_bar(icon("inbox", 16., c().muted), "Inbox", Some(format!("{} waiting", items.len() + keys.len())))
                .child(div().flex_1())
                .when(items.len() > 1, |d| {
                    d.child(
                        row_with_gap(6.)
                            .mr(px(12.))
                            .child(keycaps("J K"))
                            .child(meta("to move").text_color(rgb(c().faint))),
                    )
                })
                .when(!view.grouped(), |d| d.child(scope)),
        )
        .child(body("inbox").child(list))
        .into_any_element()
}

/// Event `event` of agent `agent` of game `w` as an Activity row: the agent, the event, its time.
/// An approval still waiting is one line that opens the Inbox.
fn activity_row(
    view: &Hangar,
    (w, agent_index, event): (usize, usize, usize),
    now: SystemTime,
    cx: &mut Context<Hangar>,
) -> Div {
    let agent = &view.account.workspaces[w].agents[agent_index];
    let agent_id = agent.id;
    let e = &agent.events[event];
    let key = (w * 1000 + agent_index) * 10_000 + event;
    let line = line_of(agent, e);
    // A text in a flex row keeps to one line unless its box may shrink (`min_w_0`), so the sentence
    // wraps at the row's width rather than running under the time.
    let mut text = div().flex().flex_wrap().gap_x(px(8.)).child(div().min_w_0().child(rich(&line.parts)));
    match &e.kind {
        EventKind::Changed { files, added, removed, .. } => {
            text = text
                .child(div().text_color(rgb(c().green)).child(format!("+{added}")))
                .child(div().text_color(rgb(c().red)).child(format!("-{removed}")))
                .child(meta(files.join(", ")).text_color(rgb(c().faint)).truncate());
        }
        EventKind::Approval(approval) if approval.state == ApprovalState::Pending => {
            text = text.child(
                link(eid("activity-inbox", key), "Open Inbox")
                    .text_size(TEXT_SM)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_in(w, Page::Inbox, cx))),
            );
        }
        _ => {}
    }
    let who = row_with_gap(6.)
        .id(eid("activity-agent", key))
        .w(px(170.))
        .flex_shrink_0()
        .h(px(30.))
        .mt(px(2.))
        .cursor_pointer()
        .text_size(TEXT_SM)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(c().muted))
        .hover(|s| s.text_color(rgb(c().title)))
        .on_click(cx.listener(move |this, _, _, cx| this.open_in(w, Page::Agent(agent_id), cx)))
        .child(crate::status_icon::icon(agent.status(), 14.))
        .child(div().min_w_0().truncate().child(context(view, w, agent)));
    div()
        .flex()
        .gap(px(12.))
        .child(who)
        .child(event_row(line.icon, line.color, text, Some(ago(e.at, now))).flex_1().min_w_0())
}

/// How many Activity events show at first, and how many more each "Show older" adds.
pub const ACTIVITY_PAGE: usize = 200;

/// The items of Activity's list that are only space: one above its rows and one below them.
pub const ACTIVITY_SPACE: usize = 2;

/// Activity's filter as it applies: an agent filter whose agent left the games in view (removed,
/// or another game picked) lapses.
fn activity_filter(view: &Hangar) -> Filter {
    let games = &view.account.workspaces;
    let scope = view.scope();
    let agent = view.activity.agent.filter(|id| scope.iter().any(|&w| games[w].agents.iter().any(|a| a.id == *id)));
    Filter { agent, ..view.activity }
}

/// The events Activity shows, as (game, agent, event), newest first, and how many match in all.
/// Only the newest `activity_shown` are sorted: weeks of agents add up to thousands.
fn activity_rows(view: &Hangar) -> (Vec<(usize, usize, usize)>, usize) {
    let games = &view.account.workspaces;
    let filter = activity_filter(view);
    let mut all: Vec<(usize, usize, usize)> = view
        .scope()
        .into_iter()
        .flat_map(|w| games[w].agents.iter().enumerate().map(move |(agent, a)| (w, agent, a)))
        .filter(|(.., a)| filter.agent.is_none_or(|id| a.id == id))
        .flat_map(|(w, agent, a)| {
            a.events.iter().enumerate().filter_map(move |(event, e)| {
                let kind = filter.kind.is_none_or(|kind| Kind::of(&e.kind) == Some(kind));
                (kind && (!filter.errors || is_error(&e.kind))).then_some((w, agent, event))
            })
        })
        .collect();
    let count = all.len();
    let newest =
        |&(w, agent, event): &(usize, usize, usize)| std::cmp::Reverse(games[w].agents[agent].events[event].at);
    if view.activity_shown < count {
        all.select_nth_unstable_by_key(view.activity_shown, newest);
        all.truncate(view.activity_shown);
    }
    all.sort_by_key(newest);
    (all, count)
}

/// Activity's rows as its list draws them: `activity_rows` once per frame, before the page draws.
#[derive(Default)]
pub struct ActivityRows {
    pub rows: Vec<(usize, usize, usize)>,
    /// The events that match, shown or not.
    pub count: usize,
    /// Each row's event as (agent, event), which outlast an agent's place in the list.
    keys: Vec<(AgentId, usize)>,
}

impl Hangar {
    /// Brings Activity's rows and its list up to date while it shows. New events come in on top:
    /// the rows already there keep their place under the pointer, and at the top the new ones
    /// show. Leaving the page (`forget_activity`) starts it at the top again.
    pub fn prepare_activity(&mut self) {
        if self.page != Page::Activity {
            return;
        }
        let (rows, count) = activity_rows(self);
        let games = &self.account.workspaces;
        let keys: Vec<(AgentId, usize)> = rows.iter().map(|&(w, a, event)| (games[w].agents[a].id, event)).collect();
        let list = &self.activity_list;
        if keys != self.activity_rows.keys {
            sync_list(list, 1, &self.activity_rows.keys, &keys);
            // Rows that start over do so from the first: show the space above it too.
            if list.logical_scroll_top() == (ListOffset { item_ix: 1, offset_in_item: px(0.) }) {
                list.scroll_to(ListOffset::default());
            }
        }
        // After the rows, "Show older" while some are left out.
        let (had, has) = (list.item_count() - ACTIVITY_SPACE - rows.len(), usize::from(count > rows.len()));
        if had != has {
            splice_list(list, 1 + rows.len()..1 + rows.len() + had, has);
        }
        self.activity_rows = ActivityRows { rows, count, keys };
    }

    /// Forgets Activity's rows, so it opens at the top next time.
    pub fn forget_activity(&mut self) {
        self.activity_rows = ActivityRows::default();
        self.activity_list.reset(ACTIVITY_SPACE);
    }

    /// Item `index` of Activity's list: the space above its rows, a row, "Show older" while some are
    /// left out, or the space below them.
    fn activity_item(&mut self, index: usize, cx: &mut Context<Hangar>) -> AnyElement {
        let Some(index) = index.checked_sub(1) else { return div().h(px(32.)).into_any_element() };
        let item = match self.activity_rows.rows.get(index) {
            Some(&(w, agent, event)) => {
                let id = self.account.workspaces[w].agents[agent].id;
                let row = activity_row(self, (w, agent, event), SystemTime::now(), cx).into_any_element();
                self.settle(id, event, row)
            }
            None => {
                let older = self.activity_rows.count.saturating_sub(self.activity_rows.rows.len());
                if older == 0 || index > self.activity_rows.rows.len() {
                    return div().h(px(64.)).into_any_element();
                }
                link_row("activity-older")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.activity_shown += ACTIVITY_PAGE;
                        cx.notify();
                    }))
                    .child(meta(format!("Show {} older of {older}", older.min(ACTIVITY_PAGE))))
                    .into_any_element()
            }
        };
        column().max_w(px(960.)).child(item).into_any_element()
    }
}

/// What agents did in the games in scope, newest first, filtered by kind, agent and errors. Its
/// list draws only the rows in view (see `Hangar::prepare_activity`).
pub fn activity(view: &Hangar, cx: &mut Context<Hangar>) -> AnyElement {
    let games = &view.account.workspaces;
    let filter = activity_filter(view);

    let on = Some(filter.kind.map_or(0, |kind| Kind::ALL.iter().position(|k| *k == kind).unwrap_or(0) + 1));
    let kinds = segmented(
        "activity-kind",
        std::iter::once(None).chain(Kind::ALL.map(Some)).enumerate().map(|(index, kind)| {
            segment(eid("activity-kind", index), kind.map_or("All", Kind::label), on == Some(index)).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.slide_from("activity-kind", on);
                    this.activity.kind = kind;
                    cx.notify();
                }),
            )
        }),
        on,
        view.slid("activity-kind"),
    );
    let agent_name = filter
        .agent
        .and_then(|id| games.iter().flat_map(|w| &w.agents).find(|a| a.id == id))
        .map_or("All agents".to_string(), |a| a.title.clone());
    let filters = div()
        .flex()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .min_h(px(48.))
        .px(px(20.))
        .py(px(10.))
        .border_b_1()
        .border_color(rgb(c().border))
        .child(kinds)
        .child(
            // A long agent title truncates rather than widening the bar.
            menu_button(button("activity-agent", agent_name, Tone::Secondary, Some("bot")), "activity-agent")
                .max_w(px(240.))
                .pr(px(8.))
                .child(icon("chevron-down", 14., c().muted))
                .when(filter.agent.is_some(), |d| d.border_color(rgb(c().edge)))
                .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                    let at = under("activity-agent", Anchor::TopLeft, e.position());
                    this.open_menu(MenuKind::ActivityAgent, at, Anchor::TopLeft, cx)
                })),
        )
        .child(
            row_with_gap(8.)
                .id("activity-errors")
                .h(px(28.))
                .px(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if filter.errors { c().text } else { c().muted }))
                .hover(|s| s.text_color(rgb(c().text)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.activity.errors = !this.activity.errors;
                    cx.notify();
                }))
                .child(check(filter.errors))
                .child("Errors only"),
        );

    let count = view.activity_rows.count;
    let rows = if count == 0 {
        let filtered = filter != Filter::default();
        let none = match filtered {
            false => "Nothing yet. What agents do here shows up as they work.",
            true => "Nothing matches these filters.",
        };
        let clear = filtered.then(|| {
            button("activity-clear", "Clear filters", Tone::Secondary, None).on_click(cx.listener(|this, _, _, cx| {
                this.activity = Filter::default();
                cx.notify();
            }))
        });
        body("activity").child(column().max_w(px(960.)).child(empty(none, clear))).into_any_element()
    } else {
        // As `body`, whose padding it keeps, but only the rows in view are drawn. A list ignores its
        // side padding, so the box around it holds that, and its first and last items are the rest.
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .px(px(72.))
            .child(
                list(view.activity_list.clone(), cx.processor(|this, index, _, cx| this.activity_item(index, cx)))
                    .size_full(),
            )
            .vertical_scrollbar(&view.activity_list)
            .into_any_element()
    };
    column_stack()
        .size_full()
        .child(top_bar(
            icon("pulse", 16., c().muted),
            "Activity",
            Some(if count == 1 { "1 event".into() } else { format!("{count} events") }),
        ))
        .child(filters)
        .child(rows)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::SystemTime;

    use hangar_core::{Event, EventKind, Finish, Status, demo};

    // Not `super::*`: GPUI's own `test` attribute would come with it.
    use super::{by_attention_in, entries};

    #[test]
    fn agents_sort_by_what_needs_the_user() {
        let now = SystemTime::now();
        let account = demo::account(now, Path::new("games"));
        let status = |(w, a): (usize, usize)| account.workspaces[w].agents[a].status();
        let statuses: Vec<Status> = by_attention_in(&account, &[0]).into_iter().map(status).collect();
        // The shop agent waits on an approval, the UI pass runs, the migration is done.
        assert_eq!(statuses, [Status::Waiting, Status::Running, Status::Done]);
        // Across games, Tycoon Tower's waiting agent is newer than MyGame's, so it leads.
        let across: Vec<(usize, Status)> =
            by_attention_in(&account, &[0, 2]).into_iter().map(|key| (key.0, status(key))).collect();
        assert_eq!(&across[..2], [(2, Status::Waiting), (0, Status::Waiting)]);
    }

    #[test]
    fn activity_never_reorders_agents_within_a_group() {
        let now = SystemTime::now();
        let mut account = demo::account(now, Path::new("games"));
        let agents = &mut account.workspaces[0].agents;
        // The running agent finishes, so two agents are done.
        let running = agents.iter().position(|a| a.status() == Status::Running).unwrap();
        agents[running].finish(Finish::Done, None, now);
        let before = by_attention_in(&account, &[0]);
        // The done agent listed last does something new; it stays where it was.
        let (_, last) = *before.last().unwrap();
        let later = now + std::time::Duration::from_secs(1);
        let event = Event { at: later, kind: EventKind::Playtest { players: 1, result: "ok".into() } };
        account.workspaces[0].agents[last].events.push(event);
        assert_eq!(by_attention_in(&account, &[0]), before);
    }

    #[test]
    fn runs_of_studio_calls_fold_into_one_entry() {
        let now = SystemTime::now();
        let event = |kind| Event { at: now, kind };
        let tool = || event(EventKind::StudioTool { tool: "get_instance".into(), change: None });
        let luau =
            |error: Option<&str>| event(EventKind::RanLuau { code: "print(1)".into(), error: error.map(Into::into) });
        let events =
            vec![event(EventKind::Started), tool(), tool(), tool(), luau(None), luau(None), luau(Some("oops")), tool()];
        // Three tool calls fold; two Luau runs stay apart; a failed run breaks a run.
        assert_eq!(entries(&events), vec![0..1, 1..4, 4..5, 5..6, 6..7, 7..8]);
    }
}

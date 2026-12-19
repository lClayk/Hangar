//! The Studio tools: each is a `studio` call (the bridge's Tools.luau) or a Luau run, and the reply
//! as compact text an agent reads quickly: canonical paths ("Workspace/Map/Door"), the file each
//! synced instance comes from, truncation with a hint, and what two-way sync wrote.
//!
//! A script synced from a `.luau` or `.lua` file is edited in that file, never only in Studio;
//! Hangar Sync then brings Studio up to date. Everything else changes in Studio, and the host
//! writes edits to synced instances back to their files (two-way sync).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hangar_control::{
    FilesSynced, HostKind, Level, LuauContext, LuauResult, MAX_RENDER_WIDTH, OutputLine, Playtest, RECORD_SECS,
    RENDER_WIDTH, ReadOutput, Record, Render, Rendered, RunLuau, StudioCall, StudioReply, StudioTool, StudioWrite,
    SyncCall, SyncReply, Video, VideoSound,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::session::{OUTSIDE, Session};
use crate::tools::Reply;

/// Lines `script read` shows at most.
const MAX_READ_LINES: usize = 400;
/// Output lines a read shows at most, the newest; a Luau run's own prints too.
pub const OUTPUT_LINES: u32 = 200;
/// Characters of a Luau run's return value a reply shows at most.
const MAX_VALUE: usize = 20_000;
/// The first warnings and errors a playtest run shows when its newest lines leave them out.
const FIRST_PROBLEMS: u32 = 20;
/// How long a playtest run lets its last Output reach Hangar before stopping (the bridge sends it
/// every half second).
const OUTPUT_SETTLE: Duration = Duration::from_millis(700);

thread_local! {
    /// Why a Studio call on this thread could not confirm Studio had the latest file edits (Rojo or
    /// Argon syncs the place, or a tool that only reads ran while Hangar sync could not finish).
    /// Each tool call runs on a thread of its own; `tools::run` adds the note to that tool's reply
    /// once.
    static UNVERIFIED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Paths this thread's Studio calls read where several siblings share a name, read as the first
    /// (bridge 23), each said once; `tools::run` adds them to the tool's reply.
    static AMBIGUOUS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Takes the note this thread's Studio calls left (see `UNVERIFIED`).
pub fn take_unverified() -> Option<String> {
    UNVERIFIED.take()
}

/// Takes what this thread's Studio calls said of shared names (see `AMBIGUOUS`).
pub fn take_ambiguous() -> Vec<String> {
    AMBIGUOUS.take()
}

/// Runs a Studio tool. A missing Studio, outside the app, gets how to connect one.
pub fn call(session: &Session, tool: StudioTool, args: Value, context: LuauContext) -> Result<StudioReply, String> {
    let reply = session.call(&StudioCall { tool, args, context }).map_err(|error| hint(session, error))?;
    let unsynced = reply.result.get("unsynced").and_then(Value::as_str).map(str::to_string);
    if let Some(note) = reply.unverified.clone().or(unsynced) {
        UNVERIFIED.set(Some(note));
    }
    let said = reply.result.get("ambiguous").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    AMBIGUOUS.with_borrow_mut(|ambiguous| {
        for said in said {
            if !ambiguous.iter().any(|known| known == said) {
                ambiguous.push(said.to_string());
            }
        }
    });
    Ok(reply)
}

/// `error`, saying what to do when no Studio is connected: in the app, open the lane again (its
/// Studio connects on its own); elsewhere, connect one from Studio.
pub fn hint(session: &Session, error: String) -> String {
    if !error.starts_with("No Studio with Hangar's bridge is connected") {
        return error;
    }
    match session.host() {
        HostKind::App => "Your Studio is not open: the user closed it, or it closed after sitting idle. lane open \
            opens one again."
            .into(),
        _ => format!(
            "No Studio is connected. In Studio, click Hangar in the Plugins tab, then Connect on port {}.",
            session.port()
        ),
    }
}

/// `path` as an agent reads it: relative to the working directory when inside it, with forward
/// slashes, and "." for the working directory itself.
pub fn shown(cwd: &Path, path: &str) -> String {
    match Path::new(path).strip_prefix(cwd) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".into(),
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.replace('\\', "/"),
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// "Workspace/Door [Part]  src/Door.model.json", the class left out when it is the name.
fn line(cwd: &Path, name: &str, item: &Value) -> String {
    line_with(cwd, name, text(&item["class"]), item["file"].as_str())
}

/// `line` from an instance's class and file.
fn line_with(cwd: &Path, name: &str, class: &str, file: Option<&str>) -> String {
    let mut out = name.to_string();
    if !class.is_empty() && hangar_core::path_names(name).last().is_none_or(|last| class != last.as_str()) {
        let _ = write!(out, " [{class}]");
    }
    if let Some(file) = file {
        let _ = write!(out, "  {}", shown(cwd, file));
    }
    out
}

/// What two-way sync wrote for a change, as lines to add to its reply. `note` says the change
/// lives only in Studio, for a host that syncs files when nothing was written.
fn wrote(out: &mut String, wrote: Option<&StudioWrite>, only_studio: bool) {
    match wrote {
        Some(write) => {
            if !write.files.is_empty() {
                let _ = write!(out, "\nWritten to files: {}.", write.files.join(", "));
            }
            for skipped in &write.skipped {
                let _ = write!(out, "\nNot written: {skipped}");
            }
        }
        None if only_studio => out.push_str(ONLY_STUDIO),
        None => {}
    }
}

/// What becomes of a change two-way sync did not write (see `wrote`).
const ONLY_STUDIO: &str = "\nIt lives only in Studio. As a lane's Studio closes, Hangar saves the instances no file \
                           holds to .hangar/unsaved; an edit nothing saves (a service's property, a published \
                           lane's own instances) keeps it open instead.";

/// Whether the host syncs files, so a change to something without a file is worth a note.
fn syncs(session: &Session) -> bool {
    session.host() != HostKind::Studio
}

pub fn luau(session: &Session, result: LuauResult) -> Result<String, String> {
    let returned = match (&result.ok, &result.value) {
        (true, Value::Null) => "Returned nothing.".to_string(),
        // Text of several lines reads as it is, not as one escaped JSON string.
        (true, Value::String(text)) if text.contains('\n') => format!("Returned:\n{text}"),
        (true, value) => format!("Returned {value}"),
        (false, Value::String(error)) => error.clone(),
        (false, value) => value.to_string(),
    };
    let mut out = crate::tools::capped(returned, MAX_VALUE, "Return less, or a part at a time.");
    output_lines(&mut out, &result.output);
    wrote(&mut out, result.wrote.as_ref(), false);
    if let Some(unverified) = &result.unverified {
        let _ = write!(out, "\n{unverified}");
    }
    match result.ok {
        true => Ok(out),
        false => {
            out.push_str(&unscriptable(&out));
            Err(hint(session, out))
        }
    }
}

/// The answer to a Studio command that ran past its caller's wait (see `LateCommand`), as that
/// tool's reply where it reads from the result alone, else the result itself.
pub fn late(session: &Session, late: Value) -> Result<String, String> {
    let cwd = &session.folder();
    let result = &late["result"];
    let text = match (text(&late["action"]), text(&late["tool"])) {
        ("luau", _) => return luau(session, serde_json::from_value(result.clone()).map_err(|e| e.to_string())?),
        (_, "tree") => tree(cwd, result),
        (_, "search") => search(cwd, result),
        (_, "inspect") => inspect(cwd, result),
        (_, "selection") => selection(cwd, result),
        _ => crate::tools::capped(result.to_string(), MAX_VALUE, "Read what it changed with inspect."),
    };
    Ok(format!("Studio finished it:\n{text}"))
}

/// What sync does with a property scripts cannot read, for Luau that failed reading one: Roblox
/// says only "RejectCharacterDeletions is not a valid member of Workspace "Workspace"". Empty
/// for any other error.
fn unscriptable(error: &str) -> String {
    let Some((head, rest)) = error.split_once(" is not a valid member of ") else { return String::new() };
    let property = head.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or_default();
    let class = rest.split([' ', '"']).next().unwrap_or_default();
    if !hangar_sync::unscriptable(class, property) {
        return String::new();
    }
    format!(
        "\n{class}.{property} is a property scripts can neither read nor set, so no Studio tool or sync reaches it \
         in an open Studio. Place files hold it: a lane built from the files has the project file's value, and sync \
         build makes a place with it. In an open Studio only the user sets it, in the Properties window."
    )
}

/// A Luau run's prints, the last OUTPUT_LINES of them.
fn output_lines(out: &mut String, lines: &[OutputLine]) {
    if lines.is_empty() {
        return;
    }
    out.push_str("\nOutput:");
    let shown = &lines[lines.len().saturating_sub(OUTPUT_LINES as usize)..];
    if shown.len() < lines.len() {
        let _ = write!(out, "\n(Only the last {} of {} printed lines.)", shown.len(), lines.len());
    }
    for line in shown {
        let _ = write!(out, "\n{}", line.text);
    }
}

/// Studio's Output lines, oldest first, a run of the same line once with how many times it came.
/// Where a playtest printed some, each run of lines from one context (edit, server, client) starts
/// with its name in brackets. `cut` says older lines were left out. Lines other Studio plugins
/// printed are left out and counted at the end, unless `plugins`.
pub fn output(lines: &[OutputLine], cut: bool, plugins: bool) -> String {
    let theirs = lines.iter().filter(|line| line.plugin && !plugins && !in_stack(&line.text)).count();
    let lines: Vec<&OutputLine> = lines.iter().filter(|line| plugins || !line.plugin).collect();
    let left_out = match theirs {
        0 => String::new(),
        1 => "1 line from another plugin".into(),
        n => format!("{n} lines from other plugins"),
    };
    let how = "studio_output with all and plugins true shows them";
    if lines.is_empty() {
        return match theirs {
            0 => "No new output.".into(),
            _ => format!("No new output besides {left_out}; {how}."),
        };
    }
    let mut out = String::new();
    if cut {
        let _ = writeln!(out, "(Only the newest {} lines.)", lines.len());
    }
    let tagged = lines.iter().any(|line| line.context != LuauContext::Edit);
    let mut context = None;
    let mut rest = lines.as_slice();
    while let Some(line) = rest.first() {
        if tagged && context != Some(line.context) {
            context = Some(line.context);
            let name = serde_json::to_value(line.context).ok();
            let _ = writeln!(out, "[{}]", name.as_ref().and_then(Value::as_str).unwrap_or_default());
        }
        // Studio prints an error's stack as lines between Stack Begin and Stack End: one line here.
        if line.text == "Stack Begin" {
            let frames: Vec<String> =
                rest[1..].iter().take_while(|next| next.text != "Stack End").map(|next| frame(&next.text)).collect();
            let _ = writeln!(out, "  at {}", frames.join(", "));
            rest = &rest[(frames.len() + 2).min(rest.len())..];
            continue;
        }
        let key = (line.level, &line.text, line.context);
        let run = rest.iter().take_while(|next| (next.level, &next.text, next.context) == key).count();
        let level = serde_json::to_value(line.level).ok();
        if let Some(level) = level.as_ref().and_then(Value::as_str).filter(|level| *level != "output") {
            let _ = write!(out, "{level}: ");
        }
        out.push_str(&line.text);
        if run > 1 {
            let _ = write!(out, " (x{run})");
        }
        out.push('\n');
        rest = &rest[run..];
    }
    if theirs > 0 {
        let _ = write!(out, "({left_out} left out; {how}.)");
    }
    out.trim_end().to_string()
}

/// Whether `text` is a line of an error's stack, which shows with the error as one line.
fn in_stack(text: &str) -> bool {
    text == "Stack Begin" || text == "Stack End" || text.starts_with("Script '")
}

/// "Script 'ServerScriptService.Main', Line 3" as "ServerScriptService.Main:3".
fn frame(text: &str) -> String {
    let parsed = text.strip_prefix("Script '").and_then(|rest| rest.split_once("', Line "));
    parsed.map_or_else(|| text.to_string(), |(script, line)| format!("{script}:{line}"))
}

/// Studio's Output since the session last read it (or all Hangar keeps, with `all`), at most
/// `limit` lines, the newest, only those at least as severe as `level` and holding `contains` when
/// given, and those other plugins printed only with `plugins`. A read with `contains` is a search:
/// the session's next read still starts where it would have.
pub fn read_output(
    session: &Session,
    all: bool,
    limit: Option<u32>,
    level: Option<Level>,
    contains: Option<String>,
    plugins: bool,
) -> Result<String, String> {
    let after = if all { None } else { Some(session.output_seen()) };
    let search = contains.is_some();
    let (lines, cut) = newest(session, after, limit.unwrap_or(OUTPUT_LINES), level, contains)?;
    if let Some(last) = lines.last().filter(|_| !search) {
        session.saw_output(last.seq);
    }
    Ok(output(&lines, cut, plugins))
}

/// The newest `limit` Output lines after `after` (at least as severe as `level`, holding
/// `contains`), and whether older ones were left out: one more is asked for, to tell.
fn newest(
    session: &Session,
    after: Option<u64>,
    limit: u32,
    level: Option<Level>,
    contains: Option<String>,
) -> Result<(Vec<OutputLine>, bool), String> {
    let read = ReadOutput { after, limit: Some(limit.saturating_add(1)), level, contains, ..ReadOutput::default() };
    let mut lines = session.call(&read)?.lines;
    let cut = lines.len() > limit as usize;
    if cut {
        lines = lines.split_off(lines.len() - limit as usize);
    }
    Ok((lines, cut))
}

/// The `playtest` tool's actions.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaytestAction {
    Run,
    Start,
    Stop,
    Status,
    Add,
    Leave,
    Simulate,
}

#[derive(Deserialize)]
pub struct PlaytestArgs {
    action: PlaytestAction,
    players: Option<u8>,
    seconds: Option<u64>,
    code: Option<String>,
    client_code: Option<String>,
    /// Run `code` and `client_code` among the game's scripts, as `run_luau` game does.
    #[serde(default)]
    game: bool,
    /// Seconds `code` and `client_code` may each run, as `run_luau` timeout.
    timeout: Option<u64>,
    /// Test args the playtest starts with.
    args: Option<Value>,
    /// What the playtest returns as it stops.
    value: Option<Value>,
    player: Option<String>,
    context: Option<LuauContext>,
    device: Option<Value>,
    network: Option<Value>,
}

/// Seconds a playtest run waits for its players to load, at most (the bridge's command limit is 60).
const PLAYER_WAIT: u64 = 45;
/// Seconds a playtest run waits instead on a bridge too old to say when players loaded.
const OLD_BRIDGE_WAIT: u64 = 5;
/// The most extra seconds a playtest run waits.
const MAX_RUN_SECONDS: u64 = 60;

/// Whether `error` says the Studio's bridge is too old for what was asked.
fn too_old(error: &str) -> bool {
    error.contains("Update the bridge")
}

/// The `playtest` tool.
pub fn playtest(session: &Session, args: PlaytestArgs) -> Result<String, String> {
    match args.action {
        PlaytestAction::Run => playtest_run(session, &args),
        PlaytestAction::Start => {
            if let Some(test_args) = &args.args {
                call(session, StudioTool::Test, json!({ "args": test_args }), LuauContext::Edit)?;
            }
            let players = args.players.unwrap_or(1);
            let (_, note) = start(session, players).inspect_err(|_| forget_args(session, &args))?;
            let running = match players {
                0 => "Playtest running, the server only. It takes context server.".to_string(),
                1 => "Playtest running, solo. Its server takes context server, its client context client.".into(),
                players => format!(
                    "Playtest running: a server and {players} clients. Its server takes context server, a client \
                     context client with player."
                ),
            };
            Ok(format!("{running} {note}").trim_end().to_string())
        }
        PlaytestAction::Stop => {
            if let Some(value) = &args.value {
                call(session, StudioTool::Test, json!({ "value": value }), LuauContext::Server)?;
            }
            session.call(&Playtest::Stop).map_err(|error| hint(session, error))?;
            let mut out = "Playtest stopped.".to_string();
            returned(session, &mut out);
            Ok(out)
        }
        PlaytestAction::Status => match call(session, StudioTool::Players, json!({}), LuauContext::Server) {
            Ok(reply) => Ok(format!("Playtest running. {}", players_line(&reply.result["players"]))),
            Err(error) if ended(&error) => Ok("No playtest is running.".into()),
            Err(error) => Err(error),
        },
        PlaytestAction::Add => {
            let count = args.players.unwrap_or(1);
            if !(1..=8).contains(&count) {
                return Err("players takes 1 to 8: a playtest holds 8 at most.".into());
            }
            let reply = call(session, StudioTool::AddPlayers, json!({ "count": count }), LuauContext::Server)?;
            Ok(format!("Added {count}; {} players now.", reply.result["players"]))
        }
        PlaytestAction::Leave => {
            let reply = call(session, StudioTool::Leave, json!({ "player": args.player }), LuauContext::Client)?;
            Ok(format!("{}'s client leaves the playtest.", text(&reply.result["leaving"])))
        }
        PlaytestAction::Simulate => simulate(session, &args),
    }
}

/// Whether a playtest call failed because no playtest runs (any more).
fn ended(error: &str) -> bool {
    error.starts_with("No playtest is running")
}

/// Drop the test args set for a playtest that did not start, so the next one does not take them.
fn forget_args(session: &Session, args: &PlaytestArgs) {
    if args.args.is_some() {
        let _ = call(session, StudioTool::Test, json!({ "args": {} }), LuauContext::Edit);
    }
}

/// Note what the last playtest returned as it stopped, if anything (bridge 18).
fn returned(session: &Session, out: &mut String) {
    let Ok(reply) = call(session, StudioTool::Test, json!({}), LuauContext::Edit) else { return };
    let result = &reply.result["result"];
    if !result.is_null() && result != &json!({}) && result != &json!([]) {
        let _ = write!(out, "\nIt returned {result}");
    }
}

/// "Players: Player1 (spawned), Player2 (joining)".
fn players_line(players: &Value) -> String {
    let players = players.as_array().map(Vec::as_slice).unwrap_or_default();
    if players.is_empty() {
        return "No players.".into();
    }
    let each: Vec<String> = players
        .iter()
        .map(|p| {
            let state = match (p["bridge"].as_bool() == Some(true), p["character"].as_bool() == Some(true)) {
                (true, true) => "spawned",
                (true, false) => "no character",
                (false, _) => "joining",
            };
            format!("{} ({state})", text(&p["name"]))
        })
        .collect();
    format!("Players: {}.", each.join(", "))
}

/// The names of the playtest's players, as the server lists them.
fn player_names(session: &Session) -> Result<Vec<String>, String> {
    let reply = call(session, StudioTool::Players, json!({}), LuauContext::Server)?;
    let players = reply.result["players"].as_array().map(Vec::as_slice).unwrap_or_default();
    Ok(players.iter().filter_map(|p| p["name"].as_str().map(str::to_string)).collect())
}

/// Simulate a device or network in Edit mode or a client (`player` all: each client).
fn simulate(session: &Session, args: &PlaytestArgs) -> Result<String, String> {
    let context = args.context.unwrap_or(LuauContext::Client);
    let mut body = json!({});
    if let Some(device) = &args.device {
        body["device"] = device.clone();
    }
    if let Some(network) = &args.network {
        body["network"] = network.clone();
    }
    let players = match (&args.player, context) {
        (Some(all), LuauContext::Client) if all == "all" => player_names(session)?.into_iter().map(Some).collect(),
        _ => vec![args.player.clone()],
    };
    let mut lines = Vec::new();
    for player in players {
        let mut body = body.clone();
        if let Some(player) = &player {
            body["player"] = json!(player);
        }
        let result = call(session, StudioTool::Simulate, body, context)?.result;
        let who = match (context, &player) {
            (LuauContext::Edit, _) => "Edit".to_string(),
            (_, Some(player)) => player.clone(),
            _ => "First client".to_string(),
        };
        lines.push(format!("{who}: {}", simulated(&result)));
    }
    Ok(lines.join("\n"))
}

/// What a client simulates: "device iPhone 14 (390x844, Portrait), network 150 ms each way...".
fn simulated(result: &Value) -> String {
    let mut out = match (text(&result["device"]), result["name"].as_str()) {
        ("default" | "", _) => "no device".to_string(),
        (device, Some(name)) => format!("device {device} ({name})"),
        (device, None) => format!("device {device}"),
    };
    // Its form and pixel density from bridge 24.
    let density = result["density"].as_f64().map(|dpi| format!("{dpi:.0} dpi"));
    let details: Vec<&str> = [&result["form"], &result["resolution"], &result["orientation"]]
        .into_iter()
        .filter_map(Value::as_str)
        .chain(density.as_deref())
        .collect();
    if !details.is_empty() {
        let _ = write!(out, " ({})", details.join(", "));
    }
    if let Some(network) = result["network"].as_object() {
        let number = |key: &str| network.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        let _ = write!(
            out,
            ", network delay {}/{} ms, jitter {}/{} ms, loss {}/{}% (in/out)",
            number("InboundNetworkMinDelayMs"),
            number("OutboundNetworkMinDelayMs"),
            number("InboundNetworkJitterMs"),
            number("OutboundNetworkJitterMs"),
            number("InboundNetworkLossPercent"),
            number("OutboundNetworkLossPercent")
        );
    }
    if let Some(devices) = result["devices"].as_array() {
        let ids: Vec<&str> = devices.iter().filter_map(Value::as_str).collect();
        let _ = write!(out, "\nDevice ids: {}", ids.join(", "));
    }
    out
}

/// A code result in a playtest run's answer: "<who> returned 3", what it printed, or why it failed.
/// Cut as `luau` cuts a run's, so the rest of the answer (other results, the playtest's Output)
/// stays within the reply.
fn ran(out: &mut String, who: &str, ran: Result<LuauResult, String>) {
    let cut = |text: String| crate::tools::capped(text, MAX_VALUE, "Return less, or a part at a time.");
    match ran {
        Ok(result) => {
            let said = match (result.ok, &result.value) {
                (true, Value::Null) => format!("{who} returned nothing."),
                (true, Value::String(text)) if text.contains('\n') => format!("{who} returned:\n{text}"),
                (true, value) => format!("{who} returned {value}"),
                (false, value) => format!("{who} failed: {}", value.as_str().map_or(value.to_string(), str::to_string)),
            };
            let _ = write!(out, "\n{}", cut(said));
            // What the code printed comes back with its result, not in the playtest's Output.
            if !result.output.is_empty() {
                let shown = &result.output[result.output.len().saturating_sub(OUTPUT_LINES as usize)..];
                let _ = write!(out, "\n{who} printed:");
                if shown.len() < result.output.len() {
                    let _ = write!(out, "\n(Only the last {} of {} printed lines.)", shown.len(), result.output.len());
                }
                for line in shown {
                    let _ = write!(out, "\n{}", line.text);
                }
            }
        }
        Err(error) => _ = write!(out, "\n{}", cut(format!("{who} did not run: {error}"))),
    }
}

/// Start a playtest with `players` (0: the server only) and wait until they have joined and spawned,
/// PLAYER_WAIT at most. Answers their names and a note on how loading went, and on whether the
/// playtest has the latest file edits when Hangar cannot tell (empty with nothing to say).
fn start(session: &Session, players: u8) -> Result<(Vec<String>, String), String> {
    let started = session.call(&Playtest::Start { players }).map_err(|error| hint(session, error))?;
    let (names, loaded) = wait_for_players(session, players);
    let note = [loaded, started.unverified.unwrap_or_default()].join(" ");
    Ok((names, note.trim().to_string()))
}

/// The names of a starting playtest's `players` once they joined and spawned, and how that went.
fn wait_for_players(session: &Session, players: u8) -> (Vec<String>, String) {
    if players == 0 {
        return (Vec::new(), String::new());
    }
    let wait = json!({ "count": players, "timeout": PLAYER_WAIT });
    match call(session, StudioTool::Players, wait, LuauContext::Server) {
        Ok(reply) => {
            let list = &reply.result["players"];
            let names: Vec<String> =
                list.as_array().into_iter().flatten().filter_map(|p| p["name"].as_str().map(str::to_string)).collect();
            let note = match reply.result["ready"].as_bool() {
                Some(true) => players_line(list),
                _ => format!("Not every player loaded within {PLAYER_WAIT} s. {}", players_line(list)),
            };
            (names, note)
        }
        Err(error) if too_old(&error) => {
            std::thread::sleep(Duration::from_secs(OLD_BRIDGE_WAIT));
            (Vec::new(), format!("Waited {OLD_BRIDGE_WAIT} s; this Studio's bridge cannot say when players load."))
        }
        Err(error) => (Vec::new(), format!("Could not tell whether players loaded: {error}")),
    }
}

/// How a playtest run ended.
enum Ended {
    /// Hangar stopped it.
    Stopped,
    /// The game ended it (StudioTestService:EndTest), as a test runner does.
    Itself,
    /// Stopping it failed, with why.
    Failed(String),
}

/// Start a playtest, wait until its players have joined and spawned, then `seconds` more, run
/// `code` in its server and `client_code` in each client, stop it whatever happened, and answer
/// with each result, what the playtest returned and what it printed. A game that ends the playtest
/// itself skips what is left, and its result is answered.
fn playtest_run(session: &Session, args: &PlaytestArgs) -> Result<String, String> {
    let players = args.players.unwrap_or(1);
    let seconds = args.seconds.unwrap_or(0).min(MAX_RUN_SECONDS);
    if let Some(test_args) = &args.args {
        call(session, StudioTool::Test, json!({ "args": test_args }), LuauContext::Edit)?;
    }
    let before = session.call(&ReadOutput { limit: Some(1), ..ReadOutput::default() })?.lines;
    let mark = before.last().map_or(0, |line| line.seq).max(session.output_seen());
    let (names, loaded) = start(session, players).inspect_err(|_| {
        // One that got going after all ends too.
        let _ = session.call(&Playtest::Stop);
        forget_args(session, args);
    })?;
    std::thread::sleep(Duration::from_secs(seconds));
    let over = || call(session, StudioTool::Players, json!({}), LuauContext::Server).is_err_and(|e| ended(&e));
    let mut itself = over();
    let server = args.code.clone().filter(|_| !itself);
    let (game, timeout) = (args.game, args.timeout);
    let luau = |code: String, context, player: Option<String>| RunLuau { code, context, player, game, timeout };
    let server = server.map(|code| session.call(&luau(code, LuauContext::Server, None)));
    let mut clients = Vec::new();
    if let Some(code) = args.client_code.as_ref().filter(|_| !itself) {
        let targets: Vec<Option<String>> =
            if names.is_empty() { vec![None] } else { names.iter().cloned().map(Some).collect() };
        for player in targets {
            let call = luau(code.clone(), LuauContext::Client, player.clone());
            let who = player.map_or("The client".to_string(), |name| format!("{name}'s client"));
            clients.push((who, session.call(&call)));
        }
    }
    // The end value is the playtest's only when Hangar ends it.
    let value = args.value.as_ref().filter(|_| !itself);
    let value = value.map(|value| call(session, StudioTool::Test, json!({ "value": value }), LuauContext::Server));
    std::thread::sleep(OUTPUT_SETTLE);
    itself = itself || over();
    let end = match itself {
        true => Ended::Itself,
        false => match session.call(&Playtest::Stop) {
            Ok(_) => Ended::Stopped,
            Err(error) if ended(&error) => Ended::Itself,
            Err(error) => Ended::Failed(error),
        },
    };
    let who = match players {
        0 => "the server only".to_string(),
        1 => "solo".into(),
        players => format!("with {players} players"),
    };
    let mut out = match &end {
        Ended::Stopped => format!("Played {who}, then stopped. {loaded}"),
        Ended::Itself => format!("Played {who}; the game ended the playtest itself. {loaded}"),
        Ended::Failed(error) => format!("Played {who}, but it did not stop: {error}. {loaded}"),
    };
    if seconds > 0 {
        let _ = write!(out, " Ran {seconds} s more before the code.");
    }
    if let Some(server) = server {
        ran(&mut out, "Server code", server);
    }
    for (who, result) in clients {
        ran(&mut out, &who, result);
    }
    if let Some(Err(error)) = value {
        let _ = write!(out, "\nThe end value was not set: {error}");
    }
    if !matches!(end, Ended::Failed(_)) {
        returned(session, &mut out);
    }
    let (lines, cut) = newest(session, Some(mark), OUTPUT_LINES, None, None)?;
    if let Some(last) = lines.last() {
        session.saw_output(last.seq);
    }
    // A game that prints a lot pushes its first warnings and errors, often the ones that matter,
    // out of the newest lines, so those come first.
    if cut {
        let shown = lines.first().map_or(u64::MAX, |line| line.seq);
        let read = ReadOutput {
            after: Some(mark),
            limit: Some(FIRST_PROBLEMS),
            level: Some(Level::Warning),
            oldest: true,
            ..ReadOutput::default()
        };
        let first = session.call(&read)?.lines.into_iter().filter(|line| line.seq < shown && !line.plugin);
        let first: Vec<OutputLine> = first.collect();
        if !first.is_empty() {
            let _ = write!(out, "\nFirst warnings and errors:\n{}", output(&first, false, false));
        }
    }
    match lines.is_empty() {
        true => out.push_str("\nNo output."),
        false => {
            let _ = write!(out, "\nOutput:\n{}", output(&lines, cut, false));
        }
    }
    Ok(out)
}

/// The `input` tool: always in a client.
pub fn input(session: &Session, mut args: Value) -> Result<String, String> {
    // Positions are in the client's last render, whose size lets the bridge map each axis onto the
    // screen (bridge 23; an older one ignores it).
    let player = args["player"].as_str().unwrap_or_default().to_string();
    if args.get("x").is_some()
        && let Some((width, height)) = session.view(&player)
    {
        args["image"] = json!([width, height]);
    }
    let result = call(session, StudioTool::Input, args, LuauContext::Client)?.result;
    Ok(match (result["position"].as_str(), result["reached"].as_bool()) {
        (Some(at), Some(false)) => format!("Walked, but did not get there in time; now at {at}."),
        (Some(at), _) => format!("Walked; now at {at}."),
        _ => "Done.".into(),
    })
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum ProfileAction {
    Script,
    Memory,
    Scene,
    Microprofiler,
}

#[derive(Deserialize)]
pub struct ProfileArgs {
    action: ProfileAction,
    #[serde(default)]
    context: LuauContext,
    file: Option<String>,
    dump: Option<String>,
    /// For microprofiler: start a recording that later calls run alongside, or stop and read it.
    record: Option<Record>,
    /// For microprofiler: a capture to compare this one with, named as `dump` names one.
    compare: Option<String>,
    top: Option<usize>,
}

/// The `profile` tool: the script profiler, memory by tag, the scene's cost, or MicroProfiler.
pub fn profile(session: &Session, args: ProfileArgs, mut raw: Value) -> Result<String, String> {
    match args.action {
        ProfileAction::Microprofiler => microprofiler(session, &args, raw),
        ProfileAction::Script => {
            if args.file.is_some() {
                raw["raw"] = json!(true);
            }
            let result = call(session, StudioTool::Profile, raw, args.context)?.result;
            let mut out = format!(
                "Sampled {} s: {} functions ({} left out: native, plugin or filtered). Most time first:",
                result["seconds"], result["total"], result["skipped"]
            );
            for f in result["functions"].as_array().into_iter().flatten() {
                let at = match (text(&f["source"]), f["line"].as_u64()) {
                    ("", _) => String::new(),
                    (source, Some(line)) if line > 0 => format!(" {source}:{line}"),
                    (source, _) => format!(" {source}"),
                };
                let _ = write!(out, "\n{:>9} us  {}{at}", f["us"].as_f64().unwrap_or(0.0).round(), text(&f["name"]));
            }
            if let Some(file) = &args.file {
                let path = session.file(file).ok_or_else(|| format!("file {OUTSIDE}"))?;
                std::fs::write(&path, text(&result["raw"]))
                    .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
                let _ = write!(out, "\nRaw profile: {}", shown(&session.folder(), &path.to_string_lossy()));
            }
            Ok(out)
        }
        ProfileAction::Memory => {
            let result = call(session, StudioTool::Memory, raw, args.context)?.result;
            let mut tags: Vec<(String, f64)> = result["tags"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(tag, mb)| (tag.clone(), mb.as_f64().unwrap_or(0.0)))
                .collect();
            tags.sort_by(|a, b| b.1.total_cmp(&a.1));
            let mut out = format!("{} MB in all. By tag:", result["total"]);
            for (tag, mb) in tags {
                let _ = write!(out, "\n{mb:>8.1}  {tag}");
            }
            Ok(out)
        }
        ProfileAction::Scene => {
            let result = call(session, StudioTool::Scene, raw, args.context)?.result;
            Ok(scene_text(&result))
        }
    }
}

/// MicroProfiler captures kept in the data folder's `microprofiler`; older ones are deleted as new
/// ones are saved.
const KEPT_CAPTURES: usize = 10;

/// `profile action microprofiler`: record the engine's frame timings (Edit mode, or a playtest's
/// server or client) for `seconds` or from `record` start to stop, or read a dump (`dump`, a file
/// in the working directory or a capture saved before, read in Edit mode), and sum them up; with
/// `compare`, also against another capture. A recording, a client's too, is saved as a .gprx in
/// the data folder's `microprofiler`, the newest KEPT_CAPTURES kept.
fn microprofiler(session: &Session, args: &ProfileArgs, mut raw: Value) -> Result<String, String> {
    use base64::Engine as _;
    let captures = hangar_core::data_dir().map(|dir| dir.join("microprofiler"));
    let mut context = args.context;
    let mut source = None;
    if let Some(dump) = &args.dump {
        let (path, data) = read_capture(session, captures.as_deref(), dump, "dump")?;
        raw["data"] = json!(data);
        // Read in Edit mode, whatever runs: the dump holds what it measured.
        context = LuauContext::Edit;
        source = Some(path);
    }
    let baseline = match &args.compare {
        Some(compare) => Some(read_capture(session, captures.as_deref(), compare, "compare")?),
        None => None,
    };
    if let Some(object) = raw.as_object_mut() {
        object.remove("dump");
        object.remove("compare");
        // Compared scope by scope, so both sides list every scope they can.
        if baseline.is_some() {
            object.insert("top".into(), json!(MAX_SCOPES));
        }
    }
    if args.record == Some(Record::Start) {
        let result = call(session, StudioTool::Microprofiler, raw, context)?.result;
        let most = result["most"].as_u64().unwrap_or(30);
        let mut out = format!(
            "MicroProfiler is recording in {}. Run what you want measured, then profile action microprofiler \
             record stop (it stops by itself after {most} s and keeps the frames for stop).",
            peer(context)
        );
        if result["streams"] == false {
            out.push_str(" This Studio cannot stream, so stop reads only the last frames Studio kept.");
        }
        return Ok(out);
    }
    let filter = raw.get("filter").cloned();
    let result = call(session, StudioTool::Microprofiler, raw, context)?.result;
    let top = args.top.unwrap_or(TOP_SCOPES);
    let mut out = microprofiler_text(&result, source.as_deref(), context, top);
    if let Some(data) = result["data"].as_str() {
        let captures = captures.ok_or("No data folder found; set HANGAR_DATA_DIR")?;
        let capture = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| format!("Studio sent a damaged capture: {e}"))?;
        let path = save_capture(&captures, &capture, context)?;
        let _ = write!(
            out,
            "\nCapture: {} (the newest {KEPT_CAPTURES} are kept; dump reads it again, compare measures against it).",
            shown(&session.folder(), &path.to_string_lossy())
        );
    } else if let Some(unsaved) = result["unsaved"].as_str() {
        let _ = write!(out, "\nNot saved: {unsaved}.");
    }
    if let Some((path, data)) = baseline {
        let mut raw = json!({"data": data, "top": MAX_SCOPES});
        if let Some(filter) = filter {
            raw["filter"] = filter;
        }
        let before = call(session, StudioTool::Microprofiler, raw, LuauContext::Edit)?.result;
        out.push('\n');
        out.push_str(&compared_text(&before, &result, &path, args.top.unwrap_or(COMPARED_SCOPES)));
    }
    Ok(out)
}

/// Scopes a MicroProfiler summary lists by default, at most, and that a comparison lists.
const TOP_SCOPES: usize = 20;
const MAX_SCOPES: usize = 100;
const COMPARED_SCOPES: usize = 10;

/// A capture named by `dump` or `compare` (`what`): a file in the working directory or one Hangar
/// saved, as it is shown and as base64 for Studio to read.
fn read_capture(
    session: &Session,
    captures: Option<&Path>,
    name: &str,
    what: &str,
) -> Result<(String, String), String> {
    use base64::Engine as _;
    let saved = captures.and_then(|captures| hangar_sync::inside(captures, Path::new(name)));
    let path = [session.file(name), saved].into_iter().flatten().find(|path| path.is_file()).ok_or_else(|| {
        format!("{what} names no file in your working directory, the system's temp folder or Hangar's captures")
    })?;
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if bytes.len() > hangar_control::MAX_MODEL {
        return Err(format!("{what} takes files up to {} MB", hangar_control::MAX_MODEL / (1024 * 1024)));
    }
    let shown = shown(&session.folder(), &path.to_string_lossy());
    Ok((shown, base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

/// Where a MicroProfiler capture ran, as a reply names it.
fn peer(context: LuauContext) -> &'static str {
    match context {
        LuauContext::Edit => "Studio",
        LuauContext::Server => "the playtest's server",
        LuauContext::Client => "a client",
    }
}

/// Save a capture as `<folder>/<milliseconds>-<context>.gprx`, then delete all but the newest
/// KEPT_CAPTURES there.
fn save_capture(folder: &Path, capture: &[u8], context: LuauContext) -> Result<PathBuf, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    let peer = match context {
        LuauContext::Edit => "edit",
        LuauContext::Server => "server",
        LuauContext::Client => "client",
    };
    let path = folder.join(format!("{at}-{peer}.gprx"));
    std::fs::write(&path, capture).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    let mut kept: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "gprx"))
        .collect();
    // Named by the time they were saved, so the newest sort last.
    kept.sort_by_key(|path| {
        let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
        stem.split('-').next().and_then(|at| at.parse::<u128>().ok()).unwrap_or(0)
    });
    for old in kept.iter().rev().skip(KEPT_CAPTURES) {
        let _ = std::fs::remove_file(old);
    }
    Ok(path)
}

/// A MicroProfiler summary (see MicroProfiler.luau) as text: what was read, frame times, the
/// `top` scopes by self time, one per line, then what each of the slowest frames spent its time on.
fn microprofiler_text(result: &Value, dump: Option<&str>, context: LuauContext, top: usize) -> String {
    let number = |key: &str| result[key].as_f64().unwrap_or(0.0);
    let frames = result["frames"].as_u64().unwrap_or(0);
    let mut out = match dump {
        Some(dump) => format!("Read {dump}: {frames} frames ({} s).", number("seconds")),
        None => format!(
            "Recorded {} s in {}: {frames} frames ({} s).",
            number("recorded"),
            peer(context),
            number("seconds")
        ),
    };
    let _ = write!(
        out,
        " Frame time: {} ms mean, {} median, {} p95, {} max (absolute frame {}).",
        number("mean"),
        number("median"),
        number("p95"),
        number("max"),
        result["worst"]
    );
    // Studio draws about 15 frames a second while its window is not in front.
    if frames >= 5 && (63.0..=70.0).contains(&number("median")) {
        out.push_str(
            " About 15 frames a second is how fast Studio draws while its window is not in front (a hidden lane's \
             never is), so the frame time says little here; the scopes still count.",
        );
    }
    let read = result["read"].as_u64().unwrap_or(frames);
    if read < frames {
        let _ = write!(out, "\nReading stopped after {read} of the {frames} frames, so the scopes cover those.");
    }
    if let Some(note) = result["note"].as_str() {
        let _ = write!(out, "\n{note}");
    }
    let all = result["scopes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let scopes = &all[..all.len().min(top)];
    if scopes.is_empty() {
        out.push_str("\nNo scopes matched.");
        return out;
    }
    let per = read.max(1) as f64;
    out.push_str(
        "\nScopes by self time (without the scopes they entered), over every CPU thread: ms in all, ms a frame, \
         calls:",
    );
    for scope in scopes {
        let own = scope["self"].as_f64().unwrap_or(0.0);
        let calls = scope["count"].as_u64().unwrap_or(0);
        let _ = write!(out, "\n{own:>9.2} {:>7.2} {calls:>7}  {}", own / per, scope_name(scope));
    }
    let left = result["listed"].as_u64().unwrap_or(0).saturating_sub(scopes.len() as u64);
    let skipped = result["skipped"].as_u64().unwrap_or(0);
    if left + skipped > 0 {
        let _ = write!(out, "\n{left} more, and {skipped} idle or filtered out.");
    }
    let spikes = result["spikes"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !spikes.is_empty() {
        let _ = write!(out, "\nThe slowest frames, against the {} ms median, by self time in each:", number("median"));
        for spike in spikes {
            let spent: Vec<String> = spike["scopes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|scope| format!("{} {:.2}", scope_name(scope), scope["self"].as_f64().unwrap_or(0.0)))
                .collect();
            let _ = write!(out, "\n  frame {}, {} ms: {}", spike["frame"], spike["ms"], spent.join(", "));
        }
    }
    out
}

/// A scope as a summary lists it: `group/name`, or its name alone.
fn scope_name(scope: &Value) -> String {
    match text(&scope["group"]) {
        "" => text(&scope["name"]).to_string(),
        group => format!("{group}/{}", text(&scope["name"])),
    }
}

/// How `after` differs from `before`, a capture read from `baseline`: frame times, then the `top`
/// scopes whose time a frame changed most, which compares captures of different lengths.
fn compared_text(before: &Value, after: &Value, baseline: &str, top: usize) -> String {
    let change = |key: &str| {
        let (was, now) = (before[key].as_f64().unwrap_or(0.0), after[key].as_f64().unwrap_or(0.0));
        let percent = if was > 0.0 { format!(" ({:+.0}%)", (now - was) / was * 100.0) } else { String::new() };
        format!("{key} {was} to {now} ms{percent}")
    };
    let mut out = format!(
        "Against {baseline} ({} frames): {}, {}, {}, {}.",
        before["frames"],
        change("mean"),
        change("median"),
        change("p95"),
        change("max")
    );
    // Each side's ms a frame by scope.
    let per_frame = |summary: &Value| -> BTreeMap<String, f64> {
        let frames = summary["read"].as_u64().or_else(|| summary["frames"].as_u64()).unwrap_or(1).max(1) as f64;
        let scopes = summary["scopes"].as_array().into_iter().flatten();
        scopes.map(|scope| (scope_name(scope), scope["self"].as_f64().unwrap_or(0.0) / frames)).collect()
    };
    let (was, now) = (per_frame(before), per_frame(after));
    let mut changed: Vec<(&String, f64, f64)> = was
        .keys()
        .chain(now.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|name| (name, was.get(name).copied().unwrap_or(0.0), now.get(name).copied().unwrap_or(0.0)))
        .filter(|(_, was, now)| (now - was).abs() >= 0.005)
        .collect();
    changed.sort_by(|a, b| (b.2 - b.1).abs().total_cmp(&(a.2 - a.1).abs()));
    if changed.is_empty() {
        out.push_str(" No scope changed by 0.01 ms a frame or more.");
        return out;
    }
    out.push_str("\nScopes that changed most, ms a frame then and now:");
    for (name, was, now) in changed.into_iter().take(top) {
        let _ = write!(out, "\n{:>+8.2} {was:>8.2} {now:>8.2}  {name}", now - was);
    }
    out
}

/// SceneAnalysisService's reports as indented lines: each node's name and size (or sizes).
fn scene_text(result: &Value) -> String {
    fn node(out: &mut String, value: &Value, depth: usize) {
        let indent = "  ".repeat(depth);
        let Some(name) = value["Name"].as_str() else {
            let _ = write!(out, "\n{indent}{}", value.as_str().unwrap_or("?"));
            return;
        };
        let size = match &value["Sizes"] {
            Value::Object(sizes) => sizes.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
            _ => value["Size"].to_string(),
        };
        let _ = write!(out, "\n{indent}{name}: {size}");
        // Which asset to fix, for audio and animations.
        match &value["AssetId"] {
            Value::String(id) if !id.is_empty() => _ = write!(out, " (asset {id})"),
            Value::Number(id) => _ = write!(out, " (asset {id})"),
            _ => {}
        }
        for child in value["Children"].as_array().into_iter().flatten() {
            node(out, child, depth + 1);
        }
    }
    let mut out = String::new();
    // By name, as serde_json may keep the order Studio sent.
    let mut modes: Vec<(&String, &Value)> = result.as_object().into_iter().flatten().collect();
    modes.sort_by_key(|(mode, _)| *mode);
    for (mode, report) in modes {
        let _ = write!(out, "{}{mode}:", if out.is_empty() { "" } else { "\n" });
        match report.as_str() {
            Some(failed) => {
                let _ = write!(out, " {failed}");
            }
            None => node(&mut out, report, 1),
        }
    }
    out
}

/// The `breakpoint` tool. A breakpoint goes on unless `pause` is true: one that pauses holds the
/// playtest until someone resumes it in Studio. Sent explicitly, so older bridges agree.
pub fn breakpoint(session: &Session, mut args: Value) -> Result<String, String> {
    let context: LuauContext =
        args.get("context").cloned().map(serde_json::from_value).transpose().map_err(invalid)?.unwrap_or_default();
    if let Some(args) = args.as_object_mut() {
        let pause = args.get("pause").and_then(Value::as_bool).unwrap_or(false);
        args.insert("pause".into(), json!(pause));
    }
    let asked = args["line"].as_u64();
    let result = call(session, StudioTool::Breakpoint, args, context)?.result;
    let point = |b: &Value| {
        let kind = if b["log"].is_string() { "Logpoint" } else { "Breakpoint" };
        let mut line = format!("{kind} at {}:{}", text(&b["path"]), b["line"]);
        if let Some(condition) = b["condition"].as_str() {
            let _ = write!(line, " if {condition}");
        }
        if let Some(log) = b["log"].as_str() {
            let _ = write!(line, ", logs {log}");
        }
        if b["pause"].as_bool() == Some(true) {
            line.push_str(", pauses (resume it in Studio)");
        }
        if b["verified"].as_bool() == Some(false) {
            let _ = write!(line, " (not verified: {})", text(&b["message"]));
        }
        line
    };
    Ok(if let Some(list) = result["breakpoints"].as_array() {
        match list.is_empty() {
            true => "No breakpoints set by you.".into(),
            false => list.iter().map(point).collect::<Vec<_>>().join("\n"),
        }
    } else if let Some(cleared) = result["cleared"].as_u64() {
        format!("Cleared {cleared}.")
    } else if let Some(removed) = result["removed"].as_bool() {
        if removed { "Removed.".into() } else { "There was no breakpoint there.".into() }
    } else {
        let mut out = point(&result);
        // Studio puts one on a blank or comment line on the next line with code.
        if let Some(asked) = asked.filter(|asked| result["line"].as_u64().is_some_and(|line| line != *asked)) {
            let _ = write!(out, "\nStudio moved it there from line {asked}, which runs no code.");
        }
        out
    })
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum AssetAction {
    Search,
    Details,
    Thumbnail,
    Preview,
    Insert,
    Generate,
}

#[derive(Deserialize)]
pub struct AssetArgs {
    action: AssetAction,
    asset: Option<u64>,
    size: Option<String>,
    #[serde(default)]
    context: LuauContext,
}

/// The `asset` tool: the Creator Store from here (search, details, thumbnail), or in Studio.
pub fn asset(session: &Session, args: AssetArgs, mut raw: Value) -> Result<Reply, String> {
    let need = || args.asset.ok_or_else(|| "Give asset, an asset id".to_string());
    let text = match args.action {
        AssetAction::Search => crate::assets::search(serde_json::from_value(raw).map_err(invalid)?)?,
        AssetAction::Details => crate::assets::details(need()?)?,
        AssetAction::Thumbnail => {
            let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
            let path = crate::assets::thumbnail(need()?, args.size.as_deref(), &data.join("renders"))?;
            return Ok(Reply { text: format!("Saved {}.", path.display()), images: vec![path] });
        }
        AssetAction::Preview => {
            need()?;
            let result = call(session, StudioTool::Preview, raw, LuauContext::Edit)?.result;
            let shown = tree(&session.folder(), &result)
                .replace("Pass a deeper path, or a larger depth or limit,", "Pass a larger depth (at most 10)");
            let mut out = format!("{} instances", result["total"]);
            if let Some(classes) = result["classes"].as_object() {
                out.push_str(&class_counts(classes));
            }
            let _ = write!(out, ":\n{shown}");
            let scripts = result["scripts"].as_array().map(Vec::as_slice).unwrap_or_default();
            match scripts.is_empty() {
                true => out.push_str("\nNo scripts."),
                false => {
                    let _ = write!(out, "\n{} scripts (insert takes them out unless keep):", scripts.len());
                    out.push_str(&script_lines(scripts));
                }
            }
            out
        }
        AssetAction::Insert => {
            need()?;
            let reply = call(session, StudioTool::Insert, raw, args.context)?;
            let result = &reply.result;
            let inserted = result["inserted"].as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> =
                inserted.iter().map(|item| line(&session.folder(), text(&item["path"]), item)).collect();
            let mut out = format!("Inserted {}", lines.join(", "));
            if let Some(stripped) = result["stripped"].as_array() {
                let _ = write!(out, "\nTook out {} scripts (pass keep to insert them):", stripped.len());
                out.push_str(&script_lines(stripped));
            }
            if let Some(kept) = result["scripts"].as_array() {
                let _ = write!(out, "\nKept {} scripts; read them before playing:", kept.len());
                out.push_str(&script_lines(kept));
            }
            // Bridge 23: a package link left in would let a package update bring the scripts back.
            if let Some(links) = result["links"].as_array() {
                let _ = write!(out, "\nTook out {} package links with them:", links.len());
                for link in links {
                    let _ = write!(out, "\n  {}", text(link));
                }
            }
            wrote(&mut out, reply.wrote.as_ref(), false);
            out
        }
        AssetAction::Generate => {
            if let Some(studs) = raw.as_object_mut().and_then(|args| args.remove("studs")) {
                raw["size"] = studs;
            }
            let reply = call(session, StudioTool::Generate, raw, args.context)?;
            let mut out = format!("Generated {}", line(&session.folder(), text(&reply.result["path"]), &reply.result));
            wrote(&mut out, reply.wrote.as_ref(), syncs(session));
            out
        }
    };
    Ok(Reply { text, images: Vec::new() })
}

/// Scripts found in an asset, a line each: "  Model/Script [Script] 12 lines".
/// " (40 Part, 12 MeshPart, ...)": an asset's most common classes, at most 10.
fn class_counts(classes: &Map<String, Value>) -> String {
    let mut counts: Vec<(&String, u64)> = classes.iter().map(|(class, n)| (class, n.as_u64().unwrap_or(0))).collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let shown: Vec<String> = counts.iter().take(10).map(|(class, n)| format!("{n} {class}")).collect();
    let more = match counts.len().saturating_sub(10) {
        0 => String::new(),
        more => format!(" and {more} more classes"),
    };
    format!(" ({}{more})", shown.join(", "))
}

fn script_lines(scripts: &[Value]) -> String {
    let mut out = String::new();
    for s in scripts {
        let lines = s["lines"].as_u64().map(|n| format!(" {n} lines")).unwrap_or_default();
        let _ = write!(out, "\n  {} [{}]{lines}", text(&s["path"]), text(&s["class"]));
    }
    out
}

pub fn tree(cwd: &Path, result: &Value) -> String {
    fn node(out: &mut String, cwd: &Path, item: &Value, depth: usize, parent: Option<&str>, cut: &mut bool) {
        let base = text(&item["name"]);
        // Where siblings of other classes share its name, the index a path takes (bridge 20).
        let name = match item["nth"].as_u64() {
            Some(nth) => format!("{base}[{nth}]"),
            None => base.to_string(),
        };
        // A file shows where it starts, not on everything inside it.
        let shown = item["file"].as_str().filter(|file| Some(*file) != parent);
        let _ = write!(out, "{}{}", "  ".repeat(depth), line_with(cwd, &name, text(&item["class"]), shown));
        // A script that will not run, or a GUI a player cannot see (bridge 24).
        if item["off"] == true {
            out.push_str(if text(&item["class"]).ends_with("Script") { "  (disabled)" } else { "  (hidden)" });
        }
        if let Some(count) = item["count"].as_u64() {
            let _ = write!(out, "  x{count}");
            if let Some(named) = item["named"].as_u64() {
                let _ = write!(out, " ({base}[1] to {base}[{named}])");
            }
        }
        if let Some(more) = item["more"].as_u64() {
            *cut = true;
            let _ = write!(out, "  +{more} more");
        }
        out.push('\n');
        let file = item["file"].as_str().or(parent);
        for child in item["children"].as_array().into_iter().flatten() {
            node(out, cwd, child, depth + 1, file, cut);
        }
    }
    let mut out = String::new();
    let mut cut = false;
    let roots = result["roots"].as_array().map(Vec::as_slice).unwrap_or_default();
    for root in roots {
        node(&mut out, cwd, root, 0, None, &mut cut);
    }
    // A path with nothing under it says so, rather than reading like a node not opened.
    if let [root] = roots
        && root["children"].is_null()
        && root["more"].is_null()
    {
        out = format!("{}  (empty)", out.trim_end());
    }
    if cut {
        out.push_str("(Pass a deeper path, or a larger depth or limit, to see more.)");
    }
    out.trim_end().to_string()
}

pub fn search(cwd: &Path, result: &Value) -> String {
    let found = result["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    let total = result["total"].as_u64().unwrap_or(found.len() as u64);
    if total == 0 {
        return "Nothing found.".into();
    }
    let mut out = format!("{total} found");
    if total > found.len() as u64 {
        let _ = write!(out, ", the first {} shown (narrow with under, or raise limit)", found.len());
    }
    out.push(':');
    for item in found {
        let _ = write!(out, "\n{}", line(cwd, text(&item["path"]), item));
        // A property's value (bridge 24), as inspect shows it.
        if let Some(value) = item["value"].as_str() {
            let _ = write!(out, " = {value}");
        }
        let lines = item["lines"].as_array().map(Vec::as_slice).unwrap_or_default();
        // Only counted (files, bridge 24).
        if lines.is_empty() && item["hits"].as_u64().is_some() {
            let _ = write!(out, " ({} lines)", item["hits"]);
            continue;
        }
        // A line shown around a match (bridge 23) reads "12-", as grep writes it.
        let around = |line: &Value| line["context"] == true;
        for line in lines {
            let mark = if around(line) { '-' } else { ':' };
            let _ = write!(out, "\n  {}{mark} {}", line["line"], text(&line["text"]).trim_end());
        }
        let (hits, shown) = (item["hits"].as_u64().unwrap_or(0), lines.iter().filter(|line| !around(line)).count());
        if hits > shown as u64 {
            let _ = write!(out, "\n  ... {} more lines", hits - shown as u64);
        }
    }
    out
}

pub fn inspect(cwd: &Path, result: &Value) -> String {
    fn section(out: &mut String, title: &str, value: &Value) {
        let Some(map) = value.as_object().filter(|map| !map.is_empty()) else { return };
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        let _ = write!(out, "\n{title}:");
        for key in keys {
            let _ = write!(out, "\n  {key} = {}", map[key]);
        }
    }
    let mut out = line(cwd, text(&result["path"]), result);
    section(&mut out, "Properties", &result["properties"]);
    if let Some(defaults) = result["defaults"].as_u64() {
        match result["properties"].as_object().is_some_and(|map| !map.is_empty()) {
            true => {
                let _ = write!(out, "\n  ({defaults} more at their defaults; name them in properties to read them)");
            }
            false => {
                let _ =
                    write!(out, "\nProperties: all {defaults} at their defaults; name them in properties to read them");
            }
        }
    }
    section(&mut out, "Attributes", &result["attributes"]);
    section(&mut out, "Place", &result["place"]);
    if let Some(tags) = result["tags"].as_array() {
        let tags: Vec<&str> = tags.iter().map(text).collect();
        let _ = write!(out, "\nTags: {}", tags.join(", "));
    }
    let _ = write!(out, "\nChildren: {}", result["children"].as_u64().unwrap_or(0));
    // Bridge 10 names them.
    if let Some(names) = result["childNames"].as_array() {
        let names: Vec<&str> = names.iter().map(text).collect();
        let _ = write!(out, " ({})", names.join(", "));
    }
    if let Some(lines) = result["lines"].as_u64() {
        let _ = write!(out, "\nLines: {lines} (script read shows them)");
    }
    out
}

pub fn selection(cwd: &Path, result: &Value) -> String {
    let selected = result["selected"].as_array().map(Vec::as_slice).unwrap_or_default();
    if selected.is_empty() {
        return "Nothing is selected.".into();
    }
    let lines: Vec<String> = selected.iter().map(|item| line(cwd, text(&item["path"]), item)).collect();
    lines.join("\n")
}

/// The `instance` tool's actions, as the bridge names them.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum InstanceAction {
    Set,
    Create,
    Delete,
    Clone,
    Move,
    /// To a model file, through the host (bridge 18).
    Save,
    /// From a model file (bridge 18).
    Load,
}

impl InstanceAction {
    fn tool(self) -> StudioTool {
        match self {
            InstanceAction::Set => StudioTool::Set,
            InstanceAction::Create => StudioTool::Create,
            InstanceAction::Delete => StudioTool::Delete,
            InstanceAction::Clone => StudioTool::Clone,
            InstanceAction::Move => StudioTool::Move,
            InstanceAction::Save => StudioTool::Save,
            InstanceAction::Load => StudioTool::Load,
        }
    }
}

#[derive(Deserialize)]
struct InstanceArgs {
    action: Option<InstanceAction>,
    /// Several changes in one undo step, each with its own action.
    ops: Option<Vec<Op>>,
    #[serde(default)]
    context: LuauContext,
}

#[derive(Deserialize)]
struct Op {
    action: InstanceAction,
}

/// A change to instances in Studio, or several (`ops`) in one undo step. A save in ops runs on its
/// own, in its turn, between the undo steps of the ops around it.
pub fn instance(session: &Session, mut args: Value) -> Result<String, String> {
    // Beside ops, a top-level action means nothing; agents send "set" or "ops" there.
    if let Some(args) = args.as_object_mut().filter(|args| args.contains_key("ops")) {
        args.remove("action");
    }
    let InstanceArgs { action, ops, context } = serde_json::from_value(args.clone()).map_err(invalid)?;
    match (action, ops) {
        (Some(InstanceAction::Save), None) => save_model(session, args, context),
        (Some(InstanceAction::Load), None) => load_model(session, args, context),
        (_, Some(ops)) if ops.is_empty() => Err("ops is empty".into()),
        (_, Some(ops)) if ops.iter().any(|op| matches!(op.action, InstanceAction::Save)) => {
            in_turn(session, &args, &ops, context)
        }
        (_, Some(ops)) => {
            let actions = ops.iter().map(|op| op.action).collect();
            change_with(session, StudioTool::Batch, actions, loaded_ops(session, args)?, context)
        }
        (Some(action), None) => change_with(session, action.tool(), vec![action], args, context),
        (None, None) => Err("instance needs action, or ops".into()),
    }
}

/// `ops` with a save among them: each save on its own, and each run of other ops between them as
/// one batch, in order. Stops at the first that fails, saying what was done before it.
fn in_turn(session: &Session, args: &Value, ops: &[Op], context: LuauContext) -> Result<String, String> {
    let raw = args["ops"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut done: Vec<String> = Vec::new();
    let mut start = 0;
    while start < ops.len() {
        let saving = matches!(ops[start].action, InstanceAction::Save);
        let next_save = ops[start + 1..].iter().position(|op| matches!(op.action, InstanceAction::Save));
        let end = if saving { start + 1 } else { next_save.map_or(ops.len(), |at| start + 1 + at) };
        let step = match saving {
            true => save_model(session, raw[start].clone(), context),
            false => {
                let actions = ops[start..end].iter().map(|op| op.action).collect();
                loaded_ops(session, json!({ "ops": raw[start..end] }))
                    .and_then(|batch| change_with(session, StudioTool::Batch, actions, batch, context))
            }
        };
        match step {
            Ok(text) => done.push(text),
            Err(error) if done.is_empty() => return Err(error),
            Err(error) => return Err(format!("{}\nThen op {} failed: {error}", done.join("\n"), start + 1)),
        }
        start = end;
    }
    Ok(done.join("\n"))
}

/// A batch's ops with each load's model file read into its `data`, as the bridge takes it.
fn loaded_ops(session: &Session, mut args: Value) -> Result<Value, String> {
    let mut total = 0;
    for op in args["ops"].as_array_mut().into_iter().flatten() {
        if op["action"] == "load" {
            let (data, size) = model_data(session, op)?;
            total += size;
            op["data"] = json!(data);
            if let Some(op) = op.as_object_mut() {
                op.remove("file");
            }
        }
    }
    if total > hangar_control::MAX_MODEL {
        return Err(format!(
            "The model files come to {} MB; one call loads up to {} MB. Load them over several calls.",
            total.div_ceil(1024 * 1024),
            hangar_control::MAX_MODEL / (1024 * 1024)
        ));
    }
    Ok(args)
}

/// Run a change (`tool`, the `actions` it holds) and say what it did and wrote.
fn change_with(
    session: &Session,
    tool: StudioTool,
    actions: Vec<InstanceAction>,
    mut args: Value,
    context: LuauContext,
) -> Result<String, String> {
    unset_nulls(&mut args);
    let reply = call(session, tool, args, context)?;
    let results = match tool {
        StudioTool::Batch => reply.result["results"].as_array().map(Vec::as_slice).unwrap_or_default(),
        _ => std::slice::from_ref(&reply.result),
    };
    let cwd = &session.folder();
    let changes: Vec<String> =
        actions.iter().zip(results).map(|(action, result)| change(cwd, *action, result)).collect();
    let mut out = changes.join("\n");
    if context != LuauContext::Edit {
        out.push_str("\nIn the running playtest only; it ends with the playtest.");
    } else {
        // A change to one instance that has no file lives only in Studio.
        let unfiled = results.iter().any(|result| result["path"].is_string() && result["file"].is_null());
        let single = actions.iter().any(|action| !matches!(action, InstanceAction::Delete));
        wrote(&mut out, reply.wrote.as_ref(), syncs(session) && single && unfiled);
        // Rojo and Argon (whose results come unverified) never write Studio's changes to files.
        let filed = results.iter().any(|result| result["file"].is_string());
        if filed && reply.wrote.is_none() && reply.unverified.is_some() {
            out.push_str("\nIts file was not changed, so its next sync can undo this; edit the file instead.");
        }
    }
    Ok(out)
}

/// Attributes set to null, which removes them, travel as `unset` (their names), and properties set
/// to null (a PrimaryPart cleared) as `clear` (bridge 20): a Luau table drops JSON nulls.
fn unset_nulls(args: &mut Value) {
    if let Some(ops) = args.get_mut("ops").and_then(Value::as_array_mut) {
        ops.iter_mut().for_each(unset_nulls);
    }
    for (values, names) in [("attributes", "unset"), ("properties", "clear")] {
        let Some(map) = args.get_mut(values).and_then(Value::as_object_mut) else { continue };
        let nulls: Vec<String> =
            map.iter().filter(|(_, value)| value.is_null()).map(|(name, _)| name.clone()).collect();
        if !nulls.is_empty() {
            map.retain(|_, value| !value.is_null());
            args[names] = json!(nulls);
        }
    }
}

/// One change as the agent reads it: "Set Anchored on Workspace/Door [Part]".
fn change(cwd: &Path, action: InstanceAction, result: &Value) -> String {
    let here = || line(cwd, text(&result["path"]), result);
    let count = result["count"].as_u64();
    match action {
        InstanceAction::Set => {
            let changed: Vec<&str> = result["changed"].as_array().into_iter().flatten().map(text).collect();
            match count {
                Some(count) => format!("Set {} on {count} instances", changed.join(", ")),
                None => format!("Set {} on {}", changed.join(", "), here()),
            }
        }
        InstanceAction::Create => match count {
            Some(count) => format!("Created {count} instances, rooted at {}", here()),
            None => format!("Created {}", here()),
        },
        InstanceAction::Clone => format!("Cloned to {}", here()),
        InstanceAction::Move => match count {
            Some(count) => format!("Moved {count} instances into {}", here()),
            None => format!("Moved to {}", here()),
        },
        InstanceAction::Delete => {
            let removed: Vec<&str> = result["removed"].as_array().into_iter().flatten().map(text).collect();
            let them = if removed.len() == 1 { "it" } else { "them" };
            format!("Removed {}. Undo in Studio brings {them} back.", removed.join(", "))
        }
        InstanceAction::Load => {
            let loaded: Vec<String> = result["loaded"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| line(cwd, text(&item["path"]), item))
                .collect();
            format!("Loaded {}", loaded.join(", "))
        }
        InstanceAction::Save => String::new(),
    }
}

/// The model file an agent names, in its working directory, and whether it is XML (.rbxmx).
fn model_file(session: &Session, args: &Value) -> Result<(std::path::PathBuf, bool), String> {
    let file = args["file"].as_str().ok_or("Give file, a .rbxm or .rbxmx")?;
    let path = session.file(file).ok_or_else(|| format!("file {OUTSIDE}"))?;
    match path.extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("rbxm") => Ok((path, false)),
        Some("rbxmx") => Ok((path, true)),
        _ => Err("file ends in .rbxm or .rbxmx".into()),
    }
}

/// Save instances (path or paths) to a model file: Studio serializes them, the host hands them over.
fn save_model(session: &Session, args: Value, context: LuauContext) -> Result<String, String> {
    use base64::Engine as _;
    let (path, xml) = model_file(session, &args)?;
    let paths = match (&args["paths"], &args["path"]) {
        (Value::Array(paths), _) => json!(paths),
        (_, Value::String(path)) => json!([path]),
        _ => return Err("save needs path or paths".into()),
    };
    let saved = call(session, StudioTool::Save, json!({ "paths": paths }), context)?.result;
    let model = base64::engine::general_purpose::STANDARD
        .decode(text(&saved["data"]))
        .map_err(|e| format!("Studio sent a damaged model: {e}"))?;
    let bytes = if xml { to_xml(&model)? } else { model };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not make {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, &bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    let count = saved["count"].as_u64().unwrap_or(0);
    Ok(format!(
        "Saved {count} instances (with all they hold) to {}.",
        shown(&session.folder(), &path.to_string_lossy())
    ))
}

/// The model file a load names (`file`), as the bridge takes it: binary, base64. Answers its size too.
fn model_data(session: &Session, args: &Value) -> Result<(String, usize), String> {
    use base64::Engine as _;
    let (path, xml) = model_file(session, args)?;
    if !args["parent"].is_string() {
        return Err("load needs parent".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let model = if xml { to_binary(&bytes)? } else { bytes };
    if model.len() > hangar_control::MAX_MODEL {
        return Err(format!(
            "{} is {} MB; instance load takes models up to {} MB. Split it into smaller model files.",
            shown(&session.folder(), &path.to_string_lossy()),
            model.len().div_ceil(1024 * 1024),
            hangar_control::MAX_MODEL / (1024 * 1024)
        ));
    }
    Ok((base64::engine::general_purpose::STANDARD.encode(&model), model.len()))
}

/// Put a model file's instances under `parent`, one undo step; synced ones are written to files.
fn load_model(session: &Session, args: Value, context: LuauContext) -> Result<String, String> {
    let (data, _) = model_data(session, &args)?;
    let reply = call(session, StudioTool::Load, json!({ "parent": args["parent"], "data": data }), context)?;
    let mut out = change(&session.folder(), InstanceAction::Load, &reply.result);
    if context == LuauContext::Edit {
        wrote(&mut out, reply.wrote.as_ref(), syncs(session));
    }
    Ok(out)
}

/// A binary model as XML, for a .rbxmx.
fn to_xml(binary: &[u8]) -> Result<Vec<u8>, String> {
    let dom = hangar_sync::read_binary(binary).map_err(|e| format!("Studio sent a model that {e}"))?;
    let mut out = Vec::new();
    rbx_xml::to_writer_default(&mut out, &dom, dom.root().children())
        .map_err(|e| format!("Could not write XML: {e}"))?;
    Ok(out)
}

/// An XML model as the binary one Studio reads.
fn to_binary(xml: &[u8]) -> Result<Vec<u8>, String> {
    let dom = rbx_xml::from_reader_default(xml).map_err(|e| format!("Not a model file: {e}"))?;
    let mut out = Vec::new();
    rbx_binary::to_writer(&mut out, &dom, dom.root().children()).map_err(|e| format!("Could not convert it: {e}"))?;
    Ok(out)
}

/// The `script` tool: read a script, or change it in its file when it has one, else in Studio.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ScriptCall {
    Read {
        path: String,
        from: Option<usize>,
        to: Option<usize>,
    },
    Write {
        path: String,
        source: String,
    },
    Replace {
        path: String,
        old: String,
        new: String,
        #[serde(default)]
        all: bool,
    },
    Lines {
        path: String,
        start: usize,
        /// The last line replaced; `start - 1` inserts before `start`. Just `start` when absent.
        end: Option<usize>,
        text: String,
    },
    /// `text` before `line`; one past the last appends.
    Insert {
        path: String,
        line: usize,
        text: String,
    },
    /// Lines `start` to `end` (just `start` when absent).
    Delete {
        path: String,
        start: usize,
        end: Option<usize>,
    },
    /// Several replace and lines edits, each made to the text the one before left, written once.
    Edits {
        path: String,
        edits: Vec<Edit>,
    },
    /// Find and replace in every script (see `find_replace`).
    FindReplace(FindReplace),
}

/// One of `ScriptCall::Edits`: a replace or a lines edit, as those actions take them.
#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub enum Edit {
    Replace {
        old: String,
        new: String,
        #[serde(default)]
        all: bool,
    },
    Lines {
        start: usize,
        end: Option<usize>,
        text: String,
    },
}

#[derive(Deserialize)]
pub struct FindReplace {
    find: String,
    replace: String,
    #[serde(default, rename = "match")]
    mode: Option<String>,
    under: Option<String>,
    class: Option<String>,
    #[serde(default)]
    preview: bool,
}

impl ScriptCall {
    fn path(&self) -> &str {
        match self {
            ScriptCall::Read { path, .. }
            | ScriptCall::Write { path, .. }
            | ScriptCall::Replace { path, .. }
            | ScriptCall::Lines { path, .. }
            | ScriptCall::Insert { path, .. }
            | ScriptCall::Delete { path, .. }
            | ScriptCall::Edits { path, .. } => path,
            ScriptCall::FindReplace(_) => "",
        }
    }
}

/// A script as `script` edits it: its line for replies, its source in Studio, and the Luau file it
/// syncs from, the truth to edit when there is one.
struct Script {
    head: String,
    source: String,
    file: Option<PathBuf>,
    /// A Luau file it syncs from outside the session's folders (another game's, say), which
    /// `script` never reads or writes: it reads Studio's source and refuses edits.
    outside: Option<PathBuf>,
    /// Whether it comes from some file, a Luau one or not.
    synced: bool,
}

impl Script {
    /// The script at `path`; `strict` (bridge 20) refuses a path several same-named siblings share,
    /// as for an edit.
    fn read(session: &Session, path: &str, strict: bool) -> Result<Script, String> {
        let reply = call(session, StudioTool::Source, json!({ "path": path, "strict": strict }), LuauContext::Edit)?;
        Ok(Script::from(&session.folder(), &folders(session), &reply.result))
    }

    /// `result` from the bridge's source tool; `folders` are where its file may be read and written.
    fn from(cwd: &Path, folders: &[PathBuf], result: &Value) -> Script {
        let file = result["file"].as_str().map(Path::new).filter(|file| {
            file.is_file() && file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("luau") || ext == "lua")
        });
        let (file, outside) = match file {
            Some(file) if folders.iter().any(|folder| hangar_sync::inside(folder, file).is_some()) => {
                (Some(file.to_path_buf()), None)
            }
            file => (None, file.map(Path::to_path_buf)),
        };
        Script {
            head: line(cwd, text(&result["path"]), result),
            source: text(&result["source"]).to_string(),
            file,
            outside,
            synced: result["file"].is_string(),
        }
    }

    /// What the edit starts from: the file's text, or Studio's source.
    fn before(&self) -> Result<String, String> {
        match &self.file {
            Some(file) => std::fs::read_to_string(file).map_err(|e| format!("Could not read {}: {e}", file.display())),
            None => Ok(self.source.clone()),
        }
    }

    /// Fails for a script whose file is outside the session's folders: an edit in Studio would only
    /// reach that file through two-way sync.
    fn editable(&self) -> Result<(), String> {
        match &self.outside {
            Some(file) => Err(format!(
                "{} syncs from {}, outside your working folder, so script does not change it. Work on it from \
                 that game's folder.",
                self.head,
                file.display()
            )),
            None => Ok(()),
        }
    }
}

/// Where `script` may read and write files directly: the session's working directory and its
/// game's place folders in its working copy.
fn folders(session: &Session) -> Vec<PathBuf> {
    let places = session.with_registered(|registered| registered.places.clone()).unwrap_or_default();
    std::iter::once(session.folder()).chain(places.into_iter().map(|place| place.folder)).collect()
}

/// Writes each `(file, before, after)` only if every file still holds its `before`, so an edit made
/// meanwhile (another session's, an editor's) is never overwritten. Hangar's own script edits take
/// turns through one lock file, as each session runs a HangarMCP of its own, so two never pass the
/// check before either writes.
fn swap(cwd: &Path, edits: &[(&Path, &str, &str)]) -> Result<(), String> {
    let lock = hangar_core::data_dir().and_then(|dir| {
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("script.lock"));
        file.ok()
    });
    if let Some(lock) = &lock {
        lock.lock().map_err(|e| format!("Could not take the script edit lock: {e}"))?;
    }
    for (file, before, _) in edits {
        let now = std::fs::read_to_string(file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
        if now != *before {
            return Err(format!(
                "{} changed while this edit was made, so nothing was written. Read it again, then edit.",
                shown(cwd, &file.to_string_lossy())
            ));
        }
    }
    for (file, _, after) in edits {
        std::fs::write(file, after).map_err(|e| format!("Could not write {}: {e}", file.display()))?;
    }
    Ok(())
}

/// The `script` tool. A read shows the text edits apply to (a synced script's file) and its version;
/// an edit given a `version` is refused when that text has changed since, so it never lands on lines
/// that moved.
/// With `preview`, an edit's changed lines, without making it.
pub fn script(session: &Session, call: ScriptCall, version: Option<&str>, preview: bool) -> Result<String, String> {
    if let ScriptCall::FindReplace(find) = call {
        return find_replace(session, find);
    }
    let cwd = &session.folder();
    let reading = matches!(call, ScriptCall::Read { .. });
    let script = Script::read(session, call.path(), !reading)?;
    let before = script.before()?;
    let current = hangar_server::short_hash(&before.replace("\r\n", "\n"));
    if let ScriptCall::Read { from, to, .. } = &call {
        return Ok(format!("{} version {current}\n{}", script.head, numbered(&before, *from, *to)));
    }
    if let Some(version) = version.filter(|version| *version != current) {
        return Err(format!(
            "{} changed since the read of version {version} (it is {current} now). Read it again, then edit.",
            script.head
        ));
    }
    let after = edited(&before, &call)?;
    if preview {
        let changed = line_diff(&before.replace("\r\n", "\n"), &after.replace("\r\n", "\n"), PREVIEW_LINES);
        return Ok(match changed.is_empty() {
            true => format!("{} would not change.", script.head),
            false => format!("{} would change:\n{}", script.head, changed.join("\n")),
        });
    }
    script.editable()?;
    let Some(file) = &script.file else {
        // The bridge refuses it when the source is no longer what the edit started from.
        let write = json!({ "path": call.path(), "source": after, "expect": before });
        let reply = self::call(session, StudioTool::Write, write, LuauContext::Edit)?;
        let mut out = format!("Edited {} in Studio.", script.head);
        wrote(&mut out, reply.wrote.as_ref(), syncs(session) && !script.synced);
        return Ok(out);
    };
    // A script file is the truth: edit it there, and Hangar Sync brings Studio up to date.
    swap(cwd, &[(file.as_path(), before.as_str(), after.as_str())])?;
    let name = shown(cwd, &file.to_string_lossy());
    Ok(match session.call(&SyncCall::Barrier) {
        Ok(SyncReply::Synced { synced, note }) => {
            let note = note.map(|note| format!(" {note}")).unwrap_or_default();
            format!("Edited {name}; Studio has it (revision {synced}).{note}")
        }
        Ok(SyncReply::Unverified { unverified }) => format!("Edited {name}. {unverified}"),
        Ok(_) => format!("Edited {name}."),
        Err(error) => format!("Edited {name}, but Studio has not applied it yet: {error}"),
    })
}

/// The `render` tool: the images and where they went, said in text too.
pub fn render(session: &Session, call: Render) -> Result<Reply, String> {
    // The width as the bridge reads it. With devices each image takes its device's shape instead,
    // and a storyboard's frames (a video's too) share it.
    let asked = call.width.unwrap_or(RENDER_WIDTH).clamp(16, MAX_RENDER_WIDTH);
    let still = call.devices.as_ref().is_none_or(Vec::is_empty) && call.seconds.is_none();
    let still = still && !call.records() && call.saved().is_none();
    let asked = still.then_some(asked);
    let rendered = session.call(&call).map_err(|error| hint(session, error))?;
    // A client's one image is what input positions are in (see `input`), unless it shows all of
    // Studio's window rather than the viewport.
    if call.context == LuauContext::Client
        && still
        && rendered.window.as_ref().is_none_or(|window| window.viewport)
        && let [image] = rendered.images.as_slice()
    {
        session.saw_view(call.player.as_deref().unwrap_or_default(), (image.width, image.height));
    }
    let mut text = rendered_text(&rendered, asked);
    if let Some(saved) = call.saved() {
        text = format!("A new storyboard of {}:\n{text}", saved.display());
    }
    let full = rendered
        .video
        .as_ref()
        .is_some_and(|video| video.millis + 1000 / video.fps.max(1) >= RECORD_SECS as u32 * 1000);
    let said = match call.record {
        Some(Record::Start) => Some(format!(
            "Recording Studio's viewport{}. Do what it should show, then render with record stop for the MP4; it \
             stops by itself after {RECORD_SECS} s.",
            if call.fullscreen { ", enlarged until then" } else { "" }
        )),
        Some(Record::Stop) if full => Some(format!("It reached {RECORD_SECS} s and stopped by itself.")),
        _ => None,
    };
    if let Some(said) = said {
        text = [text, said].join("\n").trim().to_string();
    }
    Ok(Reply { text, images: rendered.images.into_iter().map(|image| image.path).collect() })
}

/// What a render saved: a video first, then one line per image; how a storyboard's frames sit in
/// its image; that it came from Studio's window, and why; when it is narrower than `asked` (a
/// render without devices), why; and whether Studio had the latest file edits.
fn rendered_text(rendered: &Rendered, asked: Option<u32>) -> String {
    let mut lines: Vec<String> = rendered
        .images
        .iter()
        .map(|image| {
            let label = image.label.as_ref().map(|label| format!("{label}: ")).unwrap_or_default();
            format!("{label}saved {} ({}x{}).", image.path.display(), image.width, image.height)
        })
        .collect();
    if let Some(video) = &rendered.video {
        lines = video_text(video).into_iter().chain(lines).collect();
    }
    if let Some(board) = &rendered.storyboard {
        let at: Vec<String> = board.at.iter().map(|ms| format!("{:.2}", f64::from(*ms) / 1000.0)).collect();
        lines.push(format!(
            "A storyboard of {} frames, {} across, left to right then top to bottom, taken at {} s.",
            board.at.len(),
            board.columns,
            at.join(", ")
        ));
        if board.same {
            lines.push(
                "Every frame came out the same: nothing moved, or Studio is not redrawing (a hidden Studio can stop \
                 after a playtest; lane open with hidden false shows it)."
                    .into(),
            );
        }
    }
    if let Some(window) = &rendered.window {
        lines.push(format!(
            "Studio could not capture this itself ({}), so Hangar took it from Studio's window: BillboardGuis and \
             SurfaceGuis show, and so do Studio's own overlays.",
            window.why.trim_end_matches('.')
        ));
        if !window.viewport {
            lines.push("It shows all of Studio's window, as Hangar could not find the viewport in it.".into());
        }
    }
    // The bridge only shrinks a capture, rounding down, so a pixel short is not a cap.
    if let (Some(asked), [image]) = (asked, rendered.images.as_slice())
        && image.width + 1 < asked
    {
        lines.push(format!(
            "Capped at {} wide, not the {asked} asked: a render is no wider than Studio's viewport, which a larger \
             Studio window makes wider.",
            image.width
        ));
    }
    match &rendered.files {
        Some(FilesSynced::Synced) => lines.push("Studio had your latest file edits.".into()),
        Some(FilesSynced::Unverified(why)) => lines.push(why.clone()),
        Some(FilesSynced::Failed(why)) => {
            lines.push(format!("Studio may lack your latest file edits, so this can show older files: {why}"))
        }
        None => {}
    }
    lines.join("\n")
}

/// What a video holds, whether that includes sound, and when it shows more than the viewport or
/// Studio drew too few frames for it, so that some repeat.
fn video_text(video: &Video) -> Vec<String> {
    let seconds = f64::from(video.millis) / 1000.0;
    let megabytes = video.bytes as f64 / 1_000_000.0;
    let (path, width, height, fps) = (video.path.display(), video.width, video.height, video.fps);
    let sound = if video.sound == Some(VideoSound::Recorded) { " with sound" } else { "" };
    let held = format!("{width}x{height}, {seconds:.1} s at {fps} fps{sound}, {megabytes:.1} MB");
    let mut lines = vec![format!("Recorded {path} ({held}), with a storyboard:")];
    if !video.viewport {
        lines.push("It shows all of Studio's window, as Hangar could not find the viewport in it.".to_string());
    }
    match &video.sound {
        Some(VideoSound::Silent) => {
            lines.push("It is silent: Studio played nothing meanwhile, or is muted in Windows' volume mixer.".into())
        }
        Some(VideoSound::Missing(why)) => lines.push(format!("It has no sound: {why}.")),
        Some(VideoSound::Recorded) | None => {}
    }
    if f64::from(video.drawn) < seconds * f64::from(fps) * 0.8 {
        let rate = f64::from(video.drawn) / seconds.max(0.001);
        lines.push(format!("Studio drew only {} new frames ({rate:.0} a second), so some repeat.", video.drawn));
    }
    lines
}

/// The most scripts one find_replace changes.
const MAX_REPLACED_SCRIPTS: u64 = 200;
/// The changed lines a find_replace preview shows of each script, and a one-script preview.
const DIFF_LINES: usize = 12;
const PREVIEW_LINES: usize = 200;
/// The most edits one `edits` call makes.
const MAX_EDITS: usize = 100;

/// Find and replace across scripts: the bridge finds those with a matching line (as search does)
/// and does the replacing (Lua's gsub, so patterns mean what they mean in Luau); each script is then
/// changed where it lives, as `script` changes one: its Luau file, or Studio.
fn find_replace(session: &Session, args: FindReplace) -> Result<String, String> {
    let cwd = &session.folder();
    let mut search = json!({ "source": args.find, "match": args.mode, "limit": MAX_REPLACED_SCRIPTS });
    if let Some(under) = &args.under {
        search["under"] = json!(under);
    }
    search["class"] = json!(args.class.as_deref().unwrap_or("LuaSourceContainer"));
    let found = call(session, StudioTool::Search, search, LuauContext::Edit)?.result;
    let total = found["total"].as_u64().unwrap_or(0);
    if total == 0 {
        return Ok("No script matches.".into());
    }
    if total > MAX_REPLACED_SCRIPTS {
        return Err(format!("{total} scripts match; narrow it with under or class (at most {MAX_REPLACED_SCRIPTS})"));
    }
    let paths: Vec<String> =
        found["results"].as_array().into_iter().flatten().map(|hit| text(&hit["path"]).to_string()).collect();
    // All in one call (bridge 24), else one by one.
    let read = call(session, StudioTool::Source, json!({ "paths": paths, "strict": true }), LuauContext::Edit);
    let scripts: Vec<Script> = match read {
        Ok(reply) => {
            let places = folders(session);
            let read = reply.result["scripts"].as_array().map(Vec::as_slice).unwrap_or_default();
            read.iter().map(|result| Script::from(cwd, &places, result)).collect()
        }
        Err(error) if too_old(&error) => {
            paths.iter().map(|path| Script::read(session, path, true)).collect::<Result<_, _>>()?
        }
        Err(error) => return Err(error),
    };
    if scripts.len() != paths.len() {
        return Err("Studio did not read every script that matched; run it again.".into());
    }
    if !args.preview {
        scripts.iter().try_for_each(Script::editable)?;
    }
    let befores = scripts.iter().map(Script::before).collect::<Result<Vec<_>, _>>()?;
    // Line endings as the files have them; the bridge works on \n.
    let texts: Vec<String> = befores.iter().map(|before| before.replace("\r\n", "\n")).collect();
    let gsub = json!({ "texts": texts, "find": args.find, "replace": args.replace, "match": args.mode });
    let replaced = call(session, StudioTool::Gsub, gsub, LuauContext::Edit)?.result;
    let results = replaced["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut lines = Vec::new();
    let mut count = 0;
    // Files first, all at once and only if none changed meanwhile; then Studio's scripts, all in one
    // undo step or none, refused by the bridge when one's source changed.
    let (mut in_files, mut in_studio) = (Vec::new(), Vec::new());
    for (((script, path), before), result) in scripts.iter().zip(&paths).zip(&befores).zip(results) {
        let hits = result["count"].as_u64().unwrap_or(0);
        if hits == 0 {
            continue;
        }
        count += hits;
        let crlf = before.contains("\r\n");
        let after = text(&result["text"]);
        let after = if crlf { after.replace('\n', "\r\n") } else { after.to_string() };
        let name = script.file.as_ref().map_or_else(|| script.head.clone(), |f| shown(cwd, &f.to_string_lossy()));
        lines.push(format!("{name}: {hits}"));
        if args.preview {
            lines.extend(line_diff(&before.replace("\r\n", "\n"), text(&result["text"]), DIFF_LINES));
        }
        match &script.file {
            Some(file) => in_files.push((file.as_path(), before.as_str(), after)),
            None => in_studio.push((path, before, after)),
        }
    }
    let files = if args.preview { 0 } else { in_files.len() };
    if !args.preview {
        let edits: Vec<(&Path, &str, &str)> =
            in_files.iter().map(|(file, before, after)| (*file, *before, after.as_str())).collect();
        swap(cwd, &edits)?;
        if !in_studio.is_empty() {
            write_all(session, &in_studio).map_err(|error| match in_files.len() {
                0 => error,
                n => format!("The {n} scripts in files were edited, but none that lives only in Studio: {error}"),
            })?;
        }
    }
    let verb = if args.preview { "Would replace" } else { "Replaced" };
    let mut out = format!("{verb} {count} in {} scripts:\n{}", lines.len(), lines.join("\n"));
    if files > 0 {
        match session.call(&SyncCall::Barrier) {
            Ok(SyncReply::Synced { synced, note }) => {
                let _ = write!(out, "\nStudio has the file edits (revision {synced}).");
                out.extend(note.map(|note| format!(" {note}")));
            }
            Ok(SyncReply::Unverified { unverified }) => _ = write!(out, "\n{unverified}"),
            Ok(_) => {}
            Err(error) => _ = write!(out, "\nStudio has not applied the file edits yet: {error}"),
        }
    }
    Ok(out)
}

/// Write Studio's scripts, each `(path, before, after)`, as one batch: one undo step, all or none
/// (bridge 23). An older bridge batches no writes, so it takes them one by one.
fn write_all(session: &Session, writes: &[(&String, &String, String)]) -> Result<(), String> {
    let ops: Vec<Value> = writes
        .iter()
        .map(|(path, before, after)| json!({ "action": "write", "path": path, "source": after, "expect": before }))
        .collect();
    match call(session, StudioTool::Batch, json!({ "ops": ops }), LuauContext::Edit) {
        Err(error) if error.contains("action must be set, create, delete, clone, move or insert") => {
            for op in ops {
                call(session, StudioTool::Write, op, LuauContext::Edit)?;
            }
            Ok(())
        }
        result => result.map(drop),
    }
}

/// The lines `after` changes in `before`, numbered, `-` the old and `+` the new, at most `max` (each
/// cut to 200 characters): line by line while the line count stays, else the one span from the
/// first changed line to the last.
fn line_diff(before: &str, after: &str, max: usize) -> Vec<String> {
    let (old, new): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let line = |sign: char, number: usize, text: &str| {
        let cut = text.char_indices().nth(200).map_or(text, |(end, _)| &text[..end]);
        format!("{number:>6} {sign} {cut}")
    };
    let mut out = Vec::new();
    if old.len() == new.len() {
        for (index, (was, is)) in old.iter().zip(&new).enumerate().filter(|(_, (was, is))| was != is) {
            out.push(line('-', index + 1, was));
            out.push(line('+', index + 1, is));
        }
    } else {
        let start = old.iter().zip(&new).take_while(|(was, is)| was == is).count();
        let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(was, is)| was == is).count();
        let gone = old[start..old.len() - end].iter().enumerate().map(|(index, was)| line('-', start + index + 1, was));
        let came = new[start..new.len() - end].iter().enumerate().map(|(index, is)| line('+', start + index + 1, is));
        out.extend(gone.chain(came));
    }
    if out.len() > max {
        let more = out.len() - max;
        out.truncate(max);
        out.push(format!("       ... {more} more changed lines"));
    }
    out
}

/// `source` with lines numbered, `from` to `to` (1-based, inclusive), at most MAX_READ_LINES.
fn numbered(source: &str, from: Option<usize>, to: Option<usize>) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let from = from.unwrap_or(1).max(1);
    let to = to.unwrap_or(lines.len()).min(lines.len()).min(from.saturating_add(MAX_READ_LINES - 1));
    let mut out = String::new();
    for (index, text) in lines.iter().enumerate().take(to).skip(from - 1) {
        let _ = writeln!(out, "{:>4}  {text}", index + 1);
    }
    if to < lines.len() {
        let _ = write!(out, "... {} more lines; pass from={} to read on.", lines.len() - to, to + 1);
    }
    if lines.is_empty() {
        out.push_str("(empty)");
    } else if from > lines.len() {
        let _ = write!(out, "(The script has {} lines.)", lines.len());
    }
    out.trim_end().to_string()
}

/// `before` with the edit `call` makes. Works on `\n` lines and keeps a file's `\r\n` endings.
fn edited(before: &str, call: &ScriptCall) -> Result<String, String> {
    let crlf = before.contains("\r\n");
    let text = before.replace("\r\n", "\n");
    let lf = |s: &str| s.replace("\r\n", "\n");
    let after = match call {
        ScriptCall::Read { .. } | ScriptCall::FindReplace(_) => text.clone(),
        ScriptCall::Insert { path, line, text: new } => {
            let lines = ScriptCall::Lines {
                path: path.clone(),
                start: *line,
                end: Some(line.saturating_sub(1)),
                text: new.clone(),
            };
            return edited(before, &lines);
        }
        ScriptCall::Delete { path, start, end } => {
            let lines = ScriptCall::Lines {
                path: path.clone(),
                start: *start,
                end: Some(end.unwrap_or(*start)),
                text: String::new(),
            };
            return edited(before, &lines);
        }
        ScriptCall::Write { source, .. } => lf(source),
        ScriptCall::Edits { path, edits } => {
            if edits.is_empty() || edits.len() > MAX_EDITS {
                return Err(format!("edits takes 1 to {MAX_EDITS} edits"));
            }
            let mut text = before.to_string();
            for (index, edit) in edits.iter().enumerate() {
                let path = path.clone();
                let call = match edit.clone() {
                    Edit::Replace { old, new, all } => ScriptCall::Replace { path, old, new, all },
                    Edit::Lines { start, end, text } => ScriptCall::Lines { path, start, end, text },
                };
                text = edited(&text, &call).map_err(|error| format!("Edit {}: {error}", index + 1))?;
            }
            return Ok(text);
        }
        ScriptCall::Replace { old, new, all, .. } => {
            let (old, new) = (lf(old), lf(new));
            match (text.matches(old.as_str()).count(), all) {
                _ if old.is_empty() => return Err("old is empty; use lines to insert".into()),
                (0, _) => {
                    return Err("old was not found; read the script again (script read) and copy it exactly".into());
                }
                (1, _) | (_, true) => text.replace(old.as_str(), &new),
                (count, false) => {
                    let lines: Vec<String> = text
                        .match_indices(old.as_str())
                        .take(10)
                        .map(|(at, _)| (text[..at].matches('\n').count() + 1).to_string())
                        .collect();
                    return Err(format!(
                        "old matches {count} places, starting on lines {}; add surrounding lines so it matches \
                         once, or pass all",
                        lines.join(", ")
                    ));
                }
            }
        }
        ScriptCall::Lines { start, end, text: new, .. } => {
            let trailing = text.ends_with('\n') || text.is_empty();
            let mut lines: Vec<&str> = text.split('\n').collect();
            if text.ends_with('\n') || text.is_empty() {
                lines.pop();
            }
            let end = end.unwrap_or(*start);
            if *start == 0 || *start > lines.len() + 1 || end.saturating_add(1) < *start || end > lines.len() {
                return Err(format!(
                    "The script has {} lines: start goes from 1 to {}, end from start - 1 (insert) to {}",
                    lines.len(),
                    lines.len() + 1,
                    lines.len()
                ));
            }
            let new = lf(new);
            let inserted: Vec<&str> = match new.is_empty() {
                true => Vec::new(),
                false => new.strip_suffix('\n').unwrap_or(&new).split('\n').collect(),
            };
            lines.splice(start - 1..end, inserted);
            let mut joined = lines.join("\n");
            if trailing && !joined.is_empty() {
                joined.push('\n');
            }
            joined
        }
    };
    Ok(if crlf { after.replace('\n', "\r\n") } else { after })
}

fn invalid(error: serde_json::Error) -> String {
    format!("Invalid arguments: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_shows_lines_around_a_match_as_grep_does() {
        let result = json!({"total": 1, "results": [{"path": "ServerScriptService/Main", "class": "Script", "hits": 2,
            "lines": [{"line": 3, "text": "local a = 1", "context": true}, {"line": 4, "text": "\tfind()"}]}]});
        let out = search(Path::new("C:/MyGame"), &result);
        assert!(out.ends_with("\n  3- local a = 1\n  4: \tfind()\n  ... 1 more lines"), "{out}");

        // With files, only how many lines match; a property search shows the value it matched.
        let result = json!({"total": 2, "results": [{"path": "ServerScriptService/Main", "class": "Script",
            "hits": 4, "lines": []}, {"path": "Workspace/Door", "class": "Part", "value": "false"}]});
        let out = search(Path::new("C:/MyGame"), &result);
        assert!(
            out.ends_with(":\nServerScriptService/Main [Script] (4 lines)\nWorkspace/Door [Part] = false"),
            "{out}"
        );
    }

    #[test]
    fn a_preview_shows_the_lines_a_replace_changes() {
        let before = "local a = old()\nprint(a)\nreturn old";
        assert_eq!(
            line_diff(before, "local a = new()\nprint(a)\nreturn new", 12),
            ["     1 - local a = old()", "     1 + local a = new()", "     3 - return old", "     3 + return new"]
        );
        // A replace that adds a line shows the span between the first and last change.
        assert_eq!(
            line_diff(before, "local a = new()\nlocal b = 1\nprint(a)\nreturn old", 12),
            ["     1 - local a = old()", "     1 + local a = new()", "     2 + local b = 1"]
        );
        assert_eq!(
            line_diff(before, "x\ny\nz", 2),
            ["     1 - local a = old()", "     1 + x", "       ... 4 more changed lines"]
        );
    }

    #[test]
    fn an_asset_preview_names_its_most_common_classes() {
        let mut classes: Map<String, Value> = (1..=12).map(|n| (format!("Class{n:02}"), json!(1))).collect();
        classes.insert("Part".into(), json!(40));
        classes.insert("Script".into(), json!(3));
        assert_eq!(
            class_counts(&classes),
            " (40 Part, 3 Script, 1 Class01, 1 Class02, 1 Class03, 1 Class04, 1 Class05, 1 Class06, 1 Class07, \
             1 Class08 and 4 more classes)"
        );
    }

    #[test]
    fn a_scene_report_reads_as_indented_sizes() {
        let result = json!({"triangles": {"Name": "TriangleComposition", "Sizes": {"Drawcalls": 8},
            "Children": [{"Name": "Sky", "Sizes": {"Drawcalls": 4}}, "... 2 more"]}, "audio": "(failed: beta off)",
            "animations": {"Name": "Animations", "Size": 3, "Children": [{"Name": "Run", "Size": 2, "AssetId": "123456"}]}});
        assert_eq!(
            scene_text(&result),
            "animations:\n  Animations: 3\n    Run: 2 (asset 123456)\naudio: (failed: beta off)\ntriangles:\n  \
             TriangleComposition: Drawcalls 8\n    Sky: Drawcalls 4\n    ... 2 more"
        );
    }

    #[test]
    fn a_huge_luau_result_is_cut_with_a_note() {
        let session = Session::new(0, PathBuf::from("C:/MyGame"));
        let printed = |n: usize| OutputLine {
            seq: n as u64,
            level: Level::Output,
            context: LuauContext::Edit,
            text: format!("line {n}"),
            plugin: false,
        };
        let value = Value::String("x".repeat(MAX_VALUE + 5));
        let output = (1..=OUTPUT_LINES as usize + 50).map(printed).collect();
        let result = LuauResult { ok: true, value, output, wrote: None, unverified: None };
        let text = luau(&session, result).unwrap();
        assert!(text.contains(" more characters. Return less, or a part at a time.)\nOutput:"), "{text:.200}");
        assert!(text.contains("\n(Only the last 200 of 250 printed lines.)\nline 51\n"));
        assert!(text.ends_with("\nline 250") && !text.contains("\nline 50\n"));
        assert!(text.len() < MAX_VALUE + 4000);
    }

    #[test]
    fn a_playtest_runs_code_results_are_cut_as_run_luau_cuts_them() {
        let printed = |n: usize| OutputLine {
            seq: n as u64,
            level: Level::Output,
            context: LuauContext::Server,
            text: format!("line {n}"),
            plugin: false,
        };
        let output = (1..=5000).map(printed).collect();
        let result = LuauResult { ok: true, value: json!(1), output, wrote: None, unverified: None };
        let mut out = String::new();
        ran(&mut out, "Server code", Ok(result));
        assert!(
            out.starts_with("\nServer code returned 1\nServer code printed:\n(Only the last 200 of 5000"),
            "{out:.200}"
        );
        assert!(out.ends_with("\nline 5000") && !out.contains("\nline 4800\n"));
        // A failure carries everything the code printed; it is cut too.
        let failed = LuauResult {
            ok: false,
            value: json!("x".repeat(200_000)),
            output: Vec::new(),
            wrote: None,
            unverified: None,
        };
        let mut out = String::new();
        ran(&mut out, "Player1's client", Ok(failed));
        assert!(out.len() < MAX_VALUE + 200 && out.ends_with("Return less, or a part at a time.)"), "{}", out.len());
    }

    fn lines(start: usize, end: Option<usize>, text: &str) -> ScriptCall {
        ScriptCall::Lines { path: "x".into(), start, end, text: text.into() }
    }

    fn replace(old: &str, new: &str, all: bool) -> ScriptCall {
        ScriptCall::Replace { path: "x".into(), old: old.into(), new: new.into(), all }
    }

    #[test]
    fn several_edits_apply_in_order_or_not_at_all() {
        let source = "local a = 1\r\nlocal b = 2\r\nreturn a\r\n";
        let edits =
            |edits: Value| ScriptCall::Edits { path: "x".into(), edits: serde_json::from_value(edits).unwrap() };
        // Bottom up keeps the numbers read gave; a replace sees what the lines edit left.
        let both = edits(json!([{"start": 3, "text": "return a + b"}, {"old": "b = 2", "new": "b = 3"}]));
        assert_eq!(edited(source, &both).unwrap(), "local a = 1\r\nlocal b = 3\r\nreturn a + b\r\n");
        let missing = edits(json!([{"old": "a = 1", "new": "a = 0"}, {"old": "zzz", "new": "d"}]));
        assert!(edited(source, &missing).unwrap_err().starts_with("Edit 2: old was not found"));
    }

    #[test]
    fn script_edits_replace_insert_and_delete_lines_keeping_line_endings() {
        let source = "local a = 1\nlocal b = 2\nreturn a\n";
        assert_eq!(edited(source, &lines(2, None, "local b = 3")).unwrap(), "local a = 1\nlocal b = 3\nreturn a\n");
        assert_eq!(
            edited(source, &lines(1, Some(0), "--!strict\n")).unwrap(),
            "--!strict\nlocal a = 1\nlocal b = 2\nreturn a\n"
        );
        assert_eq!(edited(source, &lines(4, Some(3), "print(a)")).unwrap(), format!("{source}print(a)\n"));
        assert_eq!(edited(source, &lines(1, Some(2), "")).unwrap(), "return a\n");
        assert!(edited(source, &lines(5, None, "x")).unwrap_err().starts_with("The script has 3 lines"));
        let insert = |line: usize, text: &str| ScriptCall::Insert { path: "x".into(), line, text: text.into() };
        assert_eq!(edited(source, &insert(1, "--!strict")).unwrap(), format!("--!strict\n{source}"));
        assert_eq!(edited(source, &insert(4, "print(a)")).unwrap(), format!("{source}print(a)\n"));
        assert!(edited(source, &insert(0, "x")).is_err(), "lines start at 1");
        let delete = ScriptCall::Delete { path: "x".into(), start: 2, end: Some(3) };
        assert_eq!(edited(source, &delete).unwrap(), "local a = 1\n");

        let windows = source.replace('\n', "\r\n");
        let after = edited(&windows, &replace("local b = 2\nreturn a", "return 2", false)).unwrap();
        assert_eq!(after, "local a = 1\r\nreturn 2\r\n");
    }

    #[test]
    fn a_render_says_when_the_viewport_capped_it_whether_studio_had_the_files_and_what_a_video_holds() {
        let image = |width| hangar_control::RenderedImage { path: "a.png".into(), width, height: 473, label: None };
        let failed = Some(FilesSynced::Failed("Lobby's Studio has not applied revision 3".into()));
        let rendered =
            Rendered { images: vec![image(841)], files: failed, storyboard: None, video: None, window: None };
        assert_eq!(
            rendered_text(&rendered, Some(1280)),
            "saved a.png (841x473).\nCapped at 841 wide, not the 1280 asked: a render is no wider than Studio's \
             viewport, which a larger Studio window makes wider.\nStudio may lack your latest file edits, so this can \
             show older files: Lobby's Studio has not applied revision 3"
        );
        let rendered = Rendered {
            images: vec![image(1279)],
            files: Some(FilesSynced::Synced),
            storyboard: None,
            video: None,
            window: None,
        };
        assert_eq!(rendered_text(&rendered, Some(1280)), "saved a.png (1279x473).\nStudio had your latest file edits.");
        let why = "Studio cannot capture Player2's view: StudioCaptureService refuses.".to_string();
        let window = Some(hangar_control::FromWindow { why, viewport: false });
        let taken = Rendered { images: vec![image(1279)], files: None, storyboard: None, video: None, window };
        assert_eq!(
            rendered_text(&taken, Some(1280)),
            "saved a.png (1279x473).\nStudio could not capture this itself (Studio cannot capture Player2's view: \
             StudioCaptureService refuses), so Hangar took it from Studio's window: BillboardGuis and SurfaceGuis \
             show, and so do Studio's own overlays.\nIt shows all of Studio's window, as Hangar could not find the \
             viewport in it."
        );
        let board = hangar_control::Storyboard { columns: 2, at: vec![0, 1500, 3020], same: true };
        let rendered =
            Rendered { images: vec![image(1200)], files: None, storyboard: Some(board), video: None, window: None };
        assert_eq!(
            rendered_text(&rendered, None),
            "saved a.png (1200x473).\nA storyboard of 3 frames, 2 across, left to right then top to bottom, taken at \
             0.00, 1.50, 3.02 s.\nEvery frame came out the same: nothing moved, or Studio is not redrawing (a hidden \
             Studio can stop after a playtest; lane open with hidden false shows it)."
        );
        let video = Video {
            path: "v.mp4".into(),
            width: 1280,
            height: 720,
            millis: 2000,
            fps: 30,
            drawn: 30,
            bytes: 1_500_000,
            viewport: false,
            sound: Some(VideoSound::Silent),
        };
        assert_eq!(
            video_text(&video),
            [
                "Recorded v.mp4 (1280x720, 2.0 s at 30 fps, 1.5 MB), with a storyboard:",
                "It shows all of Studio's window, as Hangar could not find the viewport in it.",
                "It is silent: Studio played nothing meanwhile, or is muted in Windows' volume mixer.",
                "Studio drew only 30 new frames (15 a second), so some repeat.",
            ]
        );
        let heard = Video { drawn: 60, viewport: true, sound: Some(VideoSound::Recorded), ..video };
        assert_eq!(
            video_text(&heard),
            ["Recorded v.mp4 (1280x720, 2.0 s at 30 fps with sound, 1.5 MB), with a storyboard:"]
        );
    }

    #[test]
    fn a_microprofiler_summary_lists_scopes_per_frame_and_keeps_the_newest_captures() {
        let result = json!({"recorded": 1, "frames": 6, "read": 2, "seconds": 0.27, "mean": 66.7, "median": 66.5,
            "p95": 70.0, "max": 70.0, "worst": 812, "listed": 3, "skipped": 5,
            "scopes": [{"name": "stepContacts", "group": "Physics", "self": 12.5, "count": 40},
                {"name": "Render", "group": "", "self": 3.0, "count": 2}],
            "spikes": [{"frame": 812, "ms": 70.0, "scopes": [{"name": "stepContacts", "group": "Physics", "self": 9.25},
                {"name": "Render", "group": "", "self": 1.5}]}]});
        let text = microprofiler_text(&result, None, LuauContext::Server, 20);
        assert!(text.starts_with("Recorded 1 s in the playtest's server: 6 frames (0.27 s). Frame time: 66.7 ms mean"));
        assert!(text.contains("(absolute frame 812). About 15 frames a second"), "{text}");
        assert!(text.contains("\nReading stopped after 2 of the 6 frames"), "{text}");
        assert!(
            text.contains("\n    12.50    6.25      40  Physics/stepContacts\n     3.00    1.50       2  Render\n")
        );
        assert!(text.contains("\n1 more, and 5 idle or filtered out."), "{text}");
        assert!(text.ends_with("by self time in each:\n  frame 812, 70.0 ms: Physics/stepContacts 9.25, Render 1.50"));
        let fewer = microprofiler_text(&result, None, LuauContext::Server, 1);
        assert!(fewer.contains("\n2 more, and 5 idle"), "a comparison asks for every scope, then lists top: {fewer}");

        let dir = tempfile::tempdir().unwrap();
        for _ in 0..KEPT_CAPTURES + 2 {
            save_capture(dir.path(), b"capture", LuauContext::Edit).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let newest = save_capture(dir.path(), b"newest", LuauContext::Client).unwrap();
        assert!(newest.to_string_lossy().ends_with("-client.gprx"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), KEPT_CAPTURES);
        assert!(newest.is_file(), "the newest stays");
    }

    #[test]
    fn a_comparison_lists_the_scopes_whose_time_a_frame_changed_most() {
        let scope = |name: &str, own: f64| json!({"name": name, "group": "", "self": own});
        let before = json!({"frames": 10, "read": 10, "mean": 20.0, "median": 18.0, "p95": 30.0, "max": 40.0,
            "scopes": [scope("Physics", 50.0), scope("Render", 30.0), scope("Gone", 10.0)]});
        // Twice as many frames: Physics costs the same a frame, Render less, New is new.
        let after = json!({"frames": 20, "read": 20, "mean": 15.0, "median": 15.0, "p95": 20.0, "max": 40.0,
            "scopes": [scope("Physics", 100.0), scope("Render", 20.0), scope("New", 4.0)]});
        let text = compared_text(&before, &after, "old.gprx", 10);
        assert!(text.starts_with("Against old.gprx (10 frames): mean 20 to 15 ms (-25%), median 18 to 15 ms (-17%)"));
        assert!(text.contains("max 40 to 40 ms (+0%)."), "{text}");
        assert!(
            text.ends_with("\n   -2.00     3.00     1.00  Render\n   -1.00     1.00     0.00  Gone\n   +0.20     0.00     0.20  New"),
            "{text}"
        );
        assert!(compared_text(&before, &before, "a", 10).ends_with("No scope changed by 0.01 ms a frame or more."));
    }

    #[test]
    fn a_replace_must_match_once_unless_all() {
        let source = "x = 1\nx = 1\n";
        let twice = edited(source, &replace("x = 1", "y", false)).unwrap_err();
        assert!(twice.starts_with("old matches 2 places, starting on lines 1, 2;"), "{twice}");
        assert_eq!(edited(source, &replace("x = 1", "y", true)).unwrap(), "y\ny\n");
        assert!(edited(source, &replace("z", "y", false)).unwrap_err().starts_with("old was not found"));
    }

    #[test]
    fn trees_show_files_where_they_start_and_say_what_is_cut() {
        let result = json!({"roots": [{"name": "ServerScriptService", "class": "ServerScriptService", "children": [
            {"name": "Main", "class": "Script", "file": "/game/src/Main", "children": [
                {"name": "Util", "class": "ModuleScript", "file": "/game/src/Main"}]},
            {"name": "Map", "class": "Model", "more": 12, "off": false},
            {"name": "Old", "class": "Script", "off": true}, {"name": "Shop", "class": "ScreenGui", "off": true},
            {"name": "Door", "class": "Model", "nth": 1}, {"name": "Door", "class": "Part", "nth": 2},
            {"name": "Crate", "class": "Part", "count": 3, "named": 3}]}]});
        assert_eq!(
            tree(Path::new("/game"), &result),
            "ServerScriptService\n  Main [Script]  src/Main\n    Util [ModuleScript]\n  Map [Model]  +12 more\n  \
             Old [Script]  (disabled)\n  Shop [ScreenGui]  (hidden)\n  \
             Door[1] [Model]\n  Door[2] [Part]\n  Crate [Part]  x3 (Crate[1] to Crate[3])\n\
             (Pass a deeper path, or a larger depth or limit, to see more.)"
        );
        let empty = json!({"roots": [{"name": "StarterGui", "class": "StarterGui", "file": "/game/src/gui"}]});
        assert_eq!(tree(Path::new("/game"), &empty), "StarterGui  src/gui  (empty)");
    }

    #[test]
    fn inspect_names_children_and_says_when_every_property_is_at_its_default() {
        let result = json!({"path": "Workspace/Crates", "class": "Model", "properties": {}, "defaults": 7,
            "children": 7, "childNames": ["Crate x6", "Label"]});
        assert_eq!(
            inspect(Path::new("/game"), &result),
            "Workspace/Crates [Model]\nProperties: all 7 at their defaults; name them in properties to read them\n\
             Children: 7 (Crate x6, Label)"
        );
    }

    #[test]
    fn attributes_set_to_null_travel_as_unset_in_ops_too() {
        let mut args = json!({"ops": [{"action": "set", "path": "A", "attributes": {"Gone": null, "Kept": 1}}],
            "attributes": {"Kept": true}, "properties": {"PrimaryPart": null, "Anchored": true}});
        unset_nulls(&mut args);
        assert_eq!(args["ops"][0]["attributes"], json!({"Kept": 1}));
        assert_eq!(args["ops"][0]["unset"], json!(["Gone"]));
        assert!(args.get("unset").is_none(), "nothing to remove at the top");
        // A property set to null is cleared.
        assert_eq!((&args["properties"], &args["clear"]), (&json!({"Anchored": true}), &json!(["PrimaryPart"])));
    }

    #[test]
    fn output_folds_repeats_and_stacks() {
        let line = |seq, level, text: &str| OutputLine {
            seq,
            level,
            context: LuauContext::Edit,
            text: text.into(),
            plugin: false,
        };
        let lines = [
            line(1, Level::Error, "attempt to index nil"),
            line(2, Level::Info, "Stack Begin"),
            line(3, Level::Info, "Script 'ServerScriptService.Main', Line 3"),
            line(4, Level::Info, "Script 'ReplicatedStorage.Util', Line 10"),
            line(5, Level::Info, "Stack End"),
            line(6, Level::Output, "tick"),
            line(7, Level::Output, "tick"),
            line(8, Level::Warning, "tick"),
        ];
        let folded = concat!(
            "error: attempt to index nil\n  at ServerScriptService.Main:3, ReplicatedStorage.Util:10\n",
            "tick (x2)\nwarning: tick"
        );
        assert_eq!(output(&lines, false, false), folded);
        // Another plugin's lines are left out, an error with its stack counted as one, unless asked for.
        let plugin = |line: OutputLine| OutputLine { plugin: true, ..line };
        let theirs = lines.clone().map(plugin);
        let left = "(4 lines from other plugins left out; studio_output with all and plugins true shows them.)";
        assert_eq!(output(&[lines.as_slice(), theirs.as_slice()].concat(), false, false), format!("{folded}\n{left}"));
        assert!(output(&theirs[..5], false, false).starts_with("No new output besides 1 line from another plugin;"));
        assert_eq!(output(&theirs, false, true), folded);
        // Once a playtest prints too, each context's lines say where they come from.
        let server = |seq, text: &str| OutputLine { context: LuauContext::Server, ..line(seq, Level::Error, text) };
        let mixed = [line(1, Level::Error, "boom"), server(2, "boom"), server(3, "boom"), line(4, Level::Output, "hi")];
        assert_eq!(output(&mixed, false, false), "[edit]\nerror: boom\n[server]\nerror: boom (x2)\n[edit]\nhi");
    }

    #[test]
    fn reads_number_lines_and_say_how_to_read_on() {
        let source: String = (1..=450).map(|n| format!("line {n}\n")).collect();
        let read = numbered(&source, Some(10), None);
        assert!(read.starts_with("  10  line 10\n"));
        assert!(read.ends_with(" 409  line 409\n... 41 more lines; pass from=410 to read on."));
        assert_eq!(numbered("a\nb", Some(2), Some(2)), "   2  b");
        assert_eq!(numbered("a\nb", Some(5), None), "(The script has 2 lines.)");
    }

    #[test]
    fn reading_a_property_scripts_cannot_read_says_what_sync_does_with_it() {
        let error = "Hangar:1: RejectCharacterDeletions is not a valid member of Workspace \"Workspace\"";
        assert!(unscriptable(error).starts_with("\nWorkspace.RejectCharacterDeletions is a property scripts can"));
        assert_eq!(unscriptable("Gravity2 is not a valid member of Workspace \"Workspace\""), "", "a typo");
    }
}

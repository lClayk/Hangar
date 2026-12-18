//! MCP over stdio: newline-delimited JSON-RPC 2.0.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufWriter, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use hangar_control::{Action, ClientInfo, Env, HostKind, PlaceInfo, Rule, Side, SyncMode};
use hangar_core::guidance::Block;
use serde_json::{Map, Value, json};

use crate::session::Session;
use crate::{proxy, tools};

/// Supported MCP versions, newest first; the newest is offered when a client asks for another.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// How long tools/list waits for another Studio MCP server to start (see `proxy`), within the
/// client's startup limit; one that starts later reaches the client as a changed list.
const LIST_WAIT: Duration = Duration::from_secs(5);
/// How often a tool call the client asked progress for says it is still running, so a client that
/// counts its timeout from the last progress keeps waiting on a long Studio command.
const PROGRESS_EVERY: Duration = Duration::from_secs(10);

thread_local! {
    /// Set once the client cancels the tool call this thread runs (see `cancelled`).
    static CANCELLED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Whether the client cancelled the tool call this thread runs (`notifications/cancelled`), for a
/// call that waits long to stop early. Its reply is dropped either way.
pub fn cancelled() -> bool {
    CANCELLED.with(|cell| cell.borrow().as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)))
}

/// Reads requests until `input` closes, then calls `closed` and ends the session. Tool calls run on
/// their own threads so pings and quick calls stay responsive while one waits on the user or
/// Studio; those still running when `closed` returns are waited for. HangarMCP ends its session and
/// exits in `closed`, as no one is left to answer: a call can wait on Studio for minutes. When a
/// call finds a different kind of host than before, the client hears `tools/list_changed`. A tool
/// call the client cancels gets no reply, as MCP asks. One that carries a `progressToken` hears
/// progress while it runs (see `tick`).
pub fn serve(input: impl BufRead, output: impl Write + Send, session: &Session, closed: impl FnOnce()) {
    // A JSON response can contain thousands of tiny writes, or several large images.
    // Coalesce the former without allocating another copy of the latter.
    let output = Mutex::new(BufWriter::with_capacity(64 * 1024, output));
    let write = |response: &Value| {
        let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
        // When stdout is gone there is no one left to tell.
        let _ = write_response(&mut output, response);
    };
    let write = &write;
    let respond = |message: Map<String, Value>| {
        // Never let one bad request end the session.
        let response = panic::catch_unwind(AssertUnwindSafe(|| handle(session, &message))).unwrap_or_else(|panic| {
            let id = message.get("id")?.clone();
            Some(error(id, -32603, &panic_message(&*panic)))
        });
        response.filter(|_| !cancelled())
    };
    let respond = &respond;
    let sent = |response: Option<Value>| {
        if let Some(response) = response {
            write(&response);
        }
        if session.take_changed() | proxy::take_ready() {
            write(&json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
        }
    };
    let sent = &sent;
    let reply = |message: Map<String, Value>| sent(respond(message));
    // Tool calls still running, by request id, with whether the client cancelled them. A client
    // may reuse an id while a call with it runs, so each id holds every such call's flag.
    let running: Mutex<HashMap<String, Vec<Arc<AtomicBool>>>> = Mutex::new(HashMap::new());
    let calls = || running.lock().unwrap_or_else(PoisonError::into_inner);
    let calls = &calls;
    thread::scope(|scope| {
        for line in input.split(b'\n') {
            let Ok(line) = line else { break };
            if line.trim_ascii().is_empty() {
                continue;
            }
            match serde_json::from_slice(&line) {
                Ok(Value::Object(message)) if message.get("method").and_then(Value::as_str) == Some("tools/call") => {
                    let id = message.get("id").map(Value::to_string).unwrap_or_default();
                    let flag = Arc::new(AtomicBool::new(false));
                    calls().entry(id.clone()).or_default().push(Arc::clone(&flag));
                    let token = message.get("params").and_then(|params| params["_meta"].get("progressToken")).cloned();
                    let progress = token.map(|token| {
                        let (stop, stopped) = mpsc::channel::<()>();
                        (stop, scope.spawn(move || tick(&token, &stopped, PROGRESS_EVERY, write)))
                    });
                    scope.spawn(move || {
                        CANCELLED.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&flag)));
                        // Where this process hosts the bridge port, a command still waiting its turn is withdrawn.
                        let response = hangar_server::cancellable(Arc::clone(&flag), || respond(message));
                        // No progress once the call has answered.
                        if let Some((stop, ticker)) = progress {
                            drop(stop);
                            let _ = ticker.join();
                        }
                        sent(response);
                        let mut calls = calls();
                        if let Some(flags) = calls.get_mut(&id) {
                            flags.retain(|other| !Arc::ptr_eq(other, &flag));
                            if flags.is_empty() {
                                calls.remove(&id);
                            }
                        }
                    });
                }
                Ok(Value::Object(message))
                    if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled") =>
                {
                    // A notification: never answered, and one for a call that ended, or never ran, does nothing.
                    let id = message.get("params").and_then(|params| params.get("requestId")).map(Value::to_string);
                    for flag in id.and_then(|id| calls().get(&id).cloned()).into_iter().flatten() {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
                Ok(Value::Object(message)) => reply(message),
                Ok(_) => write(&error(Value::Null, -32600, "Invalid Request")),
                Err(_) => write(&error(Value::Null, -32700, "Parse error")),
            }
        }
        closed();
    });
    let _ = session.end();
}

/// Says a tool call with the client's progress `token` still runs, every `every`, until `stopped`
/// closes. Progress counts the notices, as MCP wants it to grow with each one.
fn tick(token: &Value, stopped: &Receiver<()>, every: Duration, write: &(dyn Fn(&Value) + Sync)) {
    let started = Instant::now();
    let mut count = 0;
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(every) {
        count += 1;
        let message = format!("Still running after {} s", started.elapsed().as_secs());
        write(&json!({"jsonrpc": "2.0", "method": "notifications/progress",
            "params": {"progressToken": token, "progress": count, "message": message}}));
    }
}

fn write_response(output: &mut BufWriter<impl Write>, response: &Value) -> std::io::Result<()> {
    serde_json::to_writer(&mut *output, response)?;
    output.write_all(b"\n")?;
    output.flush()
}

/// Response for one JSON-RPC request, or None for notifications.
fn handle(session: &Session, message: &Map<String, Value>) -> Option<Value> {
    let id = message.get("id")?;
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Some(error(id.clone(), -32600, "Invalid Request: no method"));
    };
    let no_params = Map::new();
    let params = message.get("params").and_then(Value::as_object).unwrap_or(&no_params);
    let result = match method {
        "initialize" => {
            let client = params.get("clientInfo");
            let text = |key: &str| client.and_then(|client| client.get(key)?.as_str()).unwrap_or_default().to_string();
            session.initialize(ClientInfo { name: text("name"), version: text("version") });
            proxy::start(session);
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = PROTOCOL_VERSIONS.into_iter().find(|version| Some(*version) == requested);
            let instructions = instructions(session);
            // Registered now, so the instructions hold the game's guidance.
            session.take_briefing();
            json!({
                "protocolVersion": version.unwrap_or(PROTOCOL_VERSIONS[0]),
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "hangar", "version": env!("CARGO_PKG_VERSION")},
                "instructions": instructions,
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let own = tools::specs(session.list_tools(), tools::can_check(session), session.fullscreen_recordings());
            json!({ "tools": proxy::tools(session, own, LIST_WAIT) })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let no_args = Map::new();
            let args = params.get("arguments").and_then(Value::as_object).unwrap_or(&no_args);
            let mut result = match proxy::of(session, Duration::ZERO) {
                Some(Ok(proxy)) if proxy.answers(name) => proxy.call(session, name, Value::Object(args.clone())),
                _ => {
                    let reply = tools::run(session, name, args);
                    let mut result = json!({"isError": reply.is_err()});
                    result["content"] = match reply {
                        Ok(reply) => Value::Array(content(reply)),
                        Err(message) => json!([{"type": "text", "text": message}]),
                    };
                    result
                }
            };
            // A session that registered after initialize never had the game's guidance: the first
            // reply after it registers brings it, ahead of the tool's own, as does the first after
            // another Studio MCP server failed to start.
            let briefing = session.take_briefing().then(|| instructions(session));
            let notes: Vec<Value> = briefing
                .into_iter()
                .chain(proxy::take_failure())
                .map(|text| json!({"type": "text", "text": text}))
                .collect();
            if !notes.is_empty() {
                let own = result["content"].as_array_mut().map(std::mem::take).unwrap_or_default();
                result["content"] = Value::Array(notes.into_iter().chain(own).collect());
            }
            result
        }
        _ => return Some(error(id.clone(), -32601, &format!("Method not found: {method}"))),
    };
    let mut response = json!({"jsonrpc": "2.0", "id": id});
    response["result"] = result;
    Some(response)
}

/// The guide for the session's host, then what it gave at registration: the game and the skills
/// index, or for a folder in no game how the Studio tools work there, and the game whose Studio it
/// works in when it does; or only why no host could be reached, since no tool works yet.
fn instructions(session: &Session) -> String {
    let Some(registered) = session.registered() else {
        let error = session.error().unwrap_or_default();
        return format!("Not connected to Hangar yet: {error} Tools connect once it is.");
    };
    let say = |block: Block| registered.guidance.get(&block).map_or(block.default_text(), String::as_str);
    let studio = match &registered.studio_tools {
        Some(server) => other_studio_tools(&server.name),
        None => say(Block::Studio).to_string(),
    };
    let mut text = match registered.host {
        HostKind::App if registered.no_game && !registered.workspace.is_empty() => format!(
            "{}\n\nYou work in a Studio of the game {}, so Hangar shows what you do there under {} and the user can \
             revert your Studio changes.\n\n{}{}",
            say(Block::NoGame),
            registered.workspace,
            registered.workspace,
            studio,
            synced(&registered.places, say)
        ),
        HostKind::App if registered.no_game => format!("{}\n\n{studio}", say(Block::NoGame)),
        HostKind::App => format!("{}\n\n{studio}{}", say(Block::Hangar), synced(&registered.places, say)),
        HostKind::Sync => format!(
            "hangar-sync serves {} to Studio. Studios connect from the Hangar button in Studio's Plugins tab, with port \
             {}.\n\n{}\n\n{}",
            registered.workspace,
            session.port(),
            say(Block::Studio),
            say(Block::Sync)
        ),
        HostKind::Studio => format!(
            "No project syncs here: changes live in Studio's place, so save it in Studio to keep them. Studios \
             connect from the Hangar button in Studio's Plugins tab, with port {}.{}\n\n{}",
            session.port(),
            if session.hosting() { " This session hosts that port for the others." } else { "" },
            say(Block::Studio)
        ),
    };
    if registered.host != HostKind::App || registered.no_game {
        if registered.no_game && !registered.skills.is_empty() {
            text.push_str("\nThe game's skills:");
            for skill in &registered.skills {
                let _ = write!(text, "\n- {}: {}", skill.name, skill.summary);
            }
        }
        return text;
    }
    let places = tools::places(&session.folder(), &registered.places, false);
    let sides = sides(&registered.sides, say(Block::TestFirst));
    let _ = write!(text, "\n\nGame: {}.", registered.workspace);
    // A game named from outside every game folder, or the only one (`Registered::folder`).
    if let Some(folder) = &registered.folder {
        let _ = write!(
            text,
            " Your own folder is in no game, so you work in this one as if from its folder: edit its files in {}.",
            folder.display()
        );
    }
    let _ = write!(text, "\n{places}\n{sides}");
    if !registered.skills.is_empty() {
        text.push_str("\nSkills:");
        for skill in &registered.skills {
            let _ = write!(text, "\n- {}: {}", skill.name, skill.summary);
        }
    }
    text
}

/// How the game's places sync, for the ones it has: Hangar Sync both ways, Rojo one way. `say`
/// gives a guidance block's text.
fn synced<'a>(places: &[PlaceInfo], say: impl Fn(Block) -> &'a str) -> String {
    let uses = |mode: SyncMode| places.iter().any(|place| place.mode == mode);
    let mut text = String::new();
    if uses(SyncMode::Hangar) {
        let _ = write!(text, "\n\n{}", say(Block::Sync));
    }
    if uses(SyncMode::Rojo) {
        let _ = write!(text, "\n\n{}", say(Block::Rojo));
    }
    text
}

/// What the instructions say of the Studio tools when they come from another server (`proxy`), in
/// place of Hangar's Studio tools block.
fn other_studio_tools(name: &str) -> String {
    format!(
        "Studio tools come from {name}, which the user picked in Hangar. It reaches Studio its own way, not through your \
         lane: with several Studios open, make sure it works in your lane's. Before each of its calls Hangar waits until \
         Studio has your latest file edits; edit synced scripts in their files, never through it."
    )
}

/// The game's experiences and their rules, as the instructions put them: which ones there are, a
/// line per experience grouping its actions by rule and naming those no key can do there, and,
/// only when the game has both, a nudge to try things on test first. A game without a test experience gets no advice about one.
fn sides(sides: &[Side], test_first: &str) -> String {
    let what = |env| match env {
        Env::Test => "test (a copy for trying changes)",
        Env::Live => "live (what players use)",
    };
    let mut text = match sides {
        [] => return "No experience is linked yet, so cloud has nothing to reach.".into(),
        [only] if only.env == Env::Live => {
            format!("Experience: {}, the only one. cloud reads it without env; changes need env live.", what(only.env))
        }
        [only] => format!("Experience: {}, the only one, so cloud uses it.", what(only.env)),
        [first, rest @ ..] => {
            let rest: Vec<_> = rest.iter().map(|side| what(side.env)).collect();
            format!("Experiences: {}, which cloud uses unless you pass env, and {}.", what(first.env), rest.join(", "))
        }
    };
    for side in sides {
        let env = side.env.label().to_lowercase();
        match side.key {
            true => {
                _ = write!(text, "\nOn {env}: {}.", rules(&side.rules));
                if !side.missing.is_empty() {
                    let names = calls(side.missing.iter());
                    let fail = if names.len() == 1 { "it fails" } else { "they fail" };
                    _ = write!(
                        text,
                        " No key there has the scope for {}, so {fail} until the user adds or re-checks one in \
                         Hangar's Keys.",
                        and_list(&names)
                    );
                }
            }
            false => {
                _ = write!(
                    text,
                    "\nOn {env}: no key reaches it yet, so cloud fails there until the user adds one in Hangar's Keys."
                )
            }
        }
    }
    if sides.len() > 1 {
        let _ = write!(text, "\n{test_first}");
    }
    text
}

/// One experience's rules, grouped by the cloud actions each gates: "read_datastore is allowed;
/// publish and execute_luau ask the user", or "everything asks the user".
fn rules(rules: &[(Action, Rule)]) -> String {
    let groups = [
        (Rule::Allow, "is allowed", "are allowed"),
        (Rule::Ask, "asks the user", "ask the user"),
        (Rule::Deny, "is denied", "are denied"),
    ];
    let mut parts = Vec::new();
    for (rule, one, many) in groups {
        let actions: Vec<&Action> = rules.iter().filter(|(_, r)| *r == rule).map(|(action, _)| action).collect();
        let names = calls(actions.iter().copied());
        match names.len() {
            0 => {}
            _ if actions.len() == rules.len() => return format!("everything {one}"),
            1 => parts.push(format!("{} {one}", names[0])),
            _ => parts.push(format!("{} {many}", and_list(&names))),
        }
    }
    parts.join("; ")
}

/// The cloud tool's actions that `actions` gate: read_datastore, publish.
fn calls<'a>(actions: impl Iterator<Item = &'a Action>) -> Vec<String> {
    actions.flat_map(|action| action.calls()).map(|name| name.to_string()).collect()
}

/// "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => items.concat(),
    }
}

/// A tool's reply as MCP content: its text, then each of its images whose file can be read.
fn content(reply: tools::Reply) -> Vec<Value> {
    use base64::Engine as _;
    let mut text = json!({"type": "text"});
    text["text"] = Value::String(reply.text);
    let mut content = vec![text];
    for path in reply.images {
        let Ok(data) = std::fs::read(&path) else { continue };
        let jpeg = path.extension().is_some_and(|ext| ext == "jpg");
        let data = base64::engine::general_purpose::STANDARD.encode(data);
        let mut image = json!({"type": "image", "mimeType": if jpeg { "image/jpeg" } else { "image/png" }});
        image["data"] = Value::String(data);
        content.push(image);
    }
    content
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    match (panic.downcast_ref::<&str>(), panic.downcast_ref::<String>()) {
        (Some(message), _) => (*message).to_string(),
        (_, Some(message)) => message.clone(),
        _ => "Internal error".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use hangar_control::fake::Fake;
    use hangar_control::{ActionReply, ApprovalId, Client, ControlServer, Notifier};

    use super::*;

    #[test]
    fn response_writes() {
        #[derive(Default)]
        struct Sink {
            writes: usize,
            bytes: Vec<u8>,
        }
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.writes += 1;
                self.bytes.write(buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let response = json!({"jsonrpc":"2.0","id":1,"result":(0..4096).collect::<Vec<_>>()});
        let mut before = Sink::default();
        writeln!(before, "{response}").unwrap();
        let mut after = BufWriter::with_capacity(64 * 1024, Sink::default());
        write_response(&mut after, &response).unwrap();
        let after = after.get_ref();
        assert_eq!(before.bytes, after.bytes);
        assert_eq!(after.writes, 1);
        eprintln!("{} bytes, Write calls: {} -> {}", after.bytes.len(), before.writes, after.writes);
    }

    /// Serves `messages` to a session in `cwd` against `fake`, and returns the replies by id.
    fn exchange(fake: Arc<Fake>, cwd: &Path, messages: &[Value]) -> HashMap<String, Value> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        let wait = Duration::from_millis(200);
        let server = ControlServer::start_at(fake, Notifier::default(), path.clone(), wait).unwrap();
        let session = Session::with_client(Client::new(path), cwd.to_path_buf());
        let mut input: String = messages.iter().map(|message| format!("{message}\n")).collect();
        input.push_str("\nnot json\n");
        let mut output = Vec::new();
        serve(input.as_bytes(), &mut output, &session, || {});
        server.close();
        // Replies by id, notifications by method.
        output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice::<Value>(line).unwrap())
            .map(|response| match response["method"].as_str() {
                Some(method) => (method.to_string(), response),
                None => (response["id"].to_string(), response),
            })
            .collect()
    }

    fn call(id: u64, name: &str, arguments: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
    }

    fn initialize() -> Value {
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "clientInfo": {"name": "codex", "version": "0.9"}}})
    }

    fn text(response: &Value) -> &str {
        response["result"]["content"][0]["text"].as_str().unwrap()
    }

    fn names(response: &Value) -> Vec<&str> {
        response["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect()
    }

    #[test]
    fn an_app_session_registers_calls_tools_through_the_host_and_ends_at_eof() {
        let fake = Arc::new(Fake {
            request: ActionReply::Pending { approval: ApprovalId(7) },
            decided: Mutex::new(Some(ActionReply::Done { env: Env::Live, result: json!("saved") })),
            ..Fake::default()
        });
        let write = json!({"action": "write_datastore", "env": "live", "target": "PlayerData/1",
            "params": {"datastore": "PlayerData", "entry": "1", "value": 5}});
        let replies = exchange(
            fake.clone(),
            Path::new("C:/MyGame"),
            &[
                initialize(),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                call(3, "task", json!({"title": "Fix the shop"})),
                call(4, "cloud", write),
                call(5, "skill", json!({"name": "style"})),
                call(6, "delete_everything", json!({})),
                call(7, "run_luau", json!({})),
                call(8, "places", json!({"action": "open", "place": "Lobby"})),
                call(9, "lane", json!({"action": "open", "place": "Lobby"})),
                call(10, "lane", json!({"action": "open", "place": "Lobby", "separate": true, "owner": "Scout"})),
                call(11, "lane", json!({"action": "open", "place": "Lobby", "owner": "two words"})),
                call(12, "skill", json!({"name": "style", "owner": "Scout"})),
            ],
        );
        // The client's notification and the blank line get no reply.
        assert_eq!(replies.len(), 13);

        let initialized = &replies["1"]["result"];
        assert_eq!(initialized["protocolVersion"], "2025-03-26");
        assert_eq!(initialized["capabilities"]["tools"]["listChanged"], true);
        let instructions = initialized["instructions"].as_str().unwrap();
        assert!(instructions.contains(
            "Game: MyGame.\nPlaces (folder, sync, place IDs):\n- Lobby: places/Lobby, Hangar sync, live 123456\nStart \
             with lane open Lobby.\nExperiences: test (a copy for trying changes), which cloud uses unless you pass env, \
             and live (what players use).\nOn test: everything is allowed. No key there has the scope for upload_asset, \
             update_asset, grant_asset, get_asset, asset_versions, rollback_asset, archive_asset and restore_asset, so \
             they fail until the user adds or re-checks one in Hangar's Keys.\nOn live: no key reaches it yet, \
             so cloud \
             fails there until the user adds one in Hangar's Keys.\nTry changes on test first; take them to live once \
             they work there, or when the user asks.\nSkills:"
        ));
        assert!(instructions.contains("- style: How code is written here"));

        let listed = names(&replies["2"]);
        let studio = ["run_luau", "tree", "search", "inspect", "instance", "script", "selection", "render"];
        assert_eq!(listed[..3], ["task", "places", "lane"]);
        assert_eq!(listed[3..11], studio);
        assert!(listed.ends_with(&["cloud", "wait", "skill"]));

        assert_eq!(text(&replies["3"]), "Task: Fix the shop");
        assert_eq!(text(&replies["4"]), "saved"); // asked, then waited on within the same call
        assert_eq!(text(&replies["5"]), "Use tabs.");
        assert_eq!(replies["6"]["result"]["isError"], true);
        assert_eq!(text(&replies["6"]), "Unknown tool delete_everything");
        assert!(text(&replies["7"]).starts_with("Invalid arguments: missing field `code`"));
        assert_eq!(text(&replies["8"]), "Opened Lobby in Studio, connected to Hangar.");
        assert_eq!(
            text(&replies["9"]),
            "Lane 1 of Lobby: edit files in C:/MyGame-lane-1. Each save syncs into its hidden Studio, where the Studio \
             tools work."
        );
        // An owner's calls run as that owner in the host, which gives it a lane of its own.
        assert!(text(&replies["10"]).starts_with("Lane 2 of Lobby"), "{}", text(&replies["10"]));
        assert_eq!(text(&replies["11"]), "owner takes 1 to 32 letters, digits, - and _.");
        assert_eq!(text(&replies["12"]), "Use tabs.", "a tool that works in no lane ignores owner");
        assert_eq!(replies["null"]["error"]["code"], -32700);

        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(
            calls[0],
            json!(["register", null, {"client": {"name": "codex", "version": "0.9"},
            "cwd": "C:/MyGame", "pid": std::process::id()}])
        );
        assert_eq!(calls.last().unwrap(), &json!(["end", 1, null]));
        let mut ops = fake.ops();
        ops.sort();
        assert_eq!(
            ops,
            ["approval", "end", "lane", "lane", "open_place", "register", "request", "skill", "skill", "task"]
        );
    }

    #[test]
    fn a_call_asking_progress_hears_it_grow_until_it_stops() {
        let (stop, stopped) = mpsc::channel::<()>();
        let sent = Mutex::new(Vec::new());
        let write = |message: &Value| sent.lock().unwrap().push(message.clone());
        thread::scope(|scope| {
            let ticker = scope.spawn(move || tick(&json!("call-7"), &stopped, Duration::from_millis(20), &write));
            thread::sleep(Duration::from_millis(200));
            drop(stop);
            ticker.join().unwrap();
        });
        let sent = sent.into_inner().unwrap();
        assert!(sent.len() >= 2, "{sent:?}");
        assert_eq!(sent[0]["method"], "notifications/progress");
        assert_eq!(sent[0]["params"]["progressToken"], "call-7");
        let progress: Vec<u64> = sent.iter().filter_map(|m| m["params"]["progress"].as_u64()).collect();
        assert!(progress.len() == sent.len() && progress.windows(2).all(|w| w[0] < w[1]), "{progress:?}");
    }

    #[test]
    fn wait_without_approval_waits_for_hangar_and_a_cancelled_call_gets_no_reply() {
        let replies = exchange(
            Arc::new(Fake::default()),
            Path::new("C:/MyGame"),
            &[
                initialize(),
                // A call asking progress answers as any other.
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": {"name": "wait", "arguments": {"seconds": 1}, "_meta": {"progressToken": "w"}}}),
                // Still waiting on the user, so the host holds the call while the client cancels it.
                call(3, "wait", json!({"approval": 7})),
                json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3}}),
            ],
        );
        assert_eq!(text(&replies["2"]), "Hangar is running; its tools work.");
        assert!(!replies.contains_key("3"), "{replies:?}");
    }

    #[test]
    fn a_session_outside_every_game_learns_how_and_lists_the_connected_studios() {
        let fake = Arc::new(Fake { no_game: true, ..Fake::default() });
        let replies = exchange(fake.clone(), Path::new("C:/Notes"), &[initialize(), call(2, "places", json!({}))]);
        let instructions = replies["1"]["result"]["instructions"].as_str().unwrap();
        assert!(instructions.starts_with("Your folder is in no game in Hangar"), "{instructions}");
        assert!(!instructions.contains("Game:"), "{instructions}");
        assert_eq!(
            text(&replies["2"]),
            "Games you can work on by passing game (on lane open, task or places open):\n- MyGame: Lobby\nWithout a \
             game, you work in a Studio connected to Hangar. lane open picks one by studio (its number) or place (its \
             name or place ID), and you stay in it until it closes:\n\
             - 3: Lobby, place 123456, the user's Studio\n\
             - 7: Arena, place 234567, Arena lane 1's Studio"
        );

        // Naming a game registers again as this session, into that game, and the reply says so after its
        // guidance. Calls run at once, so this one goes in a session of its own.
        let named = call(3, "lane", json!({"action": "open", "place": "Lobby", "game": "MyGame"}));
        let replies = exchange(fake.clone(), Path::new("C:/Notes"), &[initialize(), named]);
        let content = replies["3"]["result"]["content"].as_array().unwrap();
        let texts: Vec<&str> = content.iter().filter_map(|c| c["text"].as_str()).collect();
        assert!(texts[0].contains("Game: MyGame. Your own folder is in no game"), "{}", texts[0]);
        assert!(texts[1].starts_with("You work in MyGame now: edit its files in C:/MyGame.\nLane 1 of Lobby"));
        let calls = fake.calls.lock().unwrap().clone();
        let again = calls.iter().rfind(|call| call[0] == "register").unwrap();
        assert_eq!((&again[2]["resume"], &again[2]["game"]), (&json!(1), &json!("MyGame")));
    }

    #[test]
    fn a_call_keeps_its_game_until_it_ends_and_a_named_game_is_where_files_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        let fake = Arc::new(Fake { no_game: true, ..Fake::default() });
        let wait = Duration::from_millis(200);
        let server = ControlServer::start_at(fake, Notifier::default(), path.clone(), wait).unwrap();
        let session = Session::with_client(Client::new(path), Path::new("C:/Notes").to_path_buf());
        // Calls run at once, so one may not switch the connection's game while another runs in it.
        let running = session.begin(None).unwrap();
        let Err(refused) = session.begin(Some("MyGame")) else { panic!("switched under a running call") };
        assert!(refused.starts_with("Another call on this connection is still running"), "{refused}");
        assert_eq!(session.folder(), Path::new("C:/Notes"));
        drop(running);
        let (_running, named) = session.begin(Some("MyGame")).unwrap();
        assert_eq!(named.as_deref(), Some("You work in MyGame now: edit its files in C:/MyGame."));
        // The files its tools take are the game's now, and so is whether check runs there.
        assert_eq!(session.folder(), Path::new("C:/MyGame"));
        assert!(session.take_changed(), "the tool list may have changed");
        server.close();
    }

    #[test]
    fn a_sync_host_lists_no_app_tools_and_studio_tools_name_files() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("Main.server.luau");
        std::fs::write(&script, "print(1)\r\nprint(2)\r\n").unwrap();
        let script_file = script.to_string_lossy().into_owned();
        let fake = Arc::new(Fake { host: HostKind::Sync, script_file, ..Fake::default() });
        let replies = exchange(
            fake.clone(),
            dir.path(),
            &[
                // Listed before the session connects: the app's tools, until it finds this host.
                json!({"jsonrpc": "2.0", "id": 0, "method": "tools/list"}),
                initialize(),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                json!({"jsonrpc": "2.0", "id": 7}),
                call(8, "sync", json!({})),
                call(9, &"x".repeat(1000), json!({})),
                call(3, "task", json!({"title": "Fix the shop"})),
                call(4, "tree", json!({"path": "Workspace"})),
                call(
                    5,
                    "instance",
                    json!({"action": "set", "path": "Workspace/Door",
                    "properties": {"Anchored": true}}),
                ),
                call(
                    6,
                    "script",
                    json!({"action": "replace", "path": "ServerScriptService/Main",
                    "old": "print(2)", "new": "print(3)"}),
                ),
            ],
        );
        assert!(replies["1"]["result"]["instructions"].as_str().unwrap().starts_with("hangar-sync serves MyGame"));
        assert!(names(&replies["0"]).contains(&"task"));
        assert!(replies.contains_key("notifications/tools/list_changed"), "the list shrank as it connected");
        let listed = names(&replies["2"]);
        assert!(listed.contains(&"sync") && listed.contains(&"studio_output"));
        assert!(!listed.iter().any(|name| ["task", "lane", "cloud"].contains(name)));
        assert_eq!(replies["7"]["error"]["code"], -32600, "a request without a method");
        assert_eq!(text(&replies["8"]), "sync needs an action: status, resolve, build, import.");
        assert_eq!(text(&replies["9"]), format!("Unknown tool {}...", "x".repeat(80)), "no 1000-character echo");
        assert_eq!(text(&replies["3"]), "Unknown tool task");
        assert_eq!(
            text(&replies["4"]),
            "Workspace  +2 more\n  Door [Part]  C:/MyGame/src/Door.model.json\n\
             (Pass a deeper path, or a larger depth or limit, to see more.)"
        );
        assert_eq!(
            text(&replies["5"]),
            "Set Anchored on Workspace/Door [Part]\nWritten to files: wrote src/Door.model.json."
        );
        // A synced script changes in its file, never only in Studio, and Studio catches up.
        assert_eq!(text(&replies["6"]), "Edited Main.server.luau; Studio has it (revision 3).");
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "print(1)\r\nprint(3)\r\n");
        // Tool calls run concurrently, so their order varies.
        let mut studio_tools: Vec<String> =
            fake.calls.lock().unwrap().iter().filter(|c| c[0] == "studio").map(|c| c[2]["tool"].to_string()).collect();
        studio_tools.sort();
        assert_eq!(studio_tools, [r#""set""#, r#""source""#, r#""tree""#], "no write: the file changed");
        // A host other than the app keeps nothing per session, so nothing ends there.
        assert!(!fake.ops().contains(&"end".to_string()));
    }
}

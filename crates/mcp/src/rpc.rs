//! MCP over stdio: newline-delimited JSON-RPC 2.0.

use std::any::Any;
use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Mutex, PoisonError};
use std::thread;

use hangar_control::{Action, ClientInfo, Env, HostKind, PlaceInfo, Rule, Side, SyncMode};
use serde_json::{Map, Value, json};

use crate::session::Session;
use crate::tools;

/// Supported MCP versions, newest first; the newest is offered when a client asks for another.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// What every session reads about the Studio tools.
const STUDIO: &str = "Studio tools work on the connected Studio's place. Instances are named by their path from the \
DataModel, Workspace/Map/Door, as tree and search show them (Studio's dotted Workspace.Map.Door works too); \
inspect's values go back into instance set as they are. Every Studio tool and run_luau in Edit mode first waits until \
Studio has your latest file edits. Use tree, search and inspect to look, instance and script to change, run_luau for \
anything else. Batch changes: instance ops, create with children, set and move on paths. playtest run plays, runs your code in the server, stops, and returns the Output in \
one call; studio_output returns only lines since your last read. In Output, a client's lines start with [its \
player's name] and the rest come from the server or Edit; (x5) is one line 5 times in a row. While a playtest you \
started runs, pass context server to work in its server.";

/// For a host that syncs files with Studio.
const SYNCED: &str = "Files and Studio stay in step both ways (Hangar Sync). Edit the project's files: each save \
reaches Studio. tree, search and inspect name the file each synced instance comes from. A change you make in Studio \
(instance, run_luau) to an instance synced from files is written to those files, and the reply names them; script \
edits on a synced script go to its file. Read a file again before you edit it after such a change. Where Studio and \
the files disagree (sync status lists them with their keys), Studio's edits are held until resolved; sync resolve settles them.";

/// For the Hangar app.
const APP: &str = "Hangar runs this Roblox game for the user (places, Studio, Open Cloud, skills) and shows \
them what you do here.
- When you start something, you may name it with task title; at the end, task outcome with a summary.
- lane open gives you your lane of a place: its folder in your working copy, synced into a Studio of its own, \
where the Studio tools work. sync status shows what synced and which files failed to load; check type checks them. \
A lane's Studio opens a local copy of the place, so DataStores and other services that need a published place fail \
in its playtests.
- places open opens a place in a Studio the user sees, when they ask to see it.
- cloud runs Open Cloud actions on the game's experiences, listed below with their rules. While it says waiting, \
call wait with its approval. Hangar holds the keys; never ask for one.
- skill reads a skill by name; read the ones that fit your work. Only the user updates skills, in Hangar.";

/// Reads requests until `input` closes, then ends the session. Tool calls run on their own threads
/// so pings and quick calls stay responsive while one waits on the user or Studio; those still
/// running at the end are waited for. When a call finds a different kind of host than before, the
/// client hears `tools/list_changed`.
pub fn serve(input: impl BufRead, output: impl Write + Send, session: &Session) {
    let output = Mutex::new(output);
    let write = |response: &Value| {
        let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
        // When stdout is gone there is no one left to tell.
        let _ = writeln!(output, "{response}").and_then(|()| output.flush());
    };
    let write = &write;
    let reply = |message: Map<String, Value>| {
        // Never let one bad request end the session.
        let response = panic::catch_unwind(AssertUnwindSafe(|| handle(session, &message))).unwrap_or_else(|panic| {
            let id = message.get("id")?.clone();
            Some(error(id, -32603, &panic_message(&*panic)))
        });
        if let Some(response) = response {
            write(&response);
        }
        if session.take_changed() {
            write(&json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
        }
    };
    let reply = &reply;
    thread::scope(|scope| {
        for line in input.split(b'\n') {
            let Ok(line) = line else { break };
            if line.trim_ascii().is_empty() {
                continue;
            }
            match serde_json::from_slice(&line) {
                Ok(Value::Object(message)) if message.get("method").and_then(Value::as_str) == Some("tools/call") => {
                    scope.spawn(move || reply(message));
                }
                Ok(Value::Object(message)) => reply(message),
                Ok(_) => write(&error(Value::Null, -32600, "Invalid Request")),
                Err(_) => write(&error(Value::Null, -32700, "Parse error")),
            }
        }
    });
    let _ = session.end();
}

/// Response for one JSON-RPC request, or None for notifications.
fn handle(session: &Session, message: &Map<String, Value>) -> Option<Value> {
    let id = message.get("id")?;
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    let no_params = Map::new();
    let params = message.get("params").and_then(Value::as_object).unwrap_or(&no_params);
    let result = match method {
        "initialize" => {
            let client = params.get("clientInfo");
            let text = |key: &str| client.and_then(|client| client.get(key)?.as_str()).unwrap_or_default().to_string();
            session.initialize(ClientInfo { name: text("name"), version: text("version") });
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = PROTOCOL_VERSIONS.into_iter().find(|version| Some(*version) == requested);
            json!({
                "protocolVersion": version.unwrap_or(PROTOCOL_VERSIONS[0]),
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "hangar", "version": env!("CARGO_PKG_VERSION")},
                "instructions": instructions(session),
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools::specs(session.host(), tools::can_check(session)) }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let no_args = Map::new();
            let args = params.get("arguments").and_then(Value::as_object).unwrap_or(&no_args);
            match tools::run(session, name, args) {
                Ok(reply) => json!({"content": content(reply), "isError": false}),
                Err(message) => json!({"content": [{"type": "text", "text": message}], "isError": true}),
            }
        }
        _ => return Some(error(id.clone(), -32601, &format!("Method not found: {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The guide for the session's host, then what it gave at registration: the game and the skills
/// index; or why no host could be reached.
fn instructions(session: &Session) -> String {
    let Some(registered) = session.registered() else {
        let error = session.error().unwrap_or_default();
        return format!(
            "Not connected to Hangar yet: {error} Tools connect once it is.\n\n{APP}\n\n{STUDIO}\n\n{SYNCED}"
        );
    };
    let mut text = match registered.host {
        HostKind::App => format!("{APP}\n\n{STUDIO}{}", synced(&registered.places)),
        HostKind::Sync => format!(
            "hangar-sync serves {} to Studio. Studios connect from the Hangar button in Studio's Plugins tab, with port \
             {}.\n\n{STUDIO}\n\n{SYNCED}",
            registered.workspace,
            session.port()
        ),
        HostKind::Studio => format!(
            "No project syncs here: changes live in Studio's place, so save it in Studio to keep them. Studios \
             connect from the Hangar button in Studio's Plugins tab, with port {}.{}\n\n{STUDIO}",
            session.port(),
            if session.hosting() { " This session hosts that port for the others." } else { "" }
        ),
    };
    if registered.host != HostKind::App {
        return text;
    }
    let places = tools::places(session.cwd(), &registered.places, false);
    let _ = write!(text, "\n\nGame: {}.\n{places}\n{}", registered.workspace, sides(&registered.sides));
    if !registered.skills.is_empty() {
        text.push_str("\nSkills:");
        for skill in &registered.skills {
            let _ = write!(text, "\n- {}: {}", skill.name, skill.summary);
        }
    }
    text
}

/// How the game's places sync, for the ones it has: Hangar Sync both ways, Rojo one way.
fn synced(places: &[PlaceInfo]) -> String {
    let uses = |mode: SyncMode| places.iter().any(|place| place.mode == mode);
    let mut text = String::new();
    if uses(SyncMode::Hangar) {
        let _ = write!(text, "\n\n{SYNCED}");
    }
    if uses(SyncMode::Rojo) {
        text.push_str(
            "\n\nRojo places sync files into Studio one way: a change made in Studio reaches the files only \
            with sync rojo pull.",
        );
    }
    text
}

/// The game's experiences and their rules, as the instructions put them: which ones there are, a
/// line per experience grouping its actions by rule, and, only when the game has both, a nudge to
/// try things on test first. A game without a test experience gets no advice about one.
fn sides(sides: &[Side]) -> String {
    let what = |env| match env {
        Env::Test => "test (a copy for trying changes)",
        Env::Live => "live (what players use)",
    };
    let mut text = match sides {
        [] => return "No experience is linked yet, so cloud has nothing to reach.".into(),
        [only] => format!("Experience: {}, the only one, so cloud uses it.", what(only.env)),
        [first, rest @ ..] => {
            let rest: Vec<_> = rest.iter().map(|side| what(side.env)).collect();
            format!("Experiences: {}, which cloud uses unless you pass env, and {}.", what(first.env), rest.join(", "))
        }
    };
    for side in sides {
        let env = side.env.label().to_lowercase();
        match side.key {
            true => _ = write!(text, "\nOn {env}: {}.", rules(&side.rules)),
            false => {
                _ = write!(
                    text,
                    "\nOn {env}: no key reaches it yet, so cloud fails there until the user adds one in Hangar's Keys."
                )
            }
        }
    }
    if sides.len() > 1 {
        text.push_str("\nTry changes on test first; take them to live once they work there, or when the user asks.");
    }
    text
}

/// One experience's rules, grouped: "read_datastore is allowed; publish and execute_luau ask the
/// user", or "everything asks the user".
fn rules(rules: &[(Action, Rule)]) -> String {
    let groups = [
        (Rule::Allow, "is allowed", "are allowed"),
        (Rule::Ask, "asks the user", "ask the user"),
        (Rule::Deny, "is denied", "are denied"),
    ];
    let mut parts = Vec::new();
    for (rule, one, many) in groups {
        let names: Vec<String> =
            rules.iter().filter(|(_, r)| *r == rule).map(|(action, _)| tool_name(*action)).collect();
        match names.len() {
            0 => {}
            n if n == rules.len() => return format!("everything {one}"),
            1 => parts.push(format!("{} {one}", names[0])),
            _ => parts.push(format!("{} {many}", and_list(&names))),
        }
    }
    parts.join("; ")
}

/// An action as the cloud tool names it: read_datastore, publish.
fn tool_name(action: Action) -> String {
    serde_json::to_value(action).ok().and_then(|name| name.as_str().map(str::to_string)).unwrap_or_default()
}

/// "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => items.concat(),
    }
}

/// A tool's reply as MCP content: its text, then its image when the file can be read.
fn content(reply: tools::Reply) -> Vec<Value> {
    use base64::Engine as _;
    let mut content = vec![json!({"type": "text", "text": reply.text})];
    if let Some(data) = reply.image.and_then(|path| std::fs::read(path).ok()) {
        let data = base64::engine::general_purpose::STANDARD.encode(data);
        content.push(json!({"type": "image", "data": data, "mimeType": "image/png"}));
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
        serve(input.as_bytes(), &mut output, &session);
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
            ],
        );
        // The client's notification and the blank line get no reply.
        assert_eq!(replies.len(), 10);

        let initialized = &replies["1"]["result"];
        assert_eq!(initialized["protocolVersion"], "2025-03-26");
        assert_eq!(initialized["capabilities"]["tools"]["listChanged"], true);
        let instructions = initialized["instructions"].as_str().unwrap();
        assert!(instructions.contains(
            "Game: MyGame.\nPlaces (folder, sync, place IDs):\n- Lobby: places/Lobby, Hangar sync, live 123456\nStart \
             with lane open Lobby.\nExperiences: test (a copy for trying changes), which cloud uses unless you pass env, \
             and live (what players use).\nOn test: everything is allowed.\nOn live: no key reaches it yet, so cloud \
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
        assert_eq!(text(&replies["4"]), r#"On live: "saved""#); // asked, then waited on within the same call
        assert_eq!(text(&replies["5"]), "Use tabs.");
        assert_eq!(replies["6"]["result"]["isError"], true);
        assert_eq!(text(&replies["6"]), "Unknown tool delete_everything");
        assert!(text(&replies["7"]).starts_with("Invalid arguments: missing field `code`"));
        assert_eq!(text(&replies["8"]), "Opening Lobby in Studio. Connect from its Hangar button.");
        assert_eq!(
            text(&replies["9"]),
            "Lane 1 of Lobby: edit files in C:/MyGame-lane-1. Each save syncs into its hidden Studio, where the Studio \
             tools work."
        );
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
        assert_eq!(ops, ["approval", "end", "lane", "open_place", "register", "request", "skill", "task"]);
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
                initialize(),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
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
        let listed = names(&replies["2"]);
        assert!(listed.contains(&"sync") && listed.contains(&"studio_output"));
        assert!(!listed.iter().any(|name| ["task", "lane", "cloud"].contains(name)));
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

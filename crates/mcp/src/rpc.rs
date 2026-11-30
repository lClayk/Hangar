//! MCP over stdio: newline-delimited JSON-RPC 2.0.

use std::any::Any;
use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Mutex, PoisonError};
use std::thread;

use hangar_control::{ClientInfo, EndReason};
use serde_json::{Map, Value, json};

use crate::session::Session;
use crate::tools;

/// Supported MCP versions, newest first; the newest is offered when a client asks for another.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const INSTRUCTIONS: &str = "Hangar runs this Roblox game for the user: its places, Studio, Open Cloud access and \
skills. You work on one task in one lane while the user watches and approves in Hangar.
- First take a task: claim one the user queued (task action=claim), or start your own (task action=start).
- lane open gives you your lane of a place: its folder in your working copy, synced into a Studio of its own, \
where the Studio tools work. Edit the files: Hangar syncs each save to Studio, and run_luau and playtest wait until \
Studio has your latest edits. sync status shows what synced and which files failed to load. check type checks them.
- Sync is two-way unless the user turned it off (sync status: writeback). Edits made in Studio, by the user or by your \
own run_luau, come back as file changes in your lane: read those files again before you edit them. Where Studio and \
the files disagree (sync status: diverged), Studio's edits are held until resolved; sync resolve settles them.
- cloud reaches the game's live or test experience. Its rules may make an action wait for the user; while it \
says waiting, call wait with its approval. Hangar holds the keys; never ask for one.
- skill reads a skill by name. Read the ones that fit your task first. A skill imported from GitHub names its \
source and says when a newer version is there; only the user updates skills, in Hangar.
- end when the task is done or you cannot finish it.";

/// Reads requests until `input` closes, then ends the session. Tool calls run on their own threads
/// so pings and quick calls stay responsive while one waits on the user; those still running at
/// the end are waited for. Once registered, an outside Studio MCP starts on a thread of its own and
/// the client hears `tools/list_changed` when its tools join.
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
                    scope.spawn(move || {
                        reply(message);
                        start_outside(scope, session, write);
                    });
                }
                Ok(Value::Object(message)) => {
                    reply(message);
                    start_outside(scope, session, write);
                }
                Ok(_) => write(&error(Value::Null, -32600, "Invalid Request")),
                Err(_) => write(&error(Value::Null, -32700, "Parse error")),
            }
        }
    });
    let _ = session.end(EndReason::Disconnected, None);
}

/// Starts the session's outside Studio MCP on a thread of `scope` once it is registered, and tells
/// the client when its tools join.
fn start_outside<'scope, 'env: 'scope>(
    scope: &'scope thread::Scope<'scope, 'env>,
    session: &'env Session,
    write: &'env (impl Fn(&Value) + Sync),
) {
    if let Some(mcp) = session.take_outside() {
        scope.spawn(move || {
            if session.start_outside(&mcp) {
                write(&json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
            }
        });
    }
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
        "tools/list" => {
            let mut specs = tools::specs(session.outside_studio());
            specs.extend(session.proxy().iter().flat_map(|proxy| proxy.tools().iter().cloned()));
            json!({ "tools": specs })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let no_args = Map::new();
            let args = params.get("arguments").and_then(Value::as_object).unwrap_or(&no_args);
            call_tool(session, name, args)
        }
        _ => return Some(error(id.clone(), -32601, &format!("Method not found: {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The static guide, then what the host gave at registration: the game, queued tasks and the skills
/// index; or why Hangar could not be reached.
fn instructions(session: &Session) -> String {
    let mut text = INSTRUCTIONS.to_string();
    let Some(registered) = session.registered() else {
        let error = session.error().unwrap_or_default();
        let _ = write!(text, "\n\nNot connected to Hangar yet: {error} Tools connect once it is.");
        return text;
    };
    let _ = write!(text, "\n\nGame: {}.", registered.workspace);
    if !registered.tasks.is_empty() {
        text.push_str("\nQueued tasks:");
        for task in &registered.tasks {
            let _ = write!(text, "\n- {}: {}. {}", task.id.0, task.title, task.goal);
        }
    }
    if !registered.skills.is_empty() {
        text.push_str("\nSkills:");
        for skill in &registered.skills {
            let _ = write!(text, "\n- {}: {}", skill.name, skill.summary);
        }
    }
    if let Some(mcp) = &registered.studio_mcp {
        let prefix = crate::proxy::prefix(&mcp.name);
        let _ = write!(
            text,
            "\nStudio tools come from {}, the game's Studio MCP, named {prefix}<tool>. They join the tool list \
             once it has started.",
            mcp.name
        );
    }
    text
}

/// An MCP tools/call result. Failures become isError results the agent can read. Outside Studio
/// MCP results pass through as that MCP gave them.
fn call_tool(session: &Session, name: &str, args: &tools::Args) -> Value {
    // Hangar's own tools never wait for the outside Studio MCP to start.
    let outside = if tools::own(name) { None } else { session.proxy_for_call() };
    let proxied = outside.and_then(|proxy| Some((proxy.tool(name)?.to_string(), proxy)));
    let result = match proxied {
        Some((tool, proxy)) => session.forward(&proxy, &tool, Value::Object(args.clone())),
        None => tools::run(session, name, args).map(|text| json!({"content": [{"type": "text", "text": text}]})),
    };
    result.unwrap_or_else(|message| json!({"content": [{"type": "text", "text": message}], "isError": true}))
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
    use std::sync::Arc;
    use std::time::Duration;

    use hangar_control::fake::Fake;
    use hangar_control::{ActionReply, ApprovalId, Client, ControlServer, Notifier, StudioMcp};

    use super::*;
    use crate::proxy;

    /// Serves `messages` to a session against `fake`, and returns the replies by id.
    fn exchange(fake: Arc<Fake>, messages: &[Value]) -> HashMap<String, Value> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        let wait = Duration::from_millis(200);
        let server = ControlServer::start_at(fake, Notifier::default(), path.clone(), wait).unwrap();
        let session = Session::new(Client::new(path), "C:/MyGame".into(), proxy::fake);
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

    fn text(response: &Value) -> &str {
        response["result"]["content"][0]["text"].as_str().unwrap()
    }

    #[test]
    fn a_session_registers_calls_tools_through_the_host_and_ends_at_eof() {
        let fake = Arc::new(Fake {
            studio_mcp: Some(StudioMcp { name: "robloxstudio".into(), program: String::new(), args: Vec::new() }),
            request: ActionReply::Pending { approval: ApprovalId(7) },
            decided: Mutex::new(Some(ActionReply::Done { result: json!("saved") })),
            ..Fake::default()
        });
        let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "clientInfo": {"name": "codex", "version": "0.9"}}});
        let write = json!({"action": "write_datastore", "env": "live", "target": "PlayerData/1",
            "params": {"datastore": "PlayerData", "entry": "1", "value": 5}});
        let replies = exchange(
            fake.clone(),
            &[
                initialize,
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                call(3, "task", json!({"action": "claim", "task": 3})),
                call(4, "cloud", write),
                call(5, "robloxstudio_echo", json!({"x": 1})),
                call(6, "skill", json!({"name": "style"})),
                call(7, "delete_everything", json!({})),
                call(8, "run_luau", json!({})),
            ],
        );
        // The client's notification and the blank line get no reply; the outside MCP starting sends one.
        assert_eq!(replies.len(), 10);

        let initialized = &replies["1"]["result"];
        assert_eq!(initialized["protocolVersion"], "2025-03-26");
        assert_eq!(initialized["capabilities"]["tools"]["listChanged"], true);
        let instructions = initialized["instructions"].as_str().unwrap();
        assert!(instructions.contains("Game: MyGame.\nQueued tasks:\n- 3: Fix the shop. Prices show"));
        assert!(instructions.contains("- style: How code is written here"));
        assert!(instructions.contains("named robloxstudio_<tool>"));
        assert!(replies.contains_key("notifications/tools/list_changed"));

        // Listed before or after the outside MCP started; Hangar's Studio tools give way to its tools.
        let names: Vec<&str> =
            replies["2"]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        let expected = ["task", "places", "lane", "sync", "check", "cloud", "wait", "skill", "end"];
        assert_eq!(names[..expected.len()], expected);
        assert!(names[expected.len()..].iter().all(|name| *name == "robloxstudio_echo"));

        assert!(text(&replies["3"]).contains(r#""title":"Fix the shop""#));
        assert_eq!(text(&replies["4"]), r#""saved""#); // asked, then waited on within the same call
        // Parsed, since key order depends on serde_json's preserve_order (on in workspace builds).
        let echoed: Value = serde_json::from_str(text(&replies["5"])).unwrap();
        assert_eq!(echoed, json!({"name": "echo", "arguments": {"x": 1}}));
        assert_eq!(text(&replies["6"]), "Use tabs.");
        assert_eq!(replies["7"]["result"]["isError"], true);
        assert_eq!(text(&replies["7"]), "Unknown tool delete_everything");
        assert!(text(&replies["8"]).starts_with("Invalid arguments: missing field `code`"));
        assert_eq!(replies["null"]["error"]["code"], -32700);

        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(
            calls[0],
            json!(["register", null, {"client": {"name": "codex", "version": "0.9"},
            "cwd": "C:/MyGame", "pid": std::process::id()}])
        );
        assert_eq!(calls.last().unwrap(), &json!(["end", 1, {"reason": "disconnected", "summary": null}]));
        let mut ops = fake.ops();
        ops.sort();
        assert_eq!(ops, ["approval", "claim_task", "end", "proxy_call", "register", "request", "skill"]);
        assert!(calls.contains(&json!(["proxy_call", 1, {"tool": "echo", "arguments": {"x": 1}}])));
    }

    #[test]
    fn an_approval_still_waiting_tells_the_agent_to_call_wait_and_end_happens_once() {
        let fake = Arc::new(Fake { request: ActionReply::Pending { approval: ApprovalId(7) }, ..Fake::default() });
        let publish = json!({"action": "publish", "env": "live", "target": "Lobby", "params": {"place": "Lobby"}});
        let replies = exchange(fake, &[call(1, "cloud", publish)]);
        assert_eq!(text(&replies["1"]), "Waiting for the user to approve. Call wait with approval 7 to keep waiting.");

        // Tool calls run concurrently, so the end call gets a session of its own.
        let fake = Arc::new(Fake::default());
        let replies = exchange(fake.clone(), &[call(1, "end", json!({"outcome": "done", "summary": "Shipped"}))]);
        assert_eq!(text(&replies["1"]), "Session ended.");
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls.last().unwrap(), &json!(["end", 1, {"reason": "done", "summary": "Shipped"}]));
        assert_eq!(fake.ops().iter().filter(|op| *op == "end").count(), 1);
    }
}

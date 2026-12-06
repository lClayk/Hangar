//! Saving a Studio's place through Roblox's own Studio MCP server, which can do what no plugin API
//! can: File > Save without a dialog. Studio ships it as StudioMCP, a stdio MCP server (see
//! create.roblox.com/docs/studio/mcp). The first one running hosts a local socket that every Studio
//! with "Enable Studio as MCP server" on joins, and later ones reach the Studios through it, so
//! Hangar starts its own for one save and ends it after: nothing runs at rest.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::procs;

/// How long a Studio may take to join a StudioMCP that Hangar's call started as the host.
const CONNECT: Duration = Duration::from_secs(15);
/// Between lists while waiting for the Studio to join.
const RETRY: Duration = Duration::from_millis(500);
/// For the handshake and the list.
const ANSWER: Duration = Duration::from_secs(15);
/// A save to Roblox uploads the place.
const SAVE: Duration = Duration::from_secs(90);

const ENABLE: &str = "turn on Roblox's Studio MCP: in Studio, open Assistant, click its ... menu > Manage MCP \
    Servers, and turn on Enable Studio as MCP server. Then save again.";

/// The place a save aims at, as Hangar's bridge reports it: a published place by ID, or a place file
/// by its file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Published(u64),
    File(String),
}

/// Save the one Studio with `place` open, as File > Save does: a new version of a place from Roblox
/// (never published), or the file a place file came from. `label` names the place in the reply;
/// `notes` titles the version. Fails with what to do when StudioMCP is missing, not enabled, or sees
/// several Studios on the place.
pub fn save(place: &Place, label: &str, notes: Option<&str>) -> Result<String, String> {
    let exe = exe().ok_or("This Roblox Studio has no Studio MCP. Update Roblox Studio, then save again.")?;
    let mut client = Client::start(&exe)?;
    let waited = Instant::now() + CONNECT;
    let studio = loop {
        let listed = listed(&client.tool("list_roblox_studios", json!({}), ANSWER)?)?;
        match pick(&listed, place) {
            Picked::One(id) => break id,
            Picked::Several(n) => {
                return Err(format!(
                    "{n} Studios have {label} open, so Hangar can't tell which to save. Close the others, or save \
                     in Studio."
                ));
            }
            Picked::None if Instant::now() < waited => thread::sleep(RETRY),
            Picked::None if listed.is_empty() => {
                return Err(format!("No Studio is connected to Roblox's Studio MCP. To save, {ENABLE}"));
            }
            Picked::None => {
                return Err(format!(
                    "Roblox's Studio MCP lists {} other Studios but not the one with {label} open. If that Studio \
                     was open before Studio MCP was turned on, or is older, restart it; otherwise {ENABLE}",
                    listed.len()
                ));
            }
        }
    };
    let mut args = json!({ "studio_id": studio });
    if let Some(notes) = notes {
        args["notes"] = json!(notes);
    }
    saved(&client.tool("save_place", args, SAVE)?, label)
}

/// StudioMCP from the newest Studio installed where its installer puts it.
fn exe() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let exe = PathBuf::from("/Applications/RobloxStudio.app/Contents/MacOS/StudioMCP");
        return exe.is_file().then_some(exe);
    }
    let roots = ["LOCALAPPDATA", "ProgramFiles(x86)"].into_iter().filter_map(std::env::var_os);
    let versions = roots.filter_map(|root| std::fs::read_dir(Path::new(&root).join("Roblox").join("Versions")).ok());
    let exes = versions.flatten().flatten().map(|version| version.path().join("StudioMCP.exe"));
    let dated = exes.filter_map(|exe| Some((exe.metadata().ok()?.modified().ok()?, exe)));
    dated.max_by_key(|(modified, _)| *modified).map(|(_, exe)| exe)
}

/// A StudioMCP process Hangar started, spoken to over its stdio. Dropping it ends the process.
struct Client {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next: u64,
}

impl Client {
    /// Start StudioMCP and complete the MCP handshake.
    fn start(exe: &Path) -> Result<Client, String> {
        let mut command = Command::new(exe);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        procs::no_window(&mut command);
        let mut child = command.spawn().map_err(|e| format!("Could not start Roblox's Studio MCP: {e}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Could not start Roblox's Studio MCP".into());
        };
        let (send, lines) = mpsc::channel();
        let read = move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        };
        // Made before anything else can fail, so Drop ends the process on every path.
        let mut client = Client { child, stdin, lines, next: 0 };
        let _reader = thread::Builder::new()
            .name("studio-mcp".into())
            .spawn(read)
            .map_err(|e| format!("Could not start Roblox's Studio MCP: {e}"))?;
        let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "Hangar", "version": env!("CARGO_PKG_VERSION") } });
        client.request("initialize", hello, ANSWER)?;
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
        Ok(client)
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let line = format!("{message}\n");
        self.stdin.write_all(line.as_bytes()).and_then(|()| self.stdin.flush()).map_err(|_| EXITED.to_string())
    }

    /// Send a request and wait up to `timeout` for its result.
    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let deadline = Instant::now() + timeout;
        loop {
            let line = match self.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("Roblox's Studio MCP did not answer {method} in {} s.", timeout.as_secs()));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(EXITED.into()),
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            // A request of its own (such as roots/list) is refused, so it never waits on Hangar.
            if message.get("method").is_some() {
                if let Some(theirs) = message.get("id") {
                    let refused = json!({ "jsonrpc": "2.0", "id": theirs,
                        "error": { "code": -32601, "message": "Hangar does not offer this" } });
                    self.send(&refused)?;
                }
                continue;
            }
            if message["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let why = error["message"].as_str().unwrap_or("no reason given");
                return Err(format!("Roblox's Studio MCP refused {method}: {why}"));
            }
            return Ok(message["result"].clone());
        }
    }

    /// Call a tool; its payload (see `payload`).
    fn tool(&mut self, name: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let result = self.request("tools/call", json!({ "name": name, "arguments": args }), timeout)?;
        payload(&result).map_err(|error| format!("Roblox's Studio MCP: {error}"))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const EXITED: &str = "Roblox's Studio MCP exited.";

/// A tool result's payload: its structured content, else its text as JSON, else its text. A result
/// marked as an error is its text.
fn payload(result: &Value) -> Result<Value, String> {
    let texts = result["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str());
    let text = texts.collect::<Vec<_>>().join("\n");
    if result["isError"].as_bool() == Some(true) {
        return Err(text);
    }
    match result.get("structuredContent").filter(|content| !content.is_null()) {
        Some(content) => Ok(content.clone()),
        None => Ok(serde_json::from_str(&text).unwrap_or(Value::String(text))),
    }
}

/// One Studio list_roblox_studios lists.
#[derive(Debug, PartialEq, Eq)]
struct Listed {
    id: String,
    place_id: Option<u64>,
    file: Option<String>,
}

/// The Studios in list_roblox_studios' payload: a list, or an object holding one.
fn listed(payload: &Value) -> Result<Vec<Listed>, String> {
    let list = match payload {
        Value::Array(list) => list,
        Value::Object(fields) => match fields.values().find_map(Value::as_array) {
            Some(list) => list,
            None => return Ok(Vec::new()),
        },
        other => {
            return Err(format!("Roblox's Studio MCP listed Studios in a form Hangar can't read: {}", short(other)));
        }
    };
    let text = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    };
    let studio = |entry: &Value| {
        Some(Listed {
            id: text(&entry["id"])?,
            place_id: text(&entry["placeId"]).and_then(|id| id.parse().ok()),
            file: entry["file"].as_str().map(str::to_string),
        })
    };
    Ok(list.iter().filter_map(studio).collect())
}

#[derive(Debug, PartialEq, Eq)]
enum Picked {
    One(String),
    None,
    Several(usize),
}

/// The listed Studio with `place` open: by place ID, or by the file name of its file (any case, as on
/// Windows).
fn pick(listed: &[Listed], place: &Place) -> Picked {
    let has = |studio: &&Listed| match place {
        Place::Published(id) => studio.place_id == Some(*id),
        Place::File(name) => studio.file.as_deref().is_some_and(|file| file_name(file).eq_ignore_ascii_case(name)),
    };
    let mut found = listed.iter().filter(has);
    match (found.next(), found.count()) {
        (None, _) => Picked::None,
        (Some(studio), 0) => Picked::One(studio.id.clone()),
        (Some(_), more) => Picked::Several(more + 1),
    }
}

/// A path's file name, after its last / or \.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// What save_place's reply says, for the agent; a save that did not happen is an error.
fn saved(reply: &Value, label: &str) -> Result<String, String> {
    let message = reply["message"].as_str().unwrap_or("no reason given");
    let version = match &reply["version"] {
        Value::Number(version) => Some(version.to_string()),
        Value::String(version) => Some(version.clone()),
        _ => None,
    };
    let mut said = match reply["status"].as_str() {
        Some("Saved") => match (reply["filePath"].as_str(), version) {
            (Some(file), _) => format!("Saved {label} to {file}."),
            (None, Some(version)) => {
                format!("Saved {label} to Roblox as version {version}. Players see it once someone publishes it.")
            }
            (None, None) => format!("Saved {label}."),
        },
        Some("NotNeeded") => format!("{label} had no unsaved changes, so nothing was written."),
        Some("NeedsUserAction") => {
            return Err(format!(
                "Studio can only save {label} through a dialog: {message} Ask the user to save it once in Studio; \
                 later saves work."
            ));
        }
        Some("Busy") => {
            return Err(format!(
                "Studio is busy with a playtest, save or publish: {message} Stop the playtest (playtest \
                 action=stop) or wait, then save again."
            ));
        }
        Some("Failed") => return Err(format!("Saving {label} failed: {message}")),
        _ => {
            return Err(format!("Roblox's Studio MCP answered the save in a form Hangar can't read: {}", short(reply)));
        }
    };
    if reply["notesSaved"].as_bool() == Some(false) {
        let why = reply["notesError"].as_str().unwrap_or("no reason given");
        said = format!("{said} Its version title was not saved: {why}");
    }
    Ok(said)
}

/// A reply for an error message, cut short.
fn short(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_one_studio_on_the_place() {
        let payload = json!({ "studios": [
            { "id": "a", "name": "Lobby (123456)", "placeId": 123456, "persistedToCloud": true },
            { "id": "b", "name": "Copy.rbxl", "file": "C:\\Places\\Copy.rbxl" },
            { "id": 7, "name": "Shop", "placeId": "654321" },
        ] });
        let studios = listed(&payload).unwrap();
        assert_eq!(pick(&studios, &Place::Published(123456)), Picked::One("a".into()));
        assert_eq!(pick(&studios, &Place::Published(654321)), Picked::One("7".into()), "ids and place IDs as text");
        let file = Place::File("copy.RBXL".into());
        assert_eq!(pick(&studios, &file), Picked::One("b".into()), "by file name, any case");
        assert_eq!(pick(&studios, &Place::Published(1)), Picked::None);
        // Two Studios on one place: Hangar can't tell which is the one its bridge runs in.
        let twice = listed(&json!([{ "id": "a", "placeId": 5 }, { "id": "b", "placeId": 5 }])).unwrap();
        assert_eq!(pick(&twice, &Place::Published(5)), Picked::Several(2));
    }

    #[test]
    fn a_save_that_did_not_happen_is_an_error() {
        let roblox = json!({ "status": "Saved", "version": 42, "notesSaved": false, "notesError": "moderated" });
        let said = saved(&roblox, "Lobby").unwrap();
        assert!(said.starts_with("Saved Lobby to Roblox as version 42.") && said.ends_with("moderated"), "{said}");
        let file = json!({ "status": "Saved", "filePath": "C:\\Places\\Copy.rbxl" });
        assert_eq!(saved(&file, "Copy.rbxl").unwrap(), "Saved Copy.rbxl to C:\\Places\\Copy.rbxl.");
        for status in ["NeedsUserAction", "Busy", "Failed", "Unheard"] {
            assert!(saved(&json!({ "status": status, "message": "why" }), "Lobby").is_err(), "{status}");
        }
        // A tool error's text comes back as the error, structured content as the payload.
        let error = json!({ "isError": true, "content": [{ "type": "text", "text": "not connected" }] });
        assert_eq!(payload(&error), Err("not connected".into()));
        let text = json!({ "content": [{ "type": "text", "text": "{\"status\":\"NotNeeded\"}" }] });
        assert_eq!(payload(&text).unwrap()["status"], "NotNeeded");
    }
}

//! Saving a Studio's place through Roblox's own Studio MCP server, which can do what no plugin API
//! can: File > Save without a dialog. Studio ships it as StudioMCP, a stdio MCP server (see
//! create.roblox.com/docs/studio/mcp). The first one running hosts a local socket that every Studio
//! with "Enable Studio as MCP server" on joins, and later ones reach the Studios through it, so
//! Hangar starts its own for one save and ends it after: nothing runs at rest. When another client's
//! StudioMCP already hosts, Hangar's relays through it; when Hangar's hosted, the others bind the
//! socket again once it ends and their Studios rejoin (StudioMCP's own reconnect). Hangar only ends
//! the process it started. The host is a WebSocket server on a loopback TCP port, which is how
//! Hangar tells which Studio processes it lists (see `joined`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, TryLockError};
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
/// The longest `save` takes.
pub const LONGEST: Duration = Duration::from_secs(CONNECT.as_secs() + ANSWER.as_secs() + SAVE.as_secs());

const ENABLE: &str = "turn on Roblox's Studio MCP: in Studio, open Assistant, click its ... menu > Manage MCP \
    Servers, and turn on Enable Studio as MCP server. Then save again.";

/// The place a save aims at, as Hangar's bridge reports it, in Edit mode: a place from Roblox by its
/// place ID and universe ID (0 when unknown), or a place file by its file name (an unsaved place
/// has no file, and is named as Studio names it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Published { place: u64, universe: u64 },
    File(String),
}

/// The Studio a save is for, by its process, and the processes Hangar's bridges report from: every
/// Studio in Edit mode (`this` among them) and every playtest's. Roblox's list names no process, so
/// `save` checks the Studios joined to StudioMCP against these (see `vouch`).
pub struct Studios<'a> {
    pub this: u32,
    pub bridged: &'a [u32],
}

/// Save the one Studio with `place` open, as File > Save does: a new version of a place from Roblox
/// (never published), or the file a place file came from. `label` names the place in the reply;
/// `notes` titles the version. Fails with what to do when StudioMCP is missing, not enabled, lists
/// several Studios on the place (naming them to close), is joined by a Studio without Hangar's
/// bridge, or the place was never saved. The caller makes sure `studios.this` is the only Studio
/// with the place among Hangar's bridges.
pub fn save(place: &Place, label: &str, notes: Option<&str>, studios: &Studios) -> Result<String, String> {
    // One at a time: a second StudioMCP of Hangar's would relay through the first, which ends with
    // its own save. A second is refused at once: queued, it could outlive the call that asked.
    static SAVING: Mutex<()> = Mutex::new(());
    let _saving = match SAVING.try_lock() {
        Ok(saving) => saving,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return Err("Another save is running. Save again once it ends.".into()),
    };
    let exe = exe().ok_or("This Roblox Studio has no Studio MCP. Update Roblox Studio, then save again.")?;
    let mut client = Client::start(&exe)?;
    let waited = Instant::now() + CONNECT;
    let studio = loop {
        let listed = listed(&client.tool("list_roblox_studios", json!({}), ANSWER)?)?;
        match pick(&listed, place) {
            Picked::One(id) => match vouch(&joined()?, studios) {
                Joined::Ours => break id,
                Joined::Strangers(pids) => {
                    let named: Vec<String> = pids.iter().map(|pid| stranger(*pid)).collect();
                    return Err(format!(
                        "Roblox's Studio MCP is joined by Studios without a connected Hangar bridge ({}), so \
                         Hangar can't tell whether the {label} it lists is this Studio or a copy in one of those. \
                         In each, click Hangar in Studio's Plugins tab and Connect, or close it, then save again; \
                         or save in Studio.",
                        named.join("; ")
                    ));
                }
                Joined::Missing if Instant::now() < waited => thread::sleep(RETRY),
                Joined::Missing => {
                    return Err(format!(
                        "Roblox's Studio MCP lists a Studio with {label} open, but this Studio has not joined it, \
                         so Hangar can't be sure that is this one. If this Studio was open before Studio MCP was \
                         turned on, or is older, restart it; otherwise {ENABLE}"
                    ));
                }
            },
            Picked::Several(open) => {
                return Err(format!(
                    "Roblox's Studio MCP lists {} Studios with {label} open ({}), so Hangar can't tell which to \
                     save. Close all but the one to save, or save in Studio.",
                    open.len(),
                    open.join(", ")
                ));
            }
            Picked::Unsaved => {
                return Err(format!(
                    "{label} was never saved, so Studio can only save it through a dialog. Ask the user to save it \
                     once in Studio with File > Save to File; later saves work."
                ));
            }
            Picked::None if Instant::now() < waited => thread::sleep(RETRY),
            Picked::None if listed.is_empty() => {
                return Err(format!("No Studio is connected to Roblox's Studio MCP. To save, {ENABLE}"));
            }
            Picked::None => {
                let names: Vec<&str> = listed.iter().map(|studio| studio.name.as_str()).collect();
                return Err(format!(
                    "Roblox's Studio MCP lists other Studios ({}) but not the one with {label} open in Edit mode. \
                     If that Studio was open before Studio MCP was turned on, or is older, restart it; otherwise \
                     {ENABLE}",
                    names.join(", ")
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

/// How the Studios joined to StudioMCP stand against Hangar's bridges (see `vouch`).
#[derive(Debug, PartialEq, Eq)]
enum Joined {
    /// `this` joined, and every joined Studio is one Hangar's bridges report from.
    Ours,
    /// `this` has not joined (yet).
    Missing,
    /// These joined Studio processes run no Hangar bridge Hangar knows the process of.
    Strangers(Vec<u32>),
}

/// Whether a single Edit-mode match in Roblox's list (see `pick`) can only be `studios.this`.
/// Roblox's list names no process, but every Studio it lists has joined StudioMCP, so when each
/// joined process is one Hangar's bridges report from, the list holds no Studio Hangar can't see.
/// Among those, the caller made sure only `this` has the place in Edit mode (a playtest's lists in
/// Play mode), so the one match is `this`. A Studio without Hangar's bridge could hold a copy of
/// the place that both lists name alike, so any such Studio refuses the save.
fn vouch(joined: &[u32], studios: &Studios) -> Joined {
    let strangers: Vec<u32> = joined.iter().copied().filter(|pid| !studios.bridged.contains(pid)).collect();
    match strangers[..] {
        [] if joined.contains(&studios.this) => Joined::Ours,
        [] => Joined::Missing,
        _ => Joined::Strangers(strangers),
    }
}

/// A Studio process Hangar's bridge is not connected in, as a refused save names it: the place its
/// window shows, and its process ID.
fn stranger(pid: u32) -> String {
    match crate::studio_process::window_place(pid) {
        Some(place) => format!("{place}, process {pid}"),
        None => format!("process {pid}"),
    }
}

/// The Studio processes joined to the StudioMCP that hosts: each Studio holds a WebSocket to the
/// loopback port it listens on, so the TCP table names them. Read after the list: a Studio that
/// left in between leaves an id that no longer saves, and one that joined in between can only
/// refuse the save.
fn joined() -> Result<Vec<u32>, String> {
    let unread = |e: std::io::Error| format!("Hangar could not read which Studios joined Roblox's Studio MCP: {e}");
    let hosts = |pid: &u32| procs::process_name(*pid).is_some_and(|name| name.to_lowercase().starts_with("studiomcp"));
    let listening = procs::listeners().map_err(unread)?;
    let ports: Vec<u16> = listening.into_iter().filter(|(_, pid)| hosts(pid)).map(|(port, _)| port).collect();
    let mut studios: Vec<u32> = procs::clients_of(&ports).map_err(unread)?;
    studios.retain(|pid| procs::is_studio(*pid));
    studios.sort_unstable();
    studios.dedup();
    Ok(studios)
}

/// StudioMCP from the newest Studio installed where its installer puts it.
pub fn exe() -> Option<PathBuf> {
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

/// A tool result's payload: its structured content, else its text as JSON, else its text. Studio may
/// put a sentence before the JSON ("Saved: Saved to the local place file." on a line of its own), so
/// the text from its first line that opens an object or a list counts too. A result marked as an
/// error is its text.
fn payload(result: &Value) -> Result<Value, String> {
    let texts = result["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str());
    let text = texts.collect::<Vec<_>>().join("\n");
    if result["isError"].as_bool() == Some(true) {
        return Err(text);
    }
    match result.get("structuredContent").filter(|content| !content.is_null()) {
        Some(content) => Ok(content.clone()),
        None => {
            let starts = text.lines().position(|line| line.trim_start().starts_with(['{', '[']));
            let json = starts.map(|at| text.lines().skip(at).collect::<Vec<_>>().join("\n"));
            Ok(json.and_then(|json| serde_json::from_str(&json).ok()).unwrap_or(Value::String(text)))
        }
    }
}

/// One Studio list_roblox_studios lists. Its fields, from Studio's tool description: `id` and `name`
/// always, `mode` (Edit or Play) and `state` with Studio's state, and `persistedToCloud`, `placeId`,
/// `universeId` or `file` (a path) with how the place is saved.
#[derive(Debug, PartialEq, Eq)]
struct Listed {
    id: String,
    name: String,
    mode: Option<String>,
    cloud: Option<bool>,
    place_id: Option<u64>,
    universe_id: Option<u64>,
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
    let nonzero = |value: &Value| text(value).and_then(|id| id.parse::<u64>().ok()).filter(|id| *id != 0);
    let studio = |entry: &Value| {
        Some(Listed {
            id: text(&entry["id"])?,
            name: entry["name"].as_str().unwrap_or_default().to_string(),
            mode: entry["mode"].as_str().map(str::to_string),
            cloud: entry["persistedToCloud"].as_bool(),
            place_id: nonzero(&entry["placeId"]),
            universe_id: nonzero(&entry["universeId"]),
            file: entry["file"].as_str().map(str::to_string),
        })
    };
    Ok(list.iter().filter_map(studio).collect())
}

#[derive(Debug, PartialEq, Eq)]
enum Picked {
    One(String),
    None,
    /// Each match, by its file or name, and its mode when not Edit.
    Several(Vec<String>),
    /// No Studio has the place file, but one with an unsaved place of that name is listed.
    Unsaved,
}

/// The listed Studio with `place` open, matched only by what identifies it in both the bridge's
/// report and the list: a place from Roblox by its place ID and universe ID, saved to Roblox and
/// not to a file, or a place file by its `file`'s name (any case, as on Windows). Roblox lists a
/// local place without a place ID by name alone, so an entry with no `file` and no place ID whose
/// name is the place file's name counts as that file too. The list holds no path or process Hangar
/// knows, so every match counts, in any mode, and only a single one in Edit mode can be the
/// bridge's Studio (`save` refuses a playtest's Studio before this, so one in Play mode is another).
/// Matching alone can't tell a copy Hangar's bridge doesn't see from the bridge's Studio, which
/// `vouch` rules out.
fn pick(listed: &[Listed], place: &Place) -> Picked {
    let editing = |studio: &Listed| studio.mode.as_deref().is_none_or(|mode| mode.eq_ignore_ascii_case("edit"));
    let has = |studio: &&Listed| match place {
        Place::Published { place, universe } => {
            studio.place_id == Some(*place)
                && studio.file.is_none()
                && studio.cloud != Some(false)
                && *universe != 0
                && studio.universe_id == Some(*universe)
        }
        Place::File(name) => {
            studio.place_id.is_none()
                && match studio.file.as_deref() {
                    Some(file) => file_name(file).eq_ignore_ascii_case(name),
                    None => saved_file(name) && studio.cloud != Some(true) && studio.name.eq_ignore_ascii_case(name),
                }
        }
    };
    let found: Vec<&Listed> = listed.iter().filter(has).collect();
    // An unsaved place: no file, no place ID, not on Roblox, and named as the bridge names it, which
    // a saved place file's name is not (it ends in its extension).
    let unsaved = |studio: &&Listed| match place {
        Place::File(name) => {
            !saved_file(name)
                && studio.file.is_none()
                && studio.place_id.is_none()
                && studio.cloud != Some(true)
                && studio.name.eq_ignore_ascii_case(name)
        }
        Place::Published { .. } => false,
    };
    let shown = |studio: &Listed| {
        let what = studio.file.clone().unwrap_or_else(|| studio.name.clone());
        match studio.mode.as_deref().filter(|_| !editing(studio)) {
            Some(mode) => format!("{what} in {mode} mode"),
            None => what,
        }
    };
    match found[..] {
        [one] if editing(one) => Picked::One(one.id.clone()),
        [_] => Picked::None,
        [] if listed.iter().any(|studio| editing(studio) && unsaved(&studio)) => Picked::Unsaved,
        [] => Picked::None,
        _ => Picked::Several(found.iter().copied().map(shown).collect()),
    }
}

/// A path's file name, after its last / or \.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The extensions of the place files Studio saves.
const PLACE_FILES: [&str; 2] = [".rbxl", ".rbxlx"];

/// A place file's name without its extension, in any case.
fn stem(name: &str) -> &str {
    let cut = |ext: &'static str| {
        let at = name.len().checked_sub(ext.len())?;
        name.get(at..).filter(|end| end.eq_ignore_ascii_case(ext)).map(|_| &name[..at])
    };
    PLACE_FILES.into_iter().find_map(cut).unwrap_or(name)
}

/// Whether the bridge's name for a place is a saved place file's: Studio names it after its file.
fn saved_file(name: &str) -> bool {
    stem(name).len() < name.len()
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
            { "id": "a", "name": "Lobby (123456)", "placeId": 123456, "universeId": 9, "persistedToCloud": true },
            { "id": "b", "name": "Copy.rbxl", "file": "C:\\Places\\Copy.rbxl" },
            { "id": 7, "name": "Shop", "placeId": "654321", "universeId": "9" },
            { "id": "c", "name": "Arena", "placeId": 111111 },
        ] });
        let studios = listed(&payload).unwrap();
        let published = |place| Place::Published { place, universe: 9 };
        assert_eq!(pick(&studios, &published(123456)), Picked::One("a".into()));
        assert_eq!(pick(&studios, &published(654321)), Picked::One("7".into()), "ids and place IDs as text");
        let file = Place::File("copy.RBXL".into());
        assert_eq!(pick(&studios, &file), Picked::One("b".into()), "by file name, any case");
        assert_eq!(pick(&studios, &published(1)), Picked::None);
        // A place ID alone is not enough: the universe must be known on both sides and match.
        assert_eq!(pick(&studios, &published(111111)), Picked::None);
        assert_eq!(pick(&studios, &Place::Published { place: 123456, universe: 0 }), Picked::None);
        // Two Studios on one place, even one in a playtest: Hangar can't tell which its bridge runs in.
        let twice = json!([
            { "id": "a", "name": "Lobby", "placeId": 5, "universeId": 9 },
            { "id": "b", "name": "Lobby", "mode": "Play", "placeId": 5, "universeId": 9 },
        ]);
        let several = Picked::Several(vec!["Lobby".into(), "Lobby in Play mode".into()]);
        assert_eq!(pick(&listed(&twice).unwrap(), &published(5)), several);
    }

    #[test]
    fn another_studio_on_the_same_place_is_never_picked() {
        let payload = json!([
            { "id": "play", "name": "Lobby", "mode": "Play", "placeId": 5, "universeId": 9, "persistedToCloud": true },
            { "id": "copy", "name": "Lobby.rbxl", "mode": "Edit", "placeId": 5, "file": "C:\\Old\\Lobby.rbxl" },
            { "id": "other", "name": "Lobby", "mode": "Edit", "placeId": 5, "universeId": 8 },
            { "id": "new", "name": "Place1", "mode": "Edit", "persistedToCloud": false },
        ]);
        let studios = listed(&payload).unwrap();
        // A playtest, a local file and another universe are not the published place in Edit mode.
        assert_eq!(pick(&studios, &Place::Published { place: 5, universe: 9 }), Picked::None);
        assert_eq!(pick(&studios, &Place::Published { place: 5, universe: 8 }), Picked::One("other".into()));
        // A place never saved is told at once, not waited for as a file.
        assert_eq!(pick(&studios, &Place::File("Place1".into())), Picked::Unsaved);
        assert_eq!(pick(&studios, &Place::File("Place2".into())), Picked::None);
    }

    #[test]
    fn a_place_file_is_matched_by_its_file_or_a_single_name() {
        let payload = json!([
            { "id": "shop", "name": "Shop.rbxl", "mode": "Edit" },
            { "id": "arena", "name": "Arena", "mode": "Edit" },
            { "id": "lobby", "name": "Lobby", "mode": "Edit", "placeId": 123456, "persistedToCloud": true },
        ]);
        let studios = listed(&payload).unwrap();
        // Listed by name alone, as Roblox lists a local place: the one entry of that file name.
        assert_eq!(pick(&studios, &Place::File("shop.RBXL".into())), Picked::One("shop".into()));
        // Its stem could be another place's, so it is never the file.
        assert_eq!(pick(&studios, &Place::File("Arena.rbxlx".into())), Picked::None);
        // A place from Roblox is not a file of its name, and a name without an extension is no file.
        assert_eq!(pick(&studios, &Place::File("Lobby.rbxl".into())), Picked::None);
        assert_eq!(pick(&studios, &Place::File("Arena".into())), Picked::Unsaved);
        // Two files of one name in different folders: Hangar can't tell which, and names both.
        let twice = json!([
            { "id": "a", "name": "Arena.rbxlx", "file": "C:/Games/Arena.rbxlx" },
            { "id": "b", "name": "Arena.rbxlx", "file": "D:/Games/Arena.rbxlx" },
        ]);
        let several = Picked::Several(vec!["C:/Games/Arena.rbxlx".into(), "D:/Games/Arena.rbxlx".into()]);
        assert_eq!(pick(&listed(&twice).unwrap(), &Place::File("Arena.rbxlx".into())), several);
        // A name alone beside a file of that name, or a second name alone: either could be the one.
        let mixed = json!([
            { "id": "a", "name": "Arena.rbxlx", "file": "C:/Games/Arena.rbxlx" },
            { "id": "b", "name": "Arena.rbxlx" },
        ]);
        let several = Picked::Several(vec!["C:/Games/Arena.rbxlx".into(), "Arena.rbxlx".into()]);
        assert_eq!(pick(&listed(&mixed).unwrap(), &Place::File("Arena.rbxlx".into())), several);
    }

    #[test]
    fn a_match_counts_only_when_every_joined_studio_runs_a_bridge() {
        // This Studio is process 10; 20 is another with Hangar's bridge, 21 a playtest of it.
        let studios = Studios { this: 10, bridged: &[10, 20, 21] };
        assert_eq!(vouch(&[10, 20, 21], &studios), Joined::Ours);
        assert_eq!(vouch(&[10], &studios), Joined::Ours);
        // Two copies of Lobby.rbxl: this one reports to Hangar but never joined Studio MCP, and 30,
        // without Hangar's bridge, is the one Roblox lists. Its match must not be saved.
        assert_eq!(vouch(&[30], &studios), Joined::Strangers(vec![30]));
        assert_eq!(vouch(&[10, 30, 31], &studios), Joined::Strangers(vec![30, 31]));
        // Only Studios Hangar sees joined, but not this one (yet): wait for it, then refuse.
        assert_eq!(vouch(&[20], &studios), Joined::Missing);
        assert_eq!(vouch(&[], &studios), Joined::Missing);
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
        // Studio's newer replies say it in words first.
        let said = "Saved: Saved to the local place file.\n{\"message\":\"Saved to the local place file.\",\
                    \"status\":\"Saved\",\"filePath\":\"C:/Places/Copy.rbxlx\",\"location\":\"LocalFile\"}";
        let reply = payload(&json!({ "content": [{ "type": "text", "text": said }] })).unwrap();
        assert_eq!(saved(&reply, "Copy.rbxlx").unwrap(), "Saved Copy.rbxlx to C:/Places/Copy.rbxlx.");
        let words = json!({ "content": [{ "type": "text", "text": "Nothing to say" }] });
        assert_eq!(payload(&words), Ok(Value::String("Nothing to say".into())));
    }
}

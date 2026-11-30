//! Hangar MCP's tools: which ones a session lists for its host (no tool the host cannot serve), and
//! how each runs. App and sync tools are one control call each, their arguments parsed straight
//! into the call's protocol type, so schema property names match its fields. Studio tools are in
//! `studio`.

use std::fmt::Write as _;
use std::path::PathBuf;

use hangar_control::{
    ActionReply, ActionRequest, Call, ClaimTask, EndReason, GetSkill, HostKind, LaneCall, ListPlaces, ListSkills,
    ListTasks, LuauContext, Playtest, PlaytestStatus, ReadOutput, Render, RunLuau, StartTask, StudioTool, SyncCall,
    SyncMode, SyncReply, SyncState, WaitApproval,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::check;
use crate::session::Session;
use crate::studio;

/// A tool's arguments, as the agent sent them.
pub type Args = Map<String, Value>;

/// Which hosts list a tool.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Offered {
    /// Every host: Studio and sync tools (sync offers what the host serves, see `sync_actions`).
    All,
    /// The app alone: tasks, lanes, Open Cloud, skills.
    App,
}

impl Offered {
    fn by(self, host: HostKind) -> bool {
        match self {
            Offered::All => true,
            Offered::App => host == HostKind::App,
        }
    }
}

const CONTEXT: &str = "edit (default), or server: the server of a playtest you started";

/// Every tool with who offers it, in the order agents see them.
fn all() -> Vec<(Offered, Value)> {
    let context = json!({"type": "string", "enum": ["edit", "server"], "description": CONTEXT});
    vec![
        (
            Offered::App,
            json!({
                "name": "task",
                "description": "Your task. list: tasks the user queued. claim: take one. start: begin your own. \
                    The reply names the skills for its role.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["list", "claim", "start"]},
                    "task": {"type": "integer", "description": "For claim: the task id"},
                    "title": {"type": "string", "description": "For start: a few words"},
                    "goal": {"type": "string", "description": "For start: what done looks like"},
                    "place": {"type": "string", "description": "For start: the place it is about"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "places",
                "description": "The game's places: their live and test place IDs, project folder, sync mode and \
                    state, and lanes in use.",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "lane",
                "description": "Your lane of a place: the place's folder in your own working copy, synced into a \
                    Studio of its own in the place's sync mode. open gives you the folder; edit files there. close closes \
                    its Studio and stops its sync.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["open", "close"]},
                    "place": {"type": "string", "description": "For open: place name"},
                    "hidden": {"type": "boolean", "description": "For open: Studio without a window. Omit for the \
                        user's setting."}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "run_luau",
                "description": "Run Luau in Studio with plugin permissions; get what it returns and prints. In Edit \
                    mode it first waits until Studio has your latest file edits. Edits it makes to instances synced from \
                    files are written to those files, and the reply names them.",
                "inputSchema": {"type": "object", "required": ["code"], "additionalProperties": false, "properties": {
                    "code": {"type": "string"},
                    "context": context}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "tree",
                "description": "The place's instances as a tree: name, class, and the file each synced one comes \
                    from. Without path: the main services.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "path": {"type": "string", "description": "Where to start, Workspace/Map"},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Levels below path; 2 \
                        when omitted"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Instances shown; 200 \
                        when omitted"},
                    "context": context}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "search",
                "description": "Find instances by name (part of it, any case), class (IsA) or script source (exact \
                    text; the reply shows matching lines). Searches the main services, or under a path.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "name": {"type": "string"},
                    "class": {"type": "string", "description": "BasePart finds every part"},
                    "source": {"type": "string", "description": "Text in a script's source"},
                    "under": {"type": "string", "description": "Search below this path"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "50 when omitted"},
                    "context": context}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "inspect",
                "description": "One instance: its properties (what Studio's Properties window shows, or those named), \
                    attributes, tags, children and file. Values come in the form instance set takes back.",
                "inputSchema": {"type": "object", "required": ["path"], "additionalProperties": false, "properties": {
                    "path": {"type": "string"},
                    "properties": {"type": "array", "items": {"type": "string"}},
                    "context": context}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "instance",
                "description": "Change instances in Studio, one undo step per call. set: properties ({\"Anchored\": \
                    true, \"Color\": \"#FF8800\", \"Size\": [4, 1, 2], \"Material\": \"Neon\"}, refs as paths), \
                    attributes (null removes one) and tags (the whole list). create: class under parent, with name, \
                    properties, source. delete: path or paths. clone: path into parent (its own when omitted). move: \
                    path into parent. insert: a Creator Store asset Studio can load, under parent (Workspace when \
                    omitted). Changes to instances synced from files are written to those files; where two-way sync \
                    is off they are refused.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["set", "create", "delete", "clone", "move", "insert"]},
                    "path": {"type": "string"},
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "For delete"},
                    "parent": {"type": "string"},
                    "class": {"type": "string", "description": "For create"},
                    "name": {"type": "string", "description": "For create and clone"},
                    "properties": {"type": "object"},
                    "attributes": {"type": "object"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "source": {"type": "string", "description": "For create: a script's source"},
                    "asset": {"type": "integer", "description": "For insert: the asset id"},
                    "context": context}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "script",
                "description": "Read or change a script. read: numbered lines (from and to for part of it). write: \
                    replace the whole source. replace: old text with new (old must match once, or pass all). lines: \
                    replace lines start to end with text (end = start - 1 inserts, text \"\" deletes). A script synced \
                    from a file is changed in that file, which syncs to Studio; the reply says which.",
                "inputSchema": {"type": "object", "required": ["action", "path"], "additionalProperties": false,
                    "properties": {
                        "action": {"type": "string", "enum": ["read", "write", "replace", "lines"]},
                        "path": {"type": "string", "description": "The script, ServerScriptService/Main"},
                        "from": {"type": "integer", "minimum": 1},
                        "to": {"type": "integer", "minimum": 1},
                        "source": {"type": "string", "description": "For write"},
                        "old": {"type": "string"},
                        "new": {"type": "string"},
                        "all": {"type": "boolean"},
                        "start": {"type": "integer", "minimum": 1},
                        "end": {"type": "integer", "minimum": 0, "description": "start when omitted"},
                        "text": {"type": "string"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "selection",
                "description": "What is selected in Studio, with the file behind each synced instance. set: select \
                    paths, or what a file of the synced project makes (file, from your working directory).",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["get", "set"], "default": "get"},
                    "paths": {"type": "array", "items": {"type": "string"}},
                    "file": {"type": "string"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "render",
                "description": "A PNG of Studio's viewport in Edit mode: framed on the part or model at instance, or \
                    what the camera sees. Returns its path; read the file to look at it.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "instance": {"type": "string", "description": "Its path, Workspace/Map/Door. Omit for the \
                        camera's view"},
                    "width": {"type": "integer", "minimum": 16, "maximum": 1600, "description": "Pixels; 768 when \
                        omitted"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "playtest",
                "description": "Start or stop a playtest. players 1 is a solo playtest; 2 to 8 start a local server \
                    and that many clients. Their Output shows in studio_output, client lines marked with the player's \
                    name. While one runs, tools take context server to work in its server.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["start", "stop"]},
                    "players": {"type": "integer", "minimum": 1, "maximum": 8, "default": 1}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "studio_output",
                "description": "Studio's Output (Edit, a playtest's server and clients), oldest first, each line \
                    after its number. Pass after (the last number you saw) for new lines only.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "after": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "sync",
                "description": "Hangar Sync between your files and Studio, both ways. status: each target with its \
                    folder, mode, revision, the revision each Studio applied, files that failed to load, its latest \
                    log, whether two-way sync is on (writeback, set by the user), divergences (diverged: where Studio \
                    and the files disagree) and the journal folder; plus the open Studios import can read. resolve: \
                    settle divergences, keep files (Studio gets the files) or studio (the files get Studio's version); \
                    keys from status, none for all. build: write a place file (.rbxl) of the project to path. import: \
                    make a project in path (an empty folder) from the place open in a Studio listed by status.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["status", "resolve", "build", "import"]},
                    "path": {"type": "string", "description": "For build: the .rbxl to write. For import: the new \
                        project's folder. Relative to your working directory"},
                    "place": {"type": "string", "description": "For build in Hangar: the place. Omit for your lane's"},
                    "keys": {"type": "array", "items": {"type": "string"},
                        "description": "For resolve: divergence keys from status; omit for all"},
                    "keep": {"type": "string", "enum": ["files", "studio"], "description": "For resolve"},
                    "studio": {"type": "integer", "description": "For import: the Studio's bridge id from status"},
                    "name": {"type": "string", "description": "For import: the project's name. Omit for the folder's"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "check",
                "description": "Type check the project with luau-lsp (the game's own, through Rokit) and its \
                    sourcemap, with Roblox's API types. Returns diagnostics as file:line:column kind: message.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "files": {"type": "array", "items": {"type": "string"},
                        "description": "Files to check, relative to the project folder. Omit for all of it"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "cloud",
                "description": "An Open Cloud action on the game's live or test experience. The game's rules allow, \
                    deny, or ask the user, so this may wait. params by action: \
                    read_datastore {datastore?, entry?, scope?, prefix?, page_token?} (no datastore lists the stores, \
                    no entry lists a store's entries); write_datastore {datastore, entry, value, scope?, users?, \
                    attributes?}; publish {place, version?: saved|published}; execute_luau {place, code, version?, \
                    timeout_secs?}; upload_asset {file, name, type: image|decal|audio|model|mesh|animation|video, \
                    description?, group? (else the key's own user)}; edit_product {product, name?, description?, price?, for_sale?}.",
                "inputSchema": {"type": "object", "required": ["action", "env", "params"],
                    "additionalProperties": false,
                    "properties": {
                        "action": {"type": "string", "enum":
                            ["read_datastore", "write_datastore", "publish", "execute_luau", "upload_asset", "edit_product"]},
                        "env": {"type": "string", "enum": ["live", "test"]},
                        "target": {"type": "string", "description": "Optional note on what it touches. The user's \
                            approval shows what params touch, not this"},
                        "params": {"type": "object"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "wait",
                "description": "Keep waiting for an approval cloud reported as waiting.",
                "inputSchema": {"type": "object", "required": ["approval"], "additionalProperties": false,
                    "properties": {"approval": {"type": "integer"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "skill",
                "description": "Read a skill by name. Without name: the skills for your task.",
                "inputSchema": {"type": "object", "additionalProperties": false,
                    "properties": {"name": {"type": "string"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "end",
                "description": "End your session when the task is done or you cannot finish it. Closes your lane's \
                    Studio and revokes these tools.",
                "inputSchema": {"type": "object", "required": ["outcome"], "additionalProperties": false, "properties": {
                    "outcome": {"type": "string", "enum": ["done", "failed"]},
                    "summary": {"type": "string", "description": "What you did, or why it failed"}}},
            }),
        ),
    ]
}

/// The sync actions a host serves: without a project there is nothing to resolve or build.
fn sync_actions(host: HostKind) -> &'static [&'static str] {
    match host {
        HostKind::Studio => &["status", "import"],
        _ => &["status", "resolve", "build", "import"],
    }
}

/// The tools/list entries for `host`. `check` lists the check tool: luau-lsp is there, and so is a
/// project.
pub fn specs(host: HostKind, check: bool) -> Vec<Value> {
    all()
        .into_iter()
        .filter(|(offered, spec)| offered.by(host) && (check || spec["name"] != "check"))
        .map(|(_, mut spec)| {
            if spec["name"] == "sync" {
                spec["inputSchema"]["properties"]["action"]["enum"] = json!(sync_actions(host));
                if host == HostKind::Studio {
                    spec["description"] = json!(
                        "Nothing syncs files here yet. status: the open Studios import can read. import: make a \
                         Rojo project in path (an empty folder) from the place open in a Studio listed by status."
                    );
                }
            }
            spec
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaskAction {
    List,
    Claim,
    Start,
}

#[derive(Deserialize)]
struct TaskArgs {
    action: TaskAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Done,
    Failed,
}

#[derive(Deserialize)]
struct EndArgs {
    outcome: Outcome,
    #[serde(default)]
    summary: Option<String>,
}

#[derive(Deserialize)]
struct ContextArgs {
    #[serde(default)]
    context: LuauContext,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum SelectionCall {
    Get,
    Set {
        #[serde(default)]
        paths: Option<Vec<String>>,
        #[serde(default)]
        file: Option<PathBuf>,
    },
}

#[derive(Deserialize)]
struct CheckArgs {
    #[serde(default)]
    files: Vec<PathBuf>,
}

/// Runs a tool the session's host offers; the text is the agent's result.
pub fn run(session: &Session, name: &str, args: &Args) -> Result<String, String> {
    let host = session.host();
    let offered = all().into_iter().find(|(_, spec)| spec["name"] == name).map(|(offered, _)| offered);
    if !offered.is_some_and(|offered| offered.by(host)) {
        return Err(format!("Unknown tool {name}"));
    }
    let cwd = session.cwd();
    let value = Value::Object(args.clone());
    let read = |tool: StudioTool| {
        let context = parse::<ContextArgs>(args)?.context;
        studio::call(session, tool, value.clone(), context).map(|reply| reply.result)
    };
    match name {
        "task" => match parse::<TaskArgs>(args)?.action {
            TaskAction::List => reply(session, &ListTasks),
            TaskAction::Claim => reply(session, &parse::<ClaimTask>(args)?),
            TaskAction::Start => reply(session, &parse::<StartTask>(args)?),
        },
        "places" => reply(session, &ListPlaces),
        "lane" => reply(session, &parse::<LaneCall>(args)?),
        "run_luau" => studio::luau(session, session.call(&parse::<RunLuau>(args)?)?),
        "tree" => Ok(studio::tree(cwd, &read(StudioTool::Tree)?)),
        "search" => Ok(studio::search(cwd, &read(StudioTool::Search)?)),
        "inspect" => Ok(studio::inspect(cwd, &read(StudioTool::Inspect)?)),
        "instance" => studio::instance(session, value),
        "script" => studio::script(session, parse(args)?),
        "selection" => match parse::<SelectionCall>(&with_default_action(args))? {
            SelectionCall::Set { file: Some(file), .. } => match session.call(&SyncCall::Select { path: file })? {
                SyncReply::Selected { selected } => Ok(format!("Selected {}", selected.join(", "))),
                other => Ok(json!(other).to_string()),
            },
            SelectionCall::Set { paths: None, .. } => Err("set needs paths or file".into()),
            SelectionCall::Set { paths, .. } => {
                let reply = studio::call(session, StudioTool::Selection, json!({ "paths": paths }), LuauContext::Edit)?;
                Ok(studio::selection(cwd, &reply.result))
            }
            SelectionCall::Get => {
                let reply = studio::call(session, StudioTool::Selection, json!({}), LuauContext::Edit)?;
                Ok(studio::selection(cwd, &reply.result))
            }
        },
        "render" => {
            let rendered = session.call(&parse::<Render>(args)?).map_err(|error| studio::hint(session, error))?;
            Ok(format!(
                "Saved {} ({}x{}). Read the file to look at it.",
                rendered.path.display(),
                rendered.width,
                rendered.height
            ))
        }
        "playtest" => {
            let PlaytestStatus { running, players } =
                session.call(&parse::<Playtest>(args)?).map_err(|error| studio::hint(session, error))?;
            Ok(match (running, players) {
                (true, 1) => "Playtest running, solo. Its server takes context server.".into(),
                (true, players) => format!("Playtest running: a server and {players} clients."),
                (false, _) => "Playtest stopped.".into(),
            })
        }
        "studio_output" => Ok(studio::output(&session.call(&parse::<ReadOutput>(args)?)?.lines)),
        "sync" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
            if !sync_actions(host).contains(&action) {
                return Err(format!("sync {action} needs a synced project; this session has none."));
            }
            reply(session, &parse::<SyncCall>(args)?)
        }
        "check" => check(session, parse::<CheckArgs>(args)?.files),
        "cloud" => match session.call(&parse::<ActionRequest>(args)?)? {
            // Wait right away, so most approvals settle within this one call.
            ActionReply::Pending { approval } => settled(session.call(&WaitApproval { approval })?),
            reply => settled(reply),
        },
        "wait" => settled(session.call(&parse::<WaitApproval>(args)?)?),
        "skill" => match args.contains_key("name") {
            true => {
                let skill = session.call(&parse::<GetSkill>(args)?)?;
                // A skill from GitHub says so first; updating it is the user's call, in Hangar.
                let note = match skill.update {
                    Some(true) => " (a newer version is there; the user can update it in Hangar)",
                    _ => "",
                };
                Ok(match skill.source {
                    Some(source) => format!("Source: {source}{note}\n\n{}", skill.body),
                    None => skill.body,
                })
            }
            false => reply(session, &ListSkills),
        },
        "end" => {
            let args = parse::<EndArgs>(args)?;
            let reason = match args.outcome {
                Outcome::Done => EndReason::Done,
                Outcome::Failed => EndReason::Failed,
            };
            // Register first, so the host hears of a session that ends before any other call.
            session.call(&ListSkills)?;
            session.end(reason, args.summary)?;
            Ok("Session ended.".into())
        }
        _ => Err(format!("Unknown tool {name}")),
    }
}

/// `args` with `action` "get" when it has none.
fn with_default_action(args: &Args) -> Args {
    let mut args = args.clone();
    args.entry("action").or_insert_with(|| json!("get"));
    args
}

/// Type check the project: the session's target whose folder is in the working directory (the
/// lane, in the app), else its first; without a host that syncs, the working directory's project.
fn check(session: &Session, files: Vec<PathBuf>) -> Result<String, String> {
    let cwd = session.cwd();
    let (folder, syncing) = match session.host() {
        HostKind::Studio => (cwd.to_path_buf(), false),
        _ => {
            let SyncReply::Status { targets, .. } = session.call(&SyncCall::Status)? else {
                return Err("The host answered sync status with something else".into());
            };
            let target = targets.iter().find(|t| t.folder.starts_with(cwd)).or(targets.first());
            let target = target.ok_or("No project syncs for this session yet. In Hangar, open a lane first.")?;
            (target.folder.clone(), target.mode == SyncMode::Hangar && target.state != SyncState::Off)
        }
    };
    let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
    let checked = check::check(&folder, syncing, &data, &files)?;
    let mut out = match checked.total {
        0 => "No problems found.".to_string(),
        total if total > checked.diagnostics.len() => {
            format!("{total} problems, the first {} shown:", checked.diagnostics.len())
        }
        total => format!("{total} problems:"),
    };
    for d in &checked.diagnostics {
        let _ = write!(out, "\n{}:{}:{} {}: {}", d.file, d.line, d.column, d.kind, d.message);
    }
    if let Some(note) = checked.note {
        let _ = write!(out, "\n{note}");
    }
    Ok(out)
}

fn parse<T: DeserializeOwned>(args: &Args) -> Result<T, String> {
    serde_json::from_value(Value::Object(args.clone())).map_err(|error| format!("Invalid arguments: {error}"))
}

/// The call's reply as compact JSON.
fn reply<C: Call>(session: &Session, call: &C) -> Result<String, String> {
    let reply = session.call(call)?;
    serde_json::to_string(&reply).map_err(|error| error.to_string())
}

/// A gated action's result; a refusal is a tool error, and still waiting says to call wait.
fn settled(reply: ActionReply) -> Result<String, String> {
    match reply {
        ActionReply::Done { result } => Ok(result.to_string()),
        ActionReply::Denied { reason } => Err(format!("Denied: {reason}")),
        ActionReply::Pending { approval } => {
            Ok(format!("Waiting for the user to approve. Call wait with approval {} to keep waiting.", approval.0))
        }
    }
}

/// Whether to list the check tool: luau-lsp is there, and a project to check (without a host that
/// syncs, one in the working directory).
pub fn can_check(session: &Session) -> bool {
    let project = session.host() != HostKind::Studio || hangar_server::project_file(session.cwd()).is_ok();
    project && check::luau_lsp().is_some()
}

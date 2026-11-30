//! Hangar's own tools. Each one is one control call (cloud may add a wait); arguments are parsed
//! straight into the call's protocol type, so schema property names match its fields.

use hangar_control::{
    ActionReply, ActionRequest, Call, Check, ClaimTask, EndReason, GetSkill, LaneCall, ListPlaces, ListSkills,
    ListTasks, Playtest, ReadOutput, Render, RunLuau, StartTask, SyncCall, WaitApproval,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::session::Session;

/// A tool's arguments, as the agent sent them.
pub type Args = Map<String, Value>;

/// Tools that work in the session's Studio, left out when the game uses an outside Studio MCP.
const STUDIO_TOOLS: [&str; 4] = ["run_luau", "playtest", "studio_output", "render"];

/// The tools/list entries, in the order agents see them.
pub fn specs(outside_studio: bool) -> Vec<Value> {
    let specs = json!([
        {
            "name": "task",
            "description": "Your task. list: tasks the user queued. claim: take one. start: begin your own. \
                The reply names the skills for its role.",
            "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                "action": {"type": "string", "enum": ["list", "claim", "start"]},
                "task": {"type": "integer", "description": "For claim: the task id"},
                "title": {"type": "string", "description": "For start: a few words"},
                "goal": {"type": "string", "description": "For start: what done looks like"},
                "place": {"type": "string", "description": "For start: the place it is about"}}},
        },
        {
            "name": "places",
            "description": "The game's places: their live and test place IDs, project folder, sync mode and \
                state, and lanes in use.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        },
        {
            "name": "lane",
            "description": "Your lane of a place: the place's folder in your own working copy, synced into a \
                Studio of its own in the place's sync mode. open gives you the folder; edit files there. close closes \
                its Studio and stops its sync.",
            "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                "action": {"type": "string", "enum": ["open", "close"]},
                "place": {"type": "string", "description": "For open: place name"},
                "hidden": {"type": "boolean", "description": "For open: Studio without a window. Omit for the \
                    user's setting."}}},
        },
        {
            "name": "run_luau",
            "description": "Run Luau in your lane's Studio and get what it returns and prints. In Edit mode it \
                first waits until Studio has applied your latest file edits, so it always sees them.",
            "inputSchema": {"type": "object", "required": ["code"], "additionalProperties": false, "properties": {
                "code": {"type": "string"},
                "context": {"type": "string", "enum": ["edit", "server"], "default": "edit",
                    "description": "server: the server of a playtest you started"}}},
        },
        {
            "name": "playtest",
            "description": "Start or stop a playtest in your lane's Studio. players 1 is a solo playtest; 2 to 8 \
                start a local server and that many clients. Their Output shows in studio_output, client lines \
                marked with the player's name.",
            "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                "action": {"type": "string", "enum": ["start", "stop"]},
                "players": {"type": "integer", "minimum": 1, "maximum": 8, "default": 1}}},
        },
        {
            "name": "sync",
            "description": "Hangar sync between your files and Studio, both ways. status: each target (your lane, \
                the game's syncing places) with its mode, revision, the revision each Studio applied, files that \
                failed to load, its latest log, whether two-way sync is on (writeback, set by the user), \
                divergences (diverged: where Studio and the files disagree) and the journal folder; plus the open \
                Studios import can read. build: write a place file of a place, built from your working copy, to \
                path (.rbxl, inside your working directory). owner: the file an instance comes from, by its Hangar \
                id. resolve: settle your lane's divergences, keep files (Studio gets the files) or studio (the \
                files get Studio's version); keys from status, none for all. select: select in your lane's Studio \
                what the file at path makes. selection: what is selected in your lane's Studio and the files \
                behind it. import: make a project in path (an empty folder inside your working directory) from \
                the place open in a Studio listed by status.",
            "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                "action": {"type": "string",
                    "enum": ["status", "build", "owner", "resolve", "select", "selection", "import"]},
                "path": {"type": "string", "description": "For build: the .rbxl to write. For select: a file in \
                    your lane. For import: the new project's folder. Relative to your working directory"},
                "place": {"type": "string", "description": "For build: the place. Omit for your lane's"},
                "id": {"type": "string", "description": "For owner: the instance's Hangar id"},
                "keys": {"type": "array", "items": {"type": "string"},
                    "description": "For resolve: divergence keys from status; omit for all"},
                "keep": {"type": "string", "enum": ["files", "studio"], "description": "For resolve"},
                "studio": {"type": "integer", "description": "For import: the Studio's bridge id from status"},
                "name": {"type": "string", "description": "For import: the project's name. Omit for the folder's"}}},
        },
        {
            "name": "check",
            "description": "Type check your lane with luau-lsp (the game's own, through Rokit) and the live \
                sourcemap, with Roblox's API types. Returns diagnostics: file, line, column, kind, message.",
            "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                "files": {"type": "array", "items": {"type": "string"},
                    "description": "Files to check, relative to your lane's folder. Omit for all of it"}}},
        },
        {
            "name": "studio_output",
            "description": "Your lane's Studio Output, oldest first. Pass after (the last seq you saw) for new \
                lines only.",
            "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                "after": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500}}},
        },
        {
            "name": "render",
            "description": "A PNG of your lane's Studio viewport, in Edit mode: framed on the part or model at                 instance, or what the camera sees. Returns its path; read the file to look at it.",
            "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                "instance": {"type": "string", "description": "Its path in the place, as sync selection shows it                     (Workspace/Map/Door). Omit for the camera's view"},
                "width": {"type": "integer", "minimum": 16, "maximum": 1600, "description": "Pixels; 768 when                     omitted"}}},
        },
        {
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
        },
        {
            "name": "wait",
            "description": "Keep waiting for an approval cloud reported as waiting.",
            "inputSchema": {"type": "object", "required": ["approval"], "additionalProperties": false,
                "properties": {"approval": {"type": "integer"}}},
        },
        {
            "name": "skill",
            "description": "Read a skill by name. Without name: the skills for your task.",
            "inputSchema": {"type": "object", "additionalProperties": false,
                "properties": {"name": {"type": "string"}}},
        },
        {
            "name": "end",
            "description": "End your session when the task is done or you cannot finish it. Closes your lane's \
                Studio and revokes these tools.",
            "inputSchema": {"type": "object", "required": ["outcome"], "additionalProperties": false, "properties": {
                "outcome": {"type": "string", "enum": ["done", "failed"]},
                "summary": {"type": "string", "description": "What you did, or why it failed"}}},
        },
    ]);
    let Value::Array(specs) = specs else { unreachable!() };
    specs.into_iter().filter(|spec| !outside_studio || !STUDIO_TOOLS.iter().any(|tool| spec["name"] == *tool)).collect()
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

/// Whether `name` is one of Hangar's own tools rather than an outside Studio MCP's.
pub fn own(name: &str) -> bool {
    specs(false).iter().any(|spec| spec["name"] == name)
}

/// Runs one of Hangar's tools; the text is the agent's result.
pub fn run(session: &Session, name: &str, args: &Args) -> Result<String, String> {
    match name {
        "task" => match parse::<TaskArgs>(args)?.action {
            TaskAction::List => reply(session, &ListTasks),
            TaskAction::Claim => reply(session, &parse::<ClaimTask>(args)?),
            TaskAction::Start => reply(session, &parse::<StartTask>(args)?),
        },
        "places" => reply(session, &ListPlaces),
        "lane" => reply(session, &parse::<LaneCall>(args)?),
        "sync" => reply(session, &parse::<SyncCall>(args)?),
        "check" => reply(session, &parse::<Check>(args)?),
        "run_luau" => reply(session, &parse::<RunLuau>(args)?),
        "playtest" => reply(session, &parse::<Playtest>(args)?),
        "studio_output" => reply(session, &parse::<ReadOutput>(args)?),
        "render" => reply(session, &parse::<Render>(args)?),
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
            session.id()?;
            session.end(reason, args.summary)?;
            Ok("Session ended.".into())
        }
        _ => Err(format!("Unknown tool {name}")),
    }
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

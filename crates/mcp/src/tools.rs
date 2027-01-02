//! Hangar MCP's tools: which ones a session lists for its host (no tool the host cannot serve), and
//! how each runs. App and sync tools are one control call each, their arguments parsed straight
//! into the call's protocol type, so schema property names match its fields. Studio tools are in
//! `studio`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use hangar_control::{
    Action, ActionReply, ActionRequest, AppCall, ApprovalId, DivergenceKind, GetSkill, HostKind, Lane, LaneCall,
    LateCommand, Level, ListPlaces, ListSkills, ListStudios, LuauContext, OpenPlace, OpenStudio, PlaceChange,
    PlaceInfo, PlaceSync, RojoPluginState, RunLuau, SetTask, Setup, SetupInfo, Studio, StudioTool, SyncCall, SyncLog,
    SyncMode, SyncReply, SyncState, TargetSync, WaitApproval, studio_lines,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::check;
use crate::docs;
use crate::session::Session;
use crate::studio;
use crate::studio_skills::studio_skills;

/// A tool's arguments, as the agent sent them.
pub type Args = Map<String, Value>;

/// A tool's result: text, and image files to show with it.
pub struct Reply {
    pub text: String,
    pub images: Vec<PathBuf>,
}

/// The most characters a tool's reply holds, error or not: agents read a reply whole, and a Luau
/// run or a long name sent back would fill their context.
const MAX_REPLY: usize = 100_000;

/// `text` within `max` characters: past them it is cut at a character boundary, and a line says
/// how many more there were and `then`, what to do instead.
pub fn capped(mut text: String, max: usize, then: &str) -> String {
    if let Some((end, _)) = text.char_indices().nth(max) {
        let more = text[end..].chars().count();
        text.truncate(end);
        let _ = write!(text, "\n(Cut here: {more} more characters. {then})");
    }
    text
}

/// `text` an agent sent, as an error names it: its first 80 characters.
pub fn brief(text: &str) -> String {
    match text.char_indices().nth(80) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// Which hosts list a tool.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Offered {
    /// Every host: Studio and sync tools (sync offers what the host serves, see `sync_actions`).
    All,
    /// The app alone: the task, lanes, Open Cloud, skills.
    App,
}

/// What a tool can do to the world, told to clients as MCP's annotations: some allow tools that
/// only read without asking, or warn before ones that change things.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// Only looks.
    Reads,
    /// Changes things without replacing or removing any: opens, starts, selects, adds.
    Adds,
    /// May change or remove what is there.
    Changes,
}

/// The tools that reach past this computer and its Studios: Roblox's servers or the web.
const ONLINE: [&str; 7] = ["places", "lane", "run_luau", "playtest", "asset", "docs", "cloud"];

impl Offered {
    fn tool(
        self,
        name: &str,
        effect: Effect,
        description: &str,
        required: &[&str],
        properties: Value,
    ) -> (Self, Value) {
        let annotations = json!({
            "readOnlyHint": effect == Effect::Reads,
            "destructiveHint": effect == Effect::Changes,
            "openWorldHint": ONLINE.contains(&name),
        });
        let mut spec = json!({
            "name": name,
            "description": description,
            "inputSchema": {"type": "object"},
            "annotations": annotations,
        });
        let schema = &mut spec["inputSchema"];
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        schema["additionalProperties"] = Value::Bool(false);
        schema["properties"] = properties;
        (self, spec)
    }

    fn by(self, host: HostKind) -> bool {
        match self {
            Offered::All => true,
            Offered::App => host == HostKind::App,
        }
    }
}

const CONTEXT: &str = "edit (default), or a running playtest's server or client";

/// `all`, built once: tools/list and every tool call read it.
fn cached() -> &'static [(Offered, Value)] {
    static ALL: OnceLock<Vec<(Offered, Value)>> = OnceLock::new();
    ALL.get_or_init(all)
}

/// Whether `name` is one of Hangar's own tools, on any host.
pub fn hangars(name: &str) -> bool {
    cached().iter().any(|(_, spec)| spec["name"] == name)
}

/// Every tool with who offers it, in the order agents see them.
fn all() -> Vec<(Offered, Value)> {
    let context = json!({"type": "string", "enum": ["edit", "server", "client"], "description": CONTEXT});
    let player = json!({"type": "string", "description": "For client: whose; default the first"});
    vec![
        Offered::App.tool(
            "task",
            Effect::Adds,
            "Your current task, which the user sees in Hangar. title starts or renames it, with \
                goal saying what done looks like; outcome finishes it, with a summary. With neither: the tasks \
                running in the game.",
            &[],
            json!({
                "title": {"type": "string", "description": "A few words"},
                "goal": {"type": "string", "description": "One sentence"},
                "outcome": {"type": "string", "enum": ["done", "failed"]},
                "summary": {"type": "string", "description": "With outcome: what you did, or why it failed"}
            }),
        ),
        Offered::App.tool(
            "places",
            Effect::Adds,
            "list: the game's places with their IDs, folders, sync state and lanes; outside a game, the games \
                and connected Studios. open: Studio on a place (place or place_id, with an optional version), a \
                local file, or baseplate true. Use it instead of launching Studio yourself. A file or baseplate \
                does not sync; for live sync use lane open. add: add a place to the game. link: give a place the IDs it lacks. \
                add and link may wait for the user to approve. add_game: add a Roblox project to Hangar as a new \
                game yourself, by its folder; no need to ask the user.",
            &[],
            json!({
                "action": {"type": "string", "enum": ["list", "open", "add", "link", "add_game"], "description": "Omit to list"},
                "place": {"type": "string", "description": "For open and link: one of the game's places"},
                "place_id": {"type": "integer", "minimum": 1, "description": "For open: any published place. \
                    For add and link: its ID in env's experience"},
                "env": {"type": "string", "enum": ["live", "test"], "description": "For add and link"},
                "name": {"type": "string", "description": "For add: unique in the game"},
                "folder": {"type": "string", "description": "For add: its project folder; default the game \
                    folder. For add_game: the folder with the project file"},
                "live_universe": {"type": "integer", "minimum": 1, "description": "For add and link: the live \
                    experience, when the game has none"},
                "test_universe": {"type": "integer", "minimum": 1, "description": "For add and link: the test \
                    experience, when the game has none"},
                "version": {"type": "integer", "minimum": 1, "description": "For open: a saved version's number"},
                "baseplate": {"type": "boolean", "description": "For open: a new temporary baseplate"},
                "file": {"type": "string", "description": "For open: an .rbxl or .rbxlx in your folder"}
            }),
        ),
        Offered::App.tool(
            "lane",
            Effect::Changes,
            "Get a Studio to work in. open: your lane for place, a Studio synced from your \
                folder (in the game folder itself, the place's own Studio); edit files in the folder the reply \
                names. studio picks another open Studio by its number instead. Call open again to change \
                hidden or keep_cursor. close: close your own unshared lane or preview. Check the reply. \
                Detaching leaves the window open. Never close another caller's or the user's Studio. \
                A preview closes unsaved, with no save prompt, and stays open when it was edited; save it first \
                to keep what your run_luau changed. \
                A project lane saves instances no file holds to \
                .hangar/unsaved, and stays open, naming the edit, while a change lives only in Studio: make it \
                in the files (a service's property or attribute goes in the project file). save: File > Save \
                for the place in your Studio; never publishes. A lane is rebuilt from the files on every open, \
                so it has nothing to save.",
            &["action"],
            json!({
                "action": {"type": "string", "enum": ["open", "close", "save"]},
                "place": {"type": "string", "description": "For open: one of the game's places, optional when it \
                    has one. Outside a game: a connected Studio's place name or ID"},
                "separate": {"type": "boolean", "description": "For open: a Studio of your own that other \
                    sessions do not share. It holds the same files and takes as much memory again, so only to \
                    playtest while another agent playtests"},
                "studio": {"type": "integer", "minimum": 1, "description": "For open: an open Studio's number, \
                    such as a baseplate's"},
                "hidden": {"type": "boolean", "description": "For open: no window. On Windows a hidden lane \
                    rests while idle; a shown one keeps using the CPU. The user's setting \
                    decides for a new Studio; false on an open one shows it, for when the user must see or answer \
                    something there. One the user showed or hid stays so"},
                "keep_cursor": {"type": "boolean", "description": "For open: playtests never take the user's \
                    mouse, even in a shown Studio (a hidden one never does). The user's setting can overrule it"},
                "discard": {"type": "boolean", "description": "For close: lose unsaved Studio edits on purpose"},
                "notes": {"type": "string", "description": "For save: a version title, only when the user asked \
                    for one"}
            }),
        ),
        Offered::All.tool(
            "run_luau",
            Effect::Changes,
            "Run Luau in Studio with plugin permissions. Returns what the code returns \
                (instances as paths) and prints. Code that never yields freezes Studio while it runs: start \
                long work with task.spawn and check on it in later calls. With two-way sync, edits to synced \
                instances are written to their files. In a playtest, game true runs it among the game's own \
                scripts, so require returns their live modules.",
            &["code"],
            json!({
                "code": {"type": "string"},
                "context": context,
                "player": player,
                "game": {"type": "boolean", "description": "In a playtest: run among the game's scripts"},
                "timeout": {"type": "integer", "minimum": 1, "maximum": 600, "description": "Seconds before it \
                    is stopped; default 60"}
            }),
        ),
        Offered::All.tool(
            "tree",
            Effect::Reads,
            "Instances as a tree, with the file each synced one comes from. Repeated siblings \
                show once with a count. Without path: the main services.",
            &[],
            json!({
                "path": {"type": "string", "description": "Workspace/Map"},
                "depth": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Default 2"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Default 200"},
                "context": context,
                "player": player
            }),
        ),
        Offered::All.tool(
            "search",
            Effect::Reads,
            "Find instances by name (part of it, any case), class (IsA), tag, attribute name, \
                property value, or script source (shows the matching lines, or with files only how many), \
                anywhere or under a path.",
            &[],
            json!({
                "name": {"type": "string"},
                "class": {"type": "string", "description": "BasePart finds every part"},
                "tag": {"type": "string"},
                "attribute": {"type": "string"},
                "property": {"type": "string", "description": "Instances that have it; with value, set to it"},
                "value": {"description": "With property: text contains it (any case); anything else as inspect \
                    shows it, such as false, 5, Plastic, #FF0000 or Vector3(0, 10, 0)"},
                "source": {"type": "string"},
                "files": {"type": "boolean", "description": "With source: list the scripts with how many lines \
                    match, up to 1000"},
                "match": {"type": "string", "enum": ["exact", "any_case", "pattern"], "description": "How source \
                    matches; default exact. pattern: a Lua pattern"},
                "around": {"type": "integer", "minimum": 0, "maximum": 10, "description": "With source: lines \
                    shown before and after each matching line; default 0"},
                "under": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Default 50, at \
                    most 200; with files default and most 1000"},
                "context": context,
                "player": player
            }),
        ),
        Offered::All.tool(
            "inspect",
            Effect::Reads,
            "One instance: its properties that differ from a new one's (or the ones named), \
                attributes, tags, children and file. Values come in the form instance set takes. path game: \
                the place's IDs, version and main settings.",
            &["path"],
            json!({
                "path": {"type": "string"},
                "properties": {"type": "array", "items": {"type": "string"}},
                "context": context,
                "player": player
            }),
        ),
        Offered::All.tool(
            "instance",
            Effect::Changes,
            "Change instances in Studio; each call is one undo step. set: properties, \
                attributes (null removes one) and tags (the whole list) on path or paths. create: class under \
                parent, with name, properties, attributes, tags, source and children (each the same shape). \
                delete: path or paths. move: path or paths into parent. clone: path into parent (default its \
                own). save: path or paths to a .rbxm or .rbxmx file, up to about 22 MB. load: a file's \
                instances under parent. ops: several of these as {action, ...}, in order, all or nothing. With \
                two-way sync, changes to synced instances are written to their files; under \
                $ignoreUnknownInstances they stay in Studio only, and with Rojo or Argon until the file syncs \
                again.",
            &[],
            json!({
                "action": {"type": "string", "enum": ["set", "create", "delete", "clone", "move", "save", "load"]},
                "path": {"type": "string"},
                "paths": {"type": "array", "items": {"type": "string"}},
                "parent": {"type": "string"},
                "class": {"type": "string"},
                "name": {"type": "string"},
                "properties": {"type": "object", "description": "{\"Anchored\": true, \"Color\": \"#FF8800\", \
                    \"Size\": [4, 1, 2], \"Material\": \"Neon\", \"PrimaryPart\": \"Workspace/Car/Base\"}. A \
                    UDim2 is [xScale, xOffset, yScale, yOffset]; null clears a reference; inspect shows other \
                    types' forms"},
                "attributes": {"type": "object"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "source": {"type": "string"},
                "children": {"type": "array", "items": {"type": "object"}},
                "ops": {"type": "array", "items": {"type": "object"}},
                "file": {"type": "string", "description": "For save and load: a .rbxm or .rbxmx, relative to \
                    your folder"},
                "context": context,
                "player": player
            }),
        ),
        Offered::All.tool(
            "script",
            Effect::Changes,
            "Read or edit a script. One synced from a file is edited in that file. read: \
                numbered lines (from, to) and the script's version. write: the whole source. replace: old with \
                new (old must match once, or pass all). lines: lines start to end become text. insert: text \
                before line (one past the end appends). delete: lines start to end. edits: several of these \
                in one script, in order, written together or not at all. find_replace: find in every script, \
                narrowed by under, class and match as in search, and put replace there (%1 is a pattern's \
                capture). preview shows the changed lines without making them. Pass the version read gave to \
                refuse an edit when the script changed since.",
            &["action"],
            json!({
                "action": {"type": "string", "enum":
                    ["read", "write", "replace", "lines", "insert", "delete", "edits", "find_replace"]},
                "path": {"type": "string"},
                "from": {"type": "integer", "minimum": 1},
                "to": {"type": "integer", "minimum": 1},
                "source": {"type": "string"},
                "old": {"type": "string"},
                "new": {"type": "string"},
                "all": {"type": "boolean"},
                "start": {"type": "integer", "minimum": 1},
                "end": {"type": "integer", "minimum": 1},
                "line": {"type": "integer", "minimum": 1},
                "text": {"type": "string"},
                "find": {"type": "string"},
                "replace": {"type": "string"},
                "match": {"type": "string", "enum": ["exact", "any_case", "pattern"]},
                "under": {"type": "string"},
                "class": {"type": "string", "description": "For find_replace: Script, LocalScript or \
                    ModuleScript"},
                "edits": {"type": "array", "maxItems": 100, "items": {"type": "object"}, "description": "For \
                    edits: each {old, new, all} or {start, end, text}, made to the text the one before left, so \
                    list line edits from the bottom up to keep the numbers read gave"},
                "preview": {"type": "boolean"},
                "version": {"type": "string"}
            }),
        ),
        Offered::All.tool(
            "selection",
            Effect::Adds,
            "What is selected in Studio, with each synced instance's file. set: select paths, or \
                the instances a file makes (file, in your folder). add and remove: paths to or from the \
                selection.",
            &[],
            json!({
                "action": {"type": "string", "enum": ["get", "set", "add", "remove"], "default": "get"},
                "paths": {"type": "array", "items": {"type": "string"}},
                "file": {"type": "string"}
            }),
        ),
        Offered::All.tool(
            "render",
            Effect::Reads,
            "A picture of Studio's viewport, also saved as a file. In Edit mode it frames \
                instance, or shows what the camera sees, with StarterGui on top. context client: what a \
                playtest's player sees; input takes positions in this picture. BillboardGuis and SurfaceGuis \
                are left out. devices: one picture per simulated device. seconds: motion (an animation, a \
                cutscene) as one storyboard picture. video (Windows): an MP4 of the viewport for seconds \
                (default 5) with the sound Studio plays, a solo playtest's too; a hidden Studio cannot be recorded. \
                record start: record until record stop (at most 120 s) while you click, play or run code, then \
                stop returns the MP4. video as a saved MP4's path: a new storyboard of it between from and to. \
                A picture Studio cannot capture itself comes from its window when that is shown.",
            &[],
            json!({
                "instance": {"type": "string"},
                "angle": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2,
                    "description": "With instance: [around, above] in degrees, where the camera looks from; \
                    0 around is its front, 90 its right side, 90 above straight down. Default [31, 23]"},
                "width": {"type": "integer", "minimum": 16, "maximum": 1600, "description": "Default 768; a \
                    storyboard's 1200"},
                "context": {"type": "string", "enum": ["edit", "client"], "description": "Default edit"},
                "player": player,
                "format": {"type": "string", "enum": ["png", "jpeg"], "description": "Default png"},
                "quality": {"type": "integer", "minimum": 1, "maximum": 100, "description": "JPEG; default 90"},
                "devices": {"type": "array", "maxItems": 6, "items": {}, "description": "Device ids (phone, \
                    tablet, desktop and console pick a common one), or {id, orientation, resolution: [w, h], \
                    density (DPI, from 72), scaling, label}"},
                "seconds": {"type": "number", "minimum": 0.1, "maximum": 30, "description": "A storyboard's or \
                    video's length"},
                "frames": {"type": "integer", "minimum": 2, "maximum": 16, "description": "For seconds and \
                    video; default 9"},
                "video": {"type": ["boolean", "string"], "description": "true records an MP4 (Windows); a path \
                    to one render saved, or in your folder, makes a new storyboard of it"},
                "from": {"type": "number", "minimum": 0, "description": "With a saved video: seconds into it; \
                    default its start"},
                "to": {"type": "number", "minimum": 0, "description": "With a saved video: default its end"},
                "record": {"type": "string", "enum": ["start", "stop"], "description": "A video across calls \
                    (Windows)"},
                "fullscreen": {"type": "boolean", "description": "With video or record start: Studio's viewport \
                    grows to the user's screen, at most 1920 wide, while it records, for a sharper video, then \
                    Studio goes back. Use it only for a video meant to show the user something, or after one at \
                    the usual size lacked detail"}
            }),
        ),
        Offered::All.tool(
            "playtest",
            Effect::Changes,
            "Play the game in Studio. run: start a playtest, wait for its players to spawn, run \
                code in the server and client_code in each client, stop, and return their results with the \
                Output. start: start one and leave it running until stop; meanwhile the Studio tools take \
                context server or client. players: 0 runs only a server, 1 is solo (default), 2 to 8 a server \
                and that many clients. status: who is playing, in the user's playtest too. add: more players. \
                leave: a player's client leaves. simulate: a device or network conditions.",
            &["action"],
            json!({
                "action": {"type": "string", "enum": ["run", "start", "stop", "status", "add", "leave", "simulate"]},
                "players": {"type": "integer", "minimum": 0, "maximum": 8, "description": "For run, start and \
                    add"},
                "seconds": {"type": "integer", "minimum": 0, "maximum": 60, "description": "For run: more \
                    seconds after the players spawn; default 0"},
                "code": {"type": "string", "description": "For run: Luau for the server"},
                "client_code": {"type": "string", "description": "For run: Luau for each client"},
                "game": {"type": "boolean", "description": "For run: run among the game's scripts, as run_luau \
                    game does"},
                "timeout": {"type": "integer", "minimum": 1, "maximum": 600, "description": "For run: seconds \
                    each code may run; default 60"},
                "args": {"description": "For run and start: what scripts read with \
                    StudioTestService:GetTestArgs()"},
                "value": {"description": "For run and stop: what the playtest returns"},
                "player": {"type": "string", "description": "For leave and simulate: whose client; all for \
                    every client (simulate)"},
                "context": {"type": "string", "enum": ["edit", "client"], "description": "For simulate; \
                    default client"},
                "device": {"description": "For simulate: a device id (phone, tablet, desktop, console), off, or \
                    {id, orientation, resolution: [w, h], density (DPI, from 72), scaling}"},
                "network": {"description": "For simulate: great, good, poor or off, or \
                    {InboundNetworkMinDelayMs, OutboundNetworkMinDelayMs, InboundNetworkJitterMs, \
                    OutboundNetworkJitterMs, InboundNetworkLossPercent, OutboundNetworkLossPercent}"}
            }),
        ),
        Offered::All.tool(
            "input",
            Effect::Adds,
            "Keyboard and mouse in a playtest's client; the user's cursor never moves. key: tap \
                key (hold: how long). key_down, key_up. text: type into the focused TextBox. click, mouse_down, \
                mouse_up, move and scroll: at x, y, pixels in this client's last render, or at the middle of the \
                GUI element at path (PlayerGui/Shop/Buy, or Shop/Buy). walk: the character \
                to [x, y, z], or along direction [x, z] for seconds, as a player walks. Roblox keeps Escape, \
                and the number keys while its default hotbar is on.",
            &["action"],
            json!({
                "action": {"type": "string", "enum":
                    ["key", "key_down", "key_up", "text", "click", "mouse_down", "mouse_up", "move", "scroll", "walk"]},
                "key": {"type": "string", "description": "A KeyCode name: W, Space, E, LeftShift, Return"},
                "hold": {"type": "number", "minimum": 0, "maximum": 10, "description": "Seconds; default 0.1"},
                "text": {"type": "string"},
                "x": {"type": "number"},
                "y": {"type": "number"},
                "path": {"type": "string", "description": "A GUI element to act on instead of x, y"},
                "button": {"type": "string", "enum": ["left", "right", "middle"]},
                "wheel": {"type": "number", "description": "Notches"},
                "to": {"type": "array", "items": {"type": "number"}},
                "direction": {"type": "array", "items": {"type": "number"}},
                "seconds": {"type": "number", "minimum": 0, "maximum": 30},
                "player": player
            }),
        ),
        Offered::All.tool(
            "profile",
            Effect::Reads,
            "Measure performance. script: sample Luau for seconds and list the functions taking \
                the most time. memory: MB by memory tag. scene: what the scene costs (a Studio beta). \
                microprofiler: record the engine's CPU timings for seconds (at most 30), or from record start to \
                stop around other calls, and list frame times, the costliest scopes and what the slowest frames \
                spent theirs on; dump reads a saved capture again, compare measures against an earlier one.",
            &["action"],
            json!({
                "action": {"type": "string", "enum": ["script", "memory", "scene", "microprofiler"]},
                "context": context,
                "player": player,
                "seconds": {"type": "number", "minimum": 0.1, "maximum": 30, "description": "Default 1; script \
                    at most 15"},
                "frequency": {"type": "integer", "minimum": 1, "maximum": 10000, "description": "Samples per \
                    second; default 1000"},
                "filter": {"type": "string", "description": "Only functions (microprofiler: scopes) whose name \
                    holds it"},
                "top": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Default 20; scene 10"},
                "native": {"type": "boolean", "description": "Include native frames"},
                "plugin": {"type": "boolean", "description": "Include plugins' and Roblox's core scripts' frames"},
                "file": {"type": "string", "description": "For script: save the raw profile JSON here, relative \
                    to your folder"},
                "dump": {"type": "string", "description": "For microprofiler: a capture to read instead (a \
                    .gprx, or one Hangar saved)"},
                "record": {"type": "string", "enum": ["start", "stop"], "description": "For microprofiler: \
                    record across calls; stops by itself after 30 s"},
                "compare": {"type": "string", "description": "For microprofiler: an earlier capture to compare \
                    with, as dump names one"},
                "tags": {"type": "array", "items": {"type": "string"}, "description": "For memory"},
                "mode": {"type": "string", "enum":
                    ["all", "instances", "scripts", "unparented", "triangles", "animations", "audio"]}
            }),
        ),
        Offered::All.tool(
            "breakpoint",
            Effect::Adds,
            "Breakpoints and logpoints in Studio's debugger (a Studio beta). set: at path's \
                line, with an optional condition; log makes it a logpoint that prints its expressions. pause \
                true holds the playtest until someone resumes it in Studio, so never pause in a hidden Studio. \
                remove: path and line. clear and list: the ones you set in that context (clear all: every one).",
            &["action"],
            json!({
                "action": {"type": "string", "enum": ["set", "remove", "clear", "list"]},
                "path": {"type": "string"},
                "line": {"type": "integer", "minimum": 1},
                "condition": {"type": "string"},
                "log": {"type": "string"},
                "pause": {"type": "boolean"},
                "all": {"type": "boolean"},
                "context": context,
                "player": player
            }),
        ),
        Offered::All.tool(
            "asset",
            Effect::Adds,
            "The Creator Store. search: by query, type and sort (roblox: only Roblox's own). \
                details and thumbnail: one asset. preview: its tree and scripts, without inserting it. insert: \
                under parent (default Workspace) at position; its scripts are removed unless keep. generate: a \
                model from a prompt or an image, made by Roblox's AI.",
            &["action"],
            json!({
                "action": {"type": "string", "enum": ["search", "details", "thumbnail", "preview", "insert", "generate"]},
                "query": {"type": "string"},
                "type": {"type": "string", "enum":
                    ["model", "audio", "decal", "image", "meshpart", "video", "fontfamily", "plugin"],
                    "description": "For search; default model"},
                "sort": {"type": "string", "enum":
                    ["relevance", "trending", "top", "audio_duration", "created", "updated", "ratings"]},
                "roblox": {"type": "boolean"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Default 20"},
                "page": {"type": "string", "description": "For search: the next page a search named"},
                "asset": {"type": "integer"},
                "size": {"type": "string", "enum": ["150x150", "420x420", "768x432"], "description": "For \
                    thumbnail; default 420x420"},
                "depth": {"type": "integer", "minimum": 1, "maximum": 10, "description": "For preview; default 4"},
                "parent": {"type": "string"},
                "position": {"type": "array", "items": {"type": "number"}},
                "keep": {"type": "boolean", "description": "For insert: keep its scripts"},
                "prompt": {"type": "string"},
                "image": {"type": "integer", "description": "For generate: an image asset id"},
                "name": {"type": "string"},
                "schema": {"type": "string", "enum": ["Body1", "Car5"]},
                "groups": {"type": "array", "items": {"type": "string"}, "maxItems": 20, "description": "For \
                    generate: the parts to make, by name (Body, Left Wing), instead of schema"},
                "studs": {"type": "array", "items": {"type": "number"}, "description": "For generate: size [x, y, z]"},
                "triangles": {"type": "integer", "minimum": 1},
                "textures": {"type": "boolean"},
                "context": context
            }),
        ),
        Offered::All.tool(
            "studio_output",
            Effect::Reads,
            "Studio's Output since your last read, oldest first, from Edit mode and any \
                playtest. Warnings and errors are kept longest, so level error still finds the first ones after \
                a game printed a lot. Lines from other plugins are left out unless plugins is true.",
            &[],
            json!({
                "all": {"type": "boolean", "description": "Everything kept, not just new lines"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Default 200, the newest"},
                "level": {"type": "string", "enum": ["output", "info", "warning", "error"], "description": "Only \
                    lines at least this severe; default every line"},
                "contains": {"type": "string", "description": "Only lines with this text, any case. A search: \
                    the next read still starts where it would have"},
                "plugins": {"type": "boolean"}
            }),
        ),
        Offered::All.tool(
            "sync",
            Effect::Changes,
            "Sync between your files and Studio. status: each place's sync (revisions, files \
                that failed to load, divergences) and the Studios import can read. resolve: settle divergences \
                by key (no keys: all), keeping files or studio. build: a .rbxl of the project at path. import: \
                a new project in path (an empty folder) from a Studio in status. rojo: a Rojo lane's session; \
                Studio edits reach its files only with pull. log: a sync's whole log, with a Rojo, Argon or \
                custom server's output. start and stop: a place's own sync.",
            &["action"],
            json!({
                "action": {"type": "string", "enum":
                    ["status", "resolve", "build", "import", "rojo", "log", "start", "stop"]},
                "rojo": {"type": "string", "enum":
                    ["connect", "disconnect", "accept", "abort", "pull", "restore"],
                    "description": "For rojo. accept or abort answers Rojo's first sync. pull writes Studio's \
                        version to the files, so preview first. restore brings back what Rojo removed from \
                        Studio"},
                "preview": {"type": "boolean", "description": "For pull: only list the files"},
                "backup": {"type": "string", "description": "For restore: an id from status; default the newest"},
                "path": {"type": "string", "description": "Relative to your folder"},
                "place": {"type": "string", "description": "For build, log, start and stop; default your lane's"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 2000,
                    "description": "For log: the newest lines; default 200"},
                "keys": {"type": "array", "items": {"type": "string"}},
                "keep": {"type": "string", "enum": ["files", "studio"]},
                "studio": {"type": "integer", "description": "For import: a Studio's number from status"},
                "name": {"type": "string", "description": "For import; default the folder's"}
            }),
        ),
        Offered::All.tool(
            "check",
            Effect::Reads,
            "Type check the project with luau-lsp, its sourcemap and Roblox's API types. Returns \
                file:line:column kind: message. Listed only while luau-lsp runs in the project folder.",
            &[],
            json!({
                "files": {"type": "array", "items": {"type": "string"},
                    "description": "Relative to the project folder; omit for all"}
            }),
        ),
        Offered::All.tool(
            "docs",
            Effect::Reads,
            "Roblox's engine reference: a class, datatype, enum, library or global (Part, \
                Vector3, Enum.Material, math), one member (Part.Anchored, Vector3.Lerp, print), or one section \
                of a page. Any case; inherited members are found. Long pages are cut and list their sections. \
                cloud: how each of the cloud tool's actions works (cloud.publish: one).",
            &["name"],
            json!({
                "name": {"type": "string"},
                "section": {"type": "string", "description": "Description, Properties, Methods, Events, Code \
                    Samples, Items..."}
            }),
        ),
        Offered::App.tool(
            "setup",
            Effect::Adds,
            "What Hangar needs on this computer: its Studio plugin and version, its Rojo plugin, \
                and Roblox Studio. install installs or updates the Studio plugin. Use it when Studio cannot \
                reach Hangar. rojo installs Hangar's Rojo plugin, which places synced with Rojo connect with.",
            &[],
            json!({
                "install": {"type": "boolean"},
                "rojo": {"type": "boolean"}
            }),
        ),
        Offered::App.tool(
            "app",
            Effect::Changes,
            "Hangar itself, as the user has it in the window. show: its settings, and your game's page, rules and \
                places. The other actions change what you pass and keep the rest; make only changes the user asked \
                for. The user's settings (agent_changes) say which apply at once, wait for their approval or are \
                refused: preferences, places and IDs, safeguards (looser rules, Protected off, guidance, sharing \
                data) and removing. Keys and approvals are theirs alone.",
            &[],
            json!({
                "action": {"type": "string", "enum": ["show", "settings", "rules", "game", "place", "remove_place",
                    "remove_game", "remove_task"], "description": "Omit to show"},
                "settings": {"type": "object", "description": "For settings: names and values as show gives them; \
                    background takes a picture's file. A wrong value's error lists the right ones"},
                "startup": {"type": "boolean", "description": "For settings: start Hangar with the computer"},
                "env": {"type": "string", "enum": ["live", "test"], "description": "For rules"},
                "rules": {"type": "object", "additionalProperties": {"type": "string", "enum": ["allow", "ask", "deny", "default"]},
                    "description": "For rules: by the names show gives, {\"publish\": \"ask\"}. default follows \
                    the default rules again"},
                "all_games": {"type": "boolean", "description": "For rules: set the default rules every game follows, \
                    not your game's own"},
                "name": {"type": "string", "description": "For game: its new name"},
                "group": {"type": "string", "description": "For game: the workspace it is grouped under; blank for none"},
                "icon": {"type": "string", "description": "For game: a picture's file; blank for its letter"},
                "live_universe": {"type": "integer", "minimum": 0, "description": "For game; 0 for none"},
                "test_universe": {"type": "integer", "minimum": 0, "description": "For game; 0 for none"},
                "place": {"type": "string", "description": "For place and remove_place: one of the game's places"},
                "sync": {"type": "string", "enum": ["hangar", "rojo", "argon", "custom", "none"],
                    "description": "For place: the tool that syncs it"},
                "command": {"type": "string", "description": "For place, with sync custom: what to run, with \
                    {project} and {port}"},
                "two_way": {"type": "boolean", "description": "For place: Studio's edits reach the files"},
                "protected": {"type": "boolean", "description": "For place: files never reach its live place's Studio"},
                "playtest_sync": {"type": "boolean", "description": "For place: file edits reach a running playtest"},
                "published_lanes": {"type": "boolean", "description": "For place: lanes start from the published place"},
                "live_place": {"type": "integer", "minimum": 0, "description": "For place: its ID; 0 for none"},
                "test_place": {"type": "integer", "minimum": 0, "description": "For place: its ID; 0 for none"},
                "folder": {"type": "string", "description": "For game and place: its folder"},
                "project": {"type": "string", "description": "For place: the project file in its folder"},
                "task": {"type": "string", "description": "For remove_task: a finished task's title"}
            }),
        ),
        Offered::App.tool(
            "cloud",
            Effect::Changes,
            "Open Cloud on the game's experiences: datastores, memory stores, publishing, \
                servers, assets, products and passes, badges, settings, secrets, bans and messaging. Read docs \
                cloud for what each action does and takes. The game's rules allow each action, deny it, or ask \
                the user, so a call may wait: then call wait with its approval, never cloud again, which would \
                run it twice. publish replaces the whole place with what your files hold.",
            &["action"],
            json!({
                "action": {"type": "string", "enum": cloud_actions()},
                "env": {"type": "string", "enum": ["live", "test"], "description": "Default the test \
                    experience, or the only one"},
                "params": cloud_params()
            }),
        ),
        Offered::All.tool(
            "wait",
            Effect::Reads,
            "Keep waiting for a cloud action, or a place or app change, that replied waiting or running \
                (approval), or collect the answer to a Studio command that ran past your wait (command, as its \
                error names it). Without either: wait for Hangar itself to come back, such as after the user quit \
                it.",
            &[],
            json!({
                "approval": {"type": "integer"},
                "command": {"type": "integer"},
                "seconds": {"type": "integer", "minimum": 1, "maximum": 600,
                    "description": "Without approval: how long; default 45, at most 300 for command"}
            }),
        ),
        Offered::All.tool(
            "skill",
            Effect::Reads,
            "Read a skill by name. Without name: the game's skills, then those of Roblox's \
                Studio Assistant (rbx-...).",
            &[],
            json!({"name": {"type": "string"}
            }),
        ),
    ]
}

/// Every action the cloud tool takes, in the order its rules list them.
fn cloud_actions() -> Vec<&'static str> {
    Action::ALL.iter().flat_map(|action| action.calls().iter().copied()).collect()
}

/// The cloud tool's params: one flat object, since MCP clients differ in how much JSON Schema they
/// read. Which actions take each, and what it means, is in `CLOUD_DOCS` (docs cloud), read only by
/// an agent that uses the tool; descriptions here only warn where a value cannot be taken back.
fn cloud_params() -> Value {
    let string = json!({"type": "string"});
    let integer = json!({"type": "integer", "minimum": 0});
    let boolean = json!({"type": "boolean"});
    let link =
        json!({"type": ["object", "null"], "properties": {"title": {"type": "string"}, "uri": {"type": "string"}}});
    json!({"type": "object", "additionalProperties": false, "description": "The action's fields; see docs cloud", "properties": {
        "datastore": string, "entry": string, "scope": string, "ordered": boolean, "descending": boolean,
        "amount": {"type": "integer"}, "map": string, "queue": string,
        "ttl_secs": {"type": "integer", "minimum": 1, "maximum": 3_888_000},
        "sort_key": {"type": ["string", "number"]}, "priority": {"type": "number"},
        "count": {"type": "integer", "minimum": 1, "maximum": 100}, "invisible_secs": integer, "read_id": string,
        "prefix": string, "page_token": string, "revision": string, "revisions": boolean, "value": {},
        "users": {"type": "array", "items": {"type": ["integer", "string"]}}, "attributes": {"type": "object"},
        "etag": string, "place": string, "version_type": {"type": "string", "enum": ["published", "saved"]},
        "replace": {"type": "boolean", "description": "publish: true confirms the place becomes only what your \
            files hold, losing anything kept only in the published place"},
        "bleed_off_minutes": {"type": "integer", "minimum": 1, "maximum": 60},
        "code": string, "version": integer, "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 300},
        "file": string, "type": {"type": "string", "enum": ["image", "decal", "audio", "model", "animation", "video"]},
        "group": integer, "asset": integer, "assets": {"type": "array", "items": {"type": "integer", "minimum": 0}},
        "product": integer, "pass": integer, "badge": integer, "enabled": boolean, "name": string,
        "description": string, "price": integer, "for_sale": boolean, "managed_pricing": boolean, "icon": string,
        "server_size": {"type": "integer", "minimum": 1}, "voice_chat": boolean,
        "private_server_price": {"type": "integer", "minimum": 0, "description": "edit_settings: changing it \
            cancels every private server subscription"},
        "private_servers": {"type": "boolean", "description": "edit_settings: false shuts down every private \
            server"},
        "devices": {"type": "object", "additionalProperties": false, "properties": {
            "desktop": boolean, "mobile": boolean, "tablet": boolean, "console": boolean, "vr": boolean}},
        "social_links": {"type": "object", "additionalProperties": false, "properties": {
            "facebook": link, "twitter": link, "youtube": link, "twitch": link, "discord": link,
            "roblox_group": link, "guilded": link}},
        "topic": string, "message": string, "user": {"type": ["integer", "string"]}, "logs": boolean,
        "display_reason": string, "private_reason": string, "duration_secs": integer, "exclude_alts": boolean,
        "secret": string, "domain": string}})
}

/// docs cloud: what each cloud action does and the params it takes, one action per line, so
/// `cloud.<action>` can answer with its line alone.
pub const CLOUD_DOCS: &str = "\
The cloud tool runs Open Cloud actions on the game's experiences. env picks the experience (default the test one, or \
the only one; changing a live-only game needs live). Uploads belong to no experience: env only picks the rule. Lists \
take page_token from the previous reply (next_page_token, or nextCursor for place_versions). Fields go in params.

Datastores (scope: default global, - lists every scope's entries; ordered true: an OrderedDataStore, whole-number values listed by value):
read_datastore: no datastore lists the stores (prefix filters); no entry lists a store's entries (descending with ordered); else one entry, as it was at revision, or its revisions with revisions true.
write_datastore: datastore, entry, value (any JSON), users (user IDs or users/123) and attributes, kept unless given. Pass the etag read_datastore gave so the write fails if the entry changed since.
delete_entry: datastore, entry; deletes even if it changed since you read it.
increment_entry: datastore, entry, amount (negative subtracts).
delete_datastore, undelete_datastore: datastore; deletes a whole datastore, or brings one back within 30 days.
snapshot_datastores: keeps today's data of every datastore, before a migration.

Memory stores:
read_memory: map lists its items (descending: highest first), or entry reads one item.
write_memory: map, entry, value, ttl_secs (required, at most 45 days), sort_key (sorted before the key).
delete_memory: map, entry.
queue_add: queue, value, ttl_secs, priority (higher goes nearer the front).
queue_read: queue, count (default 1), invisible_secs (how long read items stay hidden from other readers; default 30). Items come back unless discarded.
queue_discard: queue, read_id (from queue_read).
flush_memory: deletes every map and queue.

Places and servers:
publish: place; replaces the whole place with a build of your files alone, so anything kept only in the published place (map, terrain, lighting, UI made in Studio) is lost. Needs replace true, and only for places whose files hold everything; Roblox also skips unions, SurfaceAppearance and Editable instances, so publish those from Studio. version_type saved keeps the version unpublished.
restart_servers: place (default every place); moves players on servers of older versions to the latest. bleed_off_minutes stops matchmaking at once but keeps old servers up that long.
place_versions: place (default the root place); its versions.
execute_luau: place, code, version (default the latest), timeout_secs (default 300); runs Luau in a server of that place version.
publish_message: topic (at most 80 characters), message (at most 1 kB), to the live servers' MessagingService.

Assets:
upload_asset: file (relative to your folder; the format comes from its extension), type (image for textures and UI: a decal ID is not an image ID), name, description, group (default the key's owner).
update_asset: asset, name, description, or file for a model's new version.
get_asset, asset_versions: asset.
rollback_asset: asset, version to make the latest again.
archive_asset, restore_asset: asset; whether it loads at all.
grant_asset: assets (IDs) this experience may use for good, such as audio or a mesh another account or group owns that the key can share from.

Products, passes and badges:
list_products, list_passes, list_badges.
get_product, get_pass: product or pass (its ID).
create_product, create_pass, edit_product, edit_pass: product or pass to edit, name, description, price (Robux), for_sale, managed_pricing (Roblox's price optimization sets the price), icon (a .png, .jpg or .bmp in your folder).
edit_badge: badge, name, description, enabled.

Settings:
read_settings: the experience's settings, and a place's (place: default the root place).
edit_settings: name and description (the root place's are the experience's), server_size (players per server, for place), voice_chat, devices ({desktop, mobile, tablet, console, vr}), social_links ({facebook: {title, uri}}, null removes one), private_servers (false shuts down every one), private_server_price (Robux; changing it cancels every subscription).

Secrets (the servers read them with HttpService:GetSecret):
list_secrets.
set_secret: secret (its ID: letters, digits and underscores), value (a string), domain (where servers may send it, *.example.com or * for anywhere; default nowhere for a new secret, unchanged for one already set).
delete_secret: secret.

Bans:
read_bans: who may not join; user for one player's ban, logs true for who banned and unbanned whom, newest first.
ban_user: user (an ID or users/123), display_reason (what the player sees, at most 400 characters), private_reason (for moderators; default display_reason), duration_secs (default until lifted), exclude_alts (leave their other accounts unbanned).
unban_user: user.";

/// docs cloud.<action>: that action's line of `CLOUD_DOCS`, with its group's heading.
fn cloud_doc(action: &str) -> Result<String, String> {
    if action.trim().is_empty() {
        return Err("Name an action after cloud., such as cloud.publish. docs cloud lists them all.".into());
    }
    let mut heading = "";
    for line in CLOUD_DOCS.lines() {
        if line.ends_with(':') {
            heading = line;
            continue;
        }
        let names = line.split(':').next().unwrap_or_default().trim_end_matches('.');
        if names.split(", ").any(|name| name == action) {
            return Ok(format!("{heading}\n{line}"));
        }
    }
    Err(format!("cloud has no action {}. docs cloud lists them all.", brief(action)))
}

/// The sync actions a host serves: without a project there is nothing to resolve or build.
fn sync_actions(host: HostKind) -> &'static [&'static str] {
    match host {
        HostKind::Studio => &["status", "import"],
        HostKind::App => &["status", "resolve", "build", "import", "rojo", "log", "start", "stop"],
        _ => &["status", "resolve", "build", "import"],
    }
}

/// The tools that work in the session's lane, which take `owner` from the app (see
/// `hangar_control::owner`).
const OWNED: [&str; 17] = [
    "places",
    "lane",
    "run_luau",
    "tree",
    "search",
    "inspect",
    "instance",
    "script",
    "selection",
    "render",
    "playtest",
    "input",
    "profile",
    "breakpoint",
    "asset",
    "studio_output",
    "sync",
];

/// The tools that take `game`, the game a session outside every game folder works in (see
/// `Session::begin`).
const NAMES_GAME: [&str; 4] = ["task", "places", "lane", "app"];

/// The tools/list entries for `host`. `check` lists the check tool: luau-lsp is there, and so is a
/// project. `fullscreen` lists render's fullscreen: the user allows full-screen recordings.
pub fn specs(host: HostKind, check: bool, fullscreen: bool) -> Vec<Value> {
    let owner = json!({"type": "string", "maxLength": hangar_control::MAX_OWNER, "pattern": "^[A-Za-z0-9_-]+$",
        "description": "Your own short key, such as your name, when subagents share this connection"});
    let game = json!({"type": "string", "description": "Outside every game folder: the game to work in, by its name from places. You, and subagents sharing this connection, then work in its folder"});
    cached()
        .iter()
        .filter(|(offered, spec)| offered.by(host) && (check || spec["name"] != "check"))
        .map(|(_, spec)| {
            let mut spec = spec.clone();
            if host == HostKind::App
                && OWNED.iter().any(|name| spec["name"] == *name)
                && let Some(properties) = spec["inputSchema"]["properties"].as_object_mut()
            {
                properties.insert("owner".into(), owner.clone());
            }
            if NAMES_GAME.iter().any(|name| spec["name"] == *name)
                && let Some(properties) = spec["inputSchema"]["properties"].as_object_mut()
            {
                properties.insert("game".into(), game.clone());
            }
            if spec["name"] == "render"
                && !fullscreen
                && let Some(properties) = spec["inputSchema"]["properties"].as_object_mut()
            {
                properties.remove("fullscreen");
            }
            if spec["name"] == "sync" {
                spec["inputSchema"]["properties"]["action"]["enum"] = json!(sync_actions(host));
                if host != HostKind::App
                    && let Some(properties) = spec["inputSchema"]["properties"].as_object_mut()
                {
                    properties.retain(|name, _| !["rojo", "preview", "backup", "limit"].contains(&name.as_str()));
                }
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
enum PlacesAction {
    List,
    Open,
    Add,
    Link,
    AddGame,
}

#[derive(Deserialize)]
struct PlacesArgs {
    action: Option<PlacesAction>,
    #[serde(flatten)]
    open: OpenPlace,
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
    Set { paths: Option<Vec<String>>, file: Option<PathBuf> },
    Add { paths: Vec<String> },
    Remove { paths: Vec<String> },
}

#[derive(Deserialize)]
struct OutputArgs {
    #[serde(default)]
    all: bool,
    limit: Option<u32>,
    level: Option<Level>,
    contains: Option<String>,
    #[serde(default)]
    plugins: bool,
}

#[derive(Deserialize)]
struct WaitArgs {
    approval: Option<ApprovalId>,
    command: Option<u64>,
    seconds: Option<u64>,
}

#[derive(Deserialize)]
struct DocsArgs {
    name: String,
    section: Option<String>,
}

#[derive(Deserialize)]
struct CheckArgs {
    #[serde(default)]
    files: Vec<PathBuf>,
}

/// Runs a tool the session's host offers; the reply is the agent's result, at most MAX_REPLY
/// characters. Its `owner`, when it has one, goes with every call it makes (see
/// `hangar_control::owner`).
pub fn run(session: &Session, name: &str, args: &Args) -> Result<Reply, String> {
    let then = "Ask for less at a time.";
    match run_whole(session, name, args) {
        Ok(reply) => Ok(Reply { text: capped(reply.text, MAX_REPLY, then), ..reply }),
        Err(error) => Err(capped(error, MAX_REPLY, then)),
    }
}

/// `run`, its reply whole.
fn run_whole(session: &Session, name: &str, args: &Args) -> Result<Reply, String> {
    let host = session.host();
    let offered = cached().iter().find(|(_, spec)| spec["name"] == name).map(|(offered, _)| *offered);
    // `check` is listed only where it can run (see `specs`).
    if !offered.is_some_and(|offered| offered.by(host)) || (name == "check" && !can_check(session)) {
        return Err(format!("Unknown tool {}", brief(name)));
    }
    let mut args = args.clone();
    let owner = match args.remove("owner") {
        // Subagents pass theirs on every call; a tool that works in no lane has no use for it.
        _ if !OWNED.contains(&name)
            || (name == "places"
                && !args.contains_key("file")
                && args.get("baseplate") != Some(&Value::Bool(true))) =>
        {
            None
        }
        None => None,
        Some(Value::String(owner)) if hangar_control::valid_owner(&owner) => Some(owner),
        Some(_) => return Err(format!("owner takes 1 to {} letters, digits, - and _.", hangar_control::MAX_OWNER)),
    };
    // A game named outside every game folder: the session works in it before the call runs, and
    // every call keeps the game it started in until it ends (`Session::begin`).
    let game = match NAMES_GAME.contains(&name).then(|| args.remove("game")).flatten() {
        None => None,
        Some(Value::String(game)) => Some(game),
        Some(_) => return Err("game takes a game's name, as places lists it.".into()),
    };
    let (_running, named) = session.begin(game.as_deref())?;
    let reply = hangar_control::with_owner(owner.clone(), || run_owned(session, name, &args));
    // A game named here is the session's now even when the call fails, so either reply says so.
    let mut reply = match (reply, &named) {
        (Err(error), Some(named)) => return Err(format!("{named}\n{error}")),
        (reply, _) => reply?,
    };
    if let Some(named) = named {
        reply.text = format!("{named}\n{}", reply.text);
    }
    let mut owners = session.owners();
    match owner {
        // An owner's lane open gives it a lane of its own, and its close ends it.
        Some(owner) if name == "lane" => match args.get("action").and_then(Value::as_str) {
            Some("open") => _ = owners.insert(owner),
            Some("close") => _ = owners.remove(&owner),
            _ => {}
        },
        // A call that forgets its owner works in the connection's own lane, maybe another Studio.
        None if !matches!(name, "lane" | "places") && OWNED.contains(&name) && !owners.is_empty() => {
            let held = owners.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
            let _ = write!(
                reply.text,
                "\nThis call named no owner, so it worked in this connection's own lane, not in the lane of {held}. \
                 A subagent passes its owner on every call."
            );
        }
        _ => {}
    }
    Ok(reply)
}

/// `run`, as the owner the tool call has.
fn run_owned(session: &Session, name: &str, args: &Args) -> Result<Reply, String> {
    let reply = match name {
        "render" => studio::render(session, parse(args)?),
        "asset" => studio::asset(session, parse(args)?, Value::Object(args.clone())),
        _ => text(session, name, args).map(|text| Reply { text, images: Vec::new() }),
    };
    // Whether Studio had the latest files when Hangar cannot tell; script and playtest say it themselves.
    let unverified = studio::take_unverified().filter(|_| !matches!(name, "script" | "playtest"));
    let ambiguous = studio::take_ambiguous();
    reply.map(|mut reply| {
        for note in unverified.into_iter().chain(ambiguous) {
            reply.text.push('\n');
            reply.text.push_str(&note);
        }
        reply
    })
}

/// Runs a tool whose result is text alone.
fn text(session: &Session, name: &str, args: &Args) -> Result<String, String> {
    let host = session.host();
    let cwd = &session.folder();
    let value = Value::Object(args.clone());
    let read = |tool: StudioTool| {
        let context = parse::<ContextArgs>(args)?.context;
        studio::call(session, tool, value.clone(), context).map(|reply| reply.result)
    };
    match name {
        "task" => session.call(&parse::<SetTask>(args)?),
        "places" => match parse::<PlacesArgs>(args)? {
            PlacesArgs { action: Some(PlacesAction::Open), open } => {
                let picked = [open.place.is_some(), open.place_id.is_some(), open.baseplate, open.file.is_some()];
                match picked.into_iter().filter(|picked| *picked).count() {
                    0 => Err("open needs place, place_id, baseplate or file".into()),
                    1 if open.version.is_some() && (open.baseplate || open.file.is_some()) => {
                        Err("version goes with place or place_id".into())
                    }
                    1 => session.call(&open),
                    _ => Err("open takes one of place, place_id, baseplate and file".into()),
                }
            }
            PlacesArgs { action: Some(PlacesAction::Add | PlacesAction::Link), .. } => {
                waited(session, session.call(&parse::<PlaceChange>(args)?)?)
            }
            PlacesArgs { action: Some(PlacesAction::AddGame), .. } => {
                session.call(&parse::<hangar_control::AddGame>(args)?)
            }
            _ => {
                // Outside every game, until a game comes to hold the folder or the session names one:
                // the call that finds a game holds it registers the session there again.
                let no_game = || session.with_registered(|r| r.no_game).unwrap_or(false);
                if no_game() {
                    let listed = session.call(&ListStudios)?;
                    if no_game() {
                        let games = session.call(&hangar_control::ListGames)?;
                        return Ok(format!("{}\n{}", games_line(&games), studios(&listed)));
                    }
                }
                Ok(places(cwd, &session.call(&ListPlaces)?, true))
            }
        },
        "lane" => match args.get("action").and_then(Value::as_str) {
            Some("save") => session.call(&parse::<hangar_control::SaveStudio>(args)?),
            Some("status") => {
                Err("Use sync status for connected Studios and lanes. Disconnected windows can still be open.".into())
            }
            _ => Ok(lane(cwd, session.call(&parse::<LaneCall>(args)?)?)),
        },
        "run_luau" => {
            let ran = session.call(&parse::<RunLuau>(args)?).map_err(|error| studio::hint(session, error))?;
            studio::luau(session, ran)
        }
        "tree" => Ok(studio::tree(cwd, &read(StudioTool::Tree)?)),
        "search" => Ok(studio::search(cwd, &read(StudioTool::Search)?)),
        "inspect" => Ok(studio::inspect(cwd, &read(StudioTool::Inspect)?)),
        "instance" => studio::instance(session, value),
        "script" => {
            let preview = args.get("preview").and_then(Value::as_bool).unwrap_or(false);
            studio::script(session, parse(args)?, args.get("version").and_then(Value::as_str), preview)
        }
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
            SelectionCall::Add { paths } | SelectionCall::Remove { paths } => {
                let mode = if args.get("action").is_some_and(|action| action == "add") { "add" } else { "remove" };
                let changed = json!({ "paths": paths, "mode": mode });
                let reply = studio::call(session, StudioTool::Selection, changed, LuauContext::Edit)?;
                Ok(studio::selection(cwd, &reply.result))
            }
        },
        "playtest" => studio::playtest(session, parse(args)?),
        "input" => studio::input(session, value),
        "profile" => studio::profile(session, parse(args)?, value),
        "breakpoint" => studio::breakpoint(session, value),
        "studio_output" => {
            let OutputArgs { all, limit, level, contains, plugins } = parse(args)?;
            studio::read_output(session, all, limit, level, contains, plugins)
        }
        "sync" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
            if !sync_actions(host).contains(&action) {
                let actions = sync_actions(host).join(", ");
                return Err(match sync_actions(HostKind::App).contains(&action) {
                    true => format!("sync {action} needs a synced project; this session has none."),
                    false if action.is_empty() => format!("sync needs an action: {actions}."),
                    false => format!("sync has no action {}. It takes {actions}.", brief(action)),
                });
            }
            if action == "log" {
                let lines = session.call(&parse::<SyncLog>(args)?)?;
                return Ok(if lines.is_empty() { "The log is empty.".into() } else { lines.join("\n") });
            }
            if action == "start" || action == "stop" {
                let place = parse::<SyncLog>(args)?.place;
                return session.call(&PlaceSync { place, on: action == "start" });
            }
            match session.call(&parse::<SyncCall>(args)?)? {
                SyncReply::Status { targets, studios } => Ok(sync_status(&session.folder(), &targets, &studios)),
                reply => serde_json::to_string(&reply).map_err(|error| error.to_string()),
            }
        }
        "check" => check(session, parse::<CheckArgs>(args)?.files),
        "docs" => {
            let DocsArgs { name, section } = parse(args)?;
            let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
            match name.trim().to_lowercase().strip_prefix("cloud") {
                Some("") => Ok(CLOUD_DOCS.to_string()),
                Some(rest) if rest.starts_with('.') => cloud_doc(&rest[1..]),
                _ => docs::lookup(&data, &name, section.as_deref()),
            }
        }
        "cloud" => waited(session, session.call(&parse::<ActionRequest>(&with_params(args))?)?),
        "wait" => match parse::<WaitArgs>(args)? {
            WaitArgs { approval: Some(approval), .. } => settled(session.call(&WaitApproval { approval })?),
            WaitArgs { command: Some(command), seconds, .. } => {
                studio::late(session, session.call(&LateCommand { command, seconds })?)
            }
            WaitArgs { seconds, .. } => {
                let limit = std::time::Duration::from_secs(seconds.unwrap_or(45).clamp(1, 600));
                session.wait_for_host(limit, crate::rpc::cancelled)
            }
        },
        "app" => {
            let mut args = args.clone();
            args.entry("action").or_insert_with(|| "show".into());
            waited(session, session.call(&parse::<AppCall>(&args)?)?)
        }
        "setup" => {
            let mut text = setup(&session.call(&parse::<Setup>(args)?)?);
            // Outside every game, which Studios the tools can reach.
            if session.with_registered(|r| r.no_game).unwrap_or(false) {
                let _ = write!(text, "\n{}", studios(&session.call(&ListStudios)?));
            }
            Ok(text)
        }
        "skill" => match args.contains_key("name") {
            true => {
                let call = parse::<GetSkill>(args)?;
                let game = match host {
                    HostKind::App => session.call(&call),
                    _ => Err(format!("No skill named {}.", brief(&call.name))),
                };
                let skill = match game {
                    Ok(skill) => skill,
                    // Studio's own skills come after the game's.
                    Err(error) => {
                        let found = studio_skills().into_iter().find(|s| s.name.eq_ignore_ascii_case(&call.name));
                        return found.map(|skill| skill.body).ok_or(error);
                    }
                };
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
            false => {
                let mut listed = match host {
                    HostKind::App => session.call(&ListSkills)?.into_iter().map(|s| json!(s)).collect(),
                    _ => Vec::new(),
                };
                listed.extend(
                    studio_skills()
                        .into_iter()
                        .map(|s| json!({"name": s.name, "summary": s.summary, "from": "Roblox Studio"})),
                );
                Ok(Value::Array(listed).to_string())
            }
        },
        _ => Err(format!("Unknown tool {}", brief(name))),
    }
}

/// The `lane` tool's text: where the session works now, who else works there, and what its files
/// could not load.
fn lane(cwd: &Path, lane: Option<Lane>) -> String {
    let Some(lane) = lane else {
        return "No active lane. This does not confirm that a Studio window closed. To close a preview you opened \
                earlier, pick it with lane open and its studio number (sync status lists them) first."
            .into();
    };
    if lane.studio == Studio::Closed
        && let Some(saved) = lane.saved
    {
        return saved;
    }
    let folder = studio::shown(cwd, &lane.folder.to_string_lossy());
    let mut text = if let Some(number) = lane.preview {
        let close = if lane.shared > 0 || lane.held {
            "This preview is shared. While others use it, lane close will only detach you."
        } else {
            "Use lane close when done."
        };
        format!("Studio {number} is your preview of {}. File edits do not sync. {close}", lane.place)
    } else if lane.picked {
        match lane.syncs {
            true => format!("You work in the open Studio of {}; file edits sync into it as before.", lane.place),
            false => {
                format!(
                    "Attached to {}. File edits do not sync here. Use the Studio tools. \
                     Hangar cannot verify you own this window. Here lane close only detaches. Leave it open.",
                    lane.place
                )
            }
        }
    } else if lane.lane == 0 {
        let files = match lane.syncs {
            true => format!("edit files in {folder}. Each save syncs into it, where the Studio tools work"),
            false => format!(
                "the Studio tools work there. Its sync is off, so edits to files in {folder} do not reach it until \
                 sync start {}",
                lane.place
            ),
        };
        match &lane.built {
            // A place built from its files: Hangar opened it, so it is not the user's place.
            Some(built) => format!("You work in {}'s own Studio: {files}. The user may watch. {built}", lane.place),
            None => format!("You work in {}'s own Studio, the user's: {files}. The user may watch.", lane.place),
        }
    } else {
        let studio = match lane.studio {
            Studio::Shown => "its Studio, which the user sees",
            _ => "its hidden Studio",
        };
        let reply = format!(
            "Lane {} of {}: edit files in {folder}. Each save syncs into {studio}, where the Studio tools work.",
            lane.lane, lane.place
        );
        match &lane.instead {
            Some(instead) => format!("{instead} {reply}"),
            None => reply,
        }
    };
    let shared = match (lane.shared, lane.picked) {
        (0, _) => String::new(),
        (n, true) => format!(" {n} other session(s) work in this Studio too."),
        (n, false) => format!(
            " Shared with {n} other session(s): keep working here, and pass separate true only to playtest while one \
             of them does."
        ),
    };
    text.push_str(&shared);
    if let Some(saved) = &lane.saved {
        let _ = write!(text, " {saved}");
    }
    if lane.held && !lane.picked {
        text.push_str(
            " Your session already worked in this lane, so agents sharing your connection (subagents) share it: give \
             each its own owner, and separate true only to one that must playtest while another does.",
        );
    }
    if !lane.errors.is_empty() {
        text.push_str("\nIts files did not all load:");
        for error in &lane.errors {
            let _ = write!(text, "\n  {error}");
        }
        text.push_str(
            "\nA folder git ignores, such as Packages, is missing from a fresh working copy: install it there, for \
             example with wally install.",
        );
    }
    text
}

/// What setup found, a line each, with what the user or the agent can do about it.
fn setup(info: &SetupInfo) -> String {
    let bundled = info.bridge_bundled;
    let bridge = match (info.bridge_installed, info.bridge_version) {
        (false, _) => "not installed; setup install installs it".to_string(),
        (true, Some(version)) if version == bundled => format!("{version}, current"),
        (true, Some(_)) if info.bridge_older_build => {
            format!("an older build of {bundled}; Hangar carries a newer one, and setup install updates it")
        }
        (true, Some(version)) => format!("{version}; Hangar carries {bundled}, and setup install updates it"),
        (true, None) => format!("version unknown; Hangar carries {bundled}, and setup install updates it"),
    };
    let rojo = match &info.rojo {
        RojoPluginState::Missing => {
            "not installed; places that sync with Rojo need it, and setup rojo installs it".to_string()
        }
        RojoPluginState::Installed { rojo, current: true } => format!("Rojo {rojo}, current"),
        RojoPluginState::Installed { rojo, current: false } => format!("Rojo {rojo}, outdated; setup rojo updates it"),
        RojoPluginState::RojoManager => {
            "Rojo Manager's, which only the user replaces, in Settings > Agents".to_string()
        }
    };
    let studio = if info.studio { "installed" } else { "not found; the user installs it from create.roblox.com" };
    let mut text = info.installed.as_ref().map(|done| format!("{done}\n")).unwrap_or_default();
    let _ = writeln!(text, "Studio plugin (bridge): {bridge}.");
    let _ = writeln!(text, "Rojo plugin: {rojo}.");
    let _ = write!(text, "Roblox Studio: {studio}.");
    text
}

/// The games a session outside every game folder can name, as `places` lists them.
fn games_line(games: &[hangar_control::GameInfo]) -> String {
    if games.is_empty() {
        return "No game in Hangar has a folder yet. add_game adds one.".into();
    }
    let mut text = "Games you can work on by passing game (on lane open, task or places open):".to_string();
    for game in games {
        let _ = write!(text, "\n- {}: {}", game.name, game.places.join(", "));
    }
    text
}

/// The Studios a session outside every game can work in, as `places` lists them.
fn studios(studios: &[hangar_control::StudioChoice]) -> String {
    let head = "Without a game, you work in a Studio connected to Hangar.";
    let lines = studio_lines(studios);
    match studios {
        [] => format!("{head} No Studio is connected. A disconnected window may still be open."),
        [_] => format!("{head} The Studio tools work in the one Studio connected to Hangar:\n{lines}"),
        _ => format!(
            "{head} lane open picks one by studio (its number) or place (its name or place ID), and you stay in it \
             until it closes:\n{lines}"
        ),
    }
}

/// The game's places as an agent reads them, a line each: folder (from `cwd` where it can be), how
/// it syncs and its place IDs, then where to start. `now` adds what changes: whether the user's
/// Studio syncs it, and lanes open.
pub fn places(cwd: &Path, places: &[PlaceInfo], now: bool) -> String {
    let Some(first) = places.first() else {
        return "No places yet; places add adds one.".into();
    };
    let mut text = String::from("Places (folder, sync, place IDs):");
    for place in places {
        let mode = match &place.mode {
            SyncMode::Hangar => "Hangar sync",
            SyncMode::Rojo => "Rojo",
            SyncMode::Argon => "Argon",
            SyncMode::Custom { .. } => "custom sync",
            SyncMode::None => "no sync",
        };
        let ids = [("live", place.ids.live), ("test", place.ids.test)];
        let ids: Vec<String> = ids.iter().filter_map(|(env, id)| Some(format!("{env} {}", (*id)?))).collect();
        let ids = if ids.is_empty() { "no place IDs".into() } else { ids.join(", ") };
        let folder = studio::shown(cwd, &place.folder.to_string_lossy());
        let _ = write!(text, "\n- {}: {folder}, {mode}, {ids}", place.name);
        if place.published_lanes {
            text.push_str("; its lanes start from the published place");
        }
        if now && place.sync != SyncState::Off {
            text.push_str("; the user's Studio syncs it");
        }
        if now && place.lanes > 0 {
            let _ = write!(text, "; lanes open: {}", place.lanes);
        }
    }
    match places.len() {
        1 => _ = write!(text, "\nStart with lane open {}.", first.name),
        _ => text.push_str("\nStart with lane open on the place you work on."),
    }
    text
}

/// Sync status as an agent reads it: a line per target (its revision and whether every Studio has
/// it, then only what needs attention: Studios behind, file errors, divergences with the keys
/// resolve takes), and the Studios import can read. Paths are relative to the working directory
/// where they can be.
fn sync_status(cwd: &Path, targets: &[TargetSync], studios: &[OpenStudio]) -> String {
    let shown = |path: &Path| studio::shown(cwd, &path.to_string_lossy());
    let mut lines = Vec::new();
    for t in targets {
        let mut head = t.target.clone();
        if t.folder != cwd && !t.folder.as_os_str().is_empty() {
            let _ = write!(head, " ({})", shown(&t.folder));
        }
        let hangar = t.mode == SyncMode::Hangar && t.state != SyncState::Off;
        let behind = t.studios.iter().any(|s| s.problem.is_some() || s.applied != Some(t.revision));
        let state = match (&t.mode, t.state) {
            (SyncMode::None, _) => "no sync".to_string(),
            (_, SyncState::Off) => "sync off".to_string(),
            (SyncMode::Hangar, _) if t.studios.is_empty() => format!("revision {}, no Studio connected", t.revision),
            (SyncMode::Hangar, _) if !behind && t.diverged.is_empty() => {
                format!("revision {}, every Studio has it", t.revision)
            }
            (SyncMode::Hangar, _) => format!("revision {}", t.revision),
            (mode, state) => {
                let tool = match mode {
                    SyncMode::Rojo => "Rojo",
                    SyncMode::Argon => "Argon",
                    _ => "custom",
                };
                let port = t.port.map(|p| format!(" on port {p}")).unwrap_or_default();
                let pull = match mode {
                    SyncMode::Rojo => ", Studio edits reach files only with sync rojo pull",
                    _ => "",
                };
                format!("{tool} server {}{port}{pull}", format!("{state:?}").to_lowercase())
            }
        };
        let _ = write!(head, ": {state}");
        match t.diverged.len() {
            0 => {}
            1 => head.push_str(", 1 unresolved difference"),
            n => {
                let _ = write!(head, ", {n} unresolved differences");
            }
        }
        let locked = t.locked_by.as_ref().map(|user| format!("Team Create: {user} syncs it"));
        let flags = [
            (hangar && !t.writeback).then(|| "two-way off".to_string()),
            t.one_way.then(|| "one-way: a bridge too old to send edits back".to_string()),
            t.protected.then(|| "protected".to_string()),
            t.playtest_sync.then(|| "playtest sync on".to_string()),
            locked,
        ];
        for flag in flags.into_iter().flatten() {
            let _ = write!(head, ", {flag}");
        }
        lines.push(head);
        lines.extend(t.warning.iter().map(|warning| format!("  {warning}")));
        let rojo = t.rojo.as_ref();
        if let Some(state) = rojo.and_then(|r| r.state) {
            lines.push(format!("  Rojo in Studio: {state:?}"));
        }
        let backups = rojo.into_iter().flat_map(|r| &r.backups).filter(|b| b.restorable()).take(5);
        lines.extend(backups.map(|b| format!("  Backup {} of what Rojo removed: {}", b.id, b.summary())));
        if hangar && behind {
            for studio in &t.studios {
                lines.push(match (&studio.problem, studio.applied) {
                    (Some(problem), _) => format!("  Studio {problem}"),
                    (None, Some(applied)) => format!("  Studio at revision {applied}"),
                    (None, None) => "  Studio catching up".to_string(),
                });
            }
        }
        lines.extend(t.errors.iter().map(|error| format!("  Error: {error}")));
        if !t.diverged.is_empty() {
            lines.push("  Differs from Studio, edits there held until resolved (key, kind, instance, file):".into());
            for d in &t.diverged {
                let kind = match d.kind {
                    DivergenceKind::Differs => "differs",
                    DivergenceKind::FilesOnly => "filesOnly",
                    DivergenceKind::StudioOnly => "studioOnly",
                };
                let file = d.file.as_ref().map(|f| format!("  {f}")).unwrap_or_default();
                let detail = d.detail.as_ref().map(|s| format!("  {s}")).unwrap_or_default();
                lines.push(format!("    {} {kind} {}{file}{detail}", d.key, d.instance));
            }
        }
        // The newest log line explains a target that is not caught up; a tool server's whole output
        // is a sync log away.
        if let Some(last) = t.log.last().filter(|_| t.state != SyncState::Connected || !t.errors.is_empty()) {
            let more = if matches!(t.mode, SyncMode::Hangar | SyncMode::None) { "" } else { " (sync log has it all)" };
            lines.push(format!("  Last log: {}{more}", last.chars().take(200).collect::<String>()));
        }
        if let Some(journal) = t.journal.as_ref().filter(|_| hangar && t.writeback) {
            lines.push(format!("  Journal (files two-way sync overwrote): {}", shown(journal)));
        }
    }
    if !studios.is_empty() {
        lines.push("Connected Studios (import and lane open studio take the number):".into());
        for s in studios {
            // Hangar connects every Studio; one of a place whose sync is off belongs to it unsynced.
            let syncing = |name: &String| targets.iter().any(|t| &t.target == name && t.state != SyncState::Off);
            let syncs = match &s.syncs {
                Some(name) if syncing(name) => format!(", syncs {name}"),
                Some(name) => format!(", for {name}, sync off"),
                None => String::new(),
            };
            lines.push(format!("  {} {}{syncs}", s.bridge, s.name));
        }
    }
    match lines.is_empty() {
        true => "Nothing syncs and no Studio is connected. Disconnected windows may still be open.".into(),
        false => lines.join("\n"),
    }
}

/// `args` with empty `params` when it has none, for the cloud actions that need none.
fn with_params(args: &Args) -> Args {
    let mut args = args.clone();
    args.entry("params").or_insert_with(|| json!({}));
    args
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
    let cwd = &session.folder();
    let (folder, syncing, mode) = match session.host() {
        HostKind::Studio => (cwd.to_path_buf(), false, SyncMode::None),
        host => {
            let SyncReply::Status { targets, .. } = session.call(&SyncCall::Status)? else {
                return Err("The host answered sync status with something else".into());
            };
            let synced = |t: &TargetSync| {
                (t.folder.clone(), t.mode == SyncMode::Hangar && t.state != SyncState::Off, t.mode.clone())
            };
            if host != HostKind::App {
                let target = targets.iter().find(|t| t.folder.starts_with(cwd)).or(targets.first());
                synced(target.ok_or("No project syncs for this session yet.")?)
            } else if let Some(lane) = targets.first().filter(|t| is_lane(&t.target)) {
                synced(lane)
            } else {
                // No lane yet: the place in the working copy that holds the agent, or the only one.
                let places = session.with_registered(|r| r.places.clone()).unwrap_or_default();
                let place = places.iter().find(|p| cwd.starts_with(&p.folder));
                let place = place.or(match places.as_slice() {
                    [only] => Some(only),
                    _ => None,
                });
                let place = place.ok_or("Open a lane first (lane open), or run check from inside a place's folder.")?;
                (place.folder.clone(), false, place.mode.clone())
            }
        }
    };
    let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
    let checked = check::check(&folder, syncing, &mode, &data, &files)?;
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

/// Whether a sync status target is a lane: sync status names one "Lobby lane 2", and lists it first.
fn is_lane(target: &str) -> bool {
    target.rsplit_once(" lane ").is_some_and(|(_, number)| number.parse::<u8>().is_ok())
}

fn parse<T: DeserializeOwned>(args: &Args) -> Result<T, String> {
    serde_json::from_value(Value::Object(args.clone())).map_err(|error| format!("Invalid arguments: {error}"))
}

/// `settled`, waiting right away on a gated action (a cloud call, a place or app change) that waits or
/// runs, so most approvals and actions settle within the one call that asked.
fn waited(session: &Session, reply: ActionReply) -> Result<String, String> {
    match reply {
        ActionReply::Pending { approval } | ActionReply::Running { approval } => {
            settled(session.call(&WaitApproval { approval })?)
        }
        reply => settled(reply),
    }
}

/// A gated action's result; a refusal is a tool error, and still waiting says to call wait. A place
/// change answers a sentence, while cloud results are JSON objects.
fn settled(reply: ActionReply) -> Result<String, String> {
    match reply {
        ActionReply::Done { result: Value::String(done), .. } => Ok(done),
        ActionReply::Done { env, result } => Ok(format!("On {}: {result}", env.label().to_lowercase())),
        ActionReply::Denied { reason } => Err(format!("Denied: {reason}")),
        ActionReply::Pending { approval } => Ok(format!(
            "Waiting for the user to approve it in Hangar's Inbox. Call wait with approval {} to keep waiting.",
            approval.0
        )),
        ActionReply::Running { approval } => Ok(format!(
            "Still running on Roblox. Call wait with approval {} for its result; asking again would run it twice.",
            approval.0
        )),
    }
}

/// Whether to list the check tool: a project to check (without a host that syncs, one in the
/// working directory), and a luau-lsp that runs there.
pub fn can_check(session: &Session) -> bool {
    let folder = session.folder();
    let project = session.host() != HostKind::Studio || hangar_server::project_file(&folder).is_ok();
    project && check::runs_in(&folder)
}

#[cfg(test)]
mod tests {
    use hangar_control::{Divergence, StudioSync};

    use super::*;

    #[test]
    fn preview_guidance_tracks_ownership_sharing_and_actual_window_exit() {
        let cwd = Path::new("/work");
        let mut picked = Lane {
            place: "Lobby.rbxl".into(),
            lane: 0,
            folder: cwd.into(),
            studio: Studio::Shown,
            syncs: false,
            instead: None,
            built: None,
            picked: true,
            preview: None,
            shared: 0,
            held: false,
            saved: None,
            errors: Vec::new(),
        };
        let describe = |picked: &Lane| lane(cwd, Some(picked.clone()));
        assert!(describe(&picked).contains("only detaches"));
        picked.preview = Some(7);
        assert!(describe(&picked).contains("Studio 7 is your preview"));
        picked.held = true;
        assert!(describe(&picked).contains("only detach"));
        picked.studio = Studio::Closed;
        picked.saved = Some("Window stays open. Another agent still uses this Studio.".into());
        assert!(describe(&picked).starts_with("Window stays open"));
        picked.saved = Some("Preview window closed. Studio 7 exited.".into());
        assert!(describe(&picked).starts_with("Preview window closed"));
        picked.picked = false;
        picked.preview = None;
        picked.saved = Some("Your project lane is closed.".into());
        assert_eq!(describe(&picked), "Your project lane is closed.");
        assert!(lane(cwd, None).starts_with("No active lane"));
    }

    fn target(revision: u64, applied: &[Option<u64>]) -> TargetSync {
        TargetSync {
            target: "Lobby lane 1".into(),
            folder: PathBuf::from("/work/places/Lobby"),
            mode: SyncMode::Hangar,
            state: SyncState::Connected,
            port: None,
            revision,
            studios: applied.iter().map(|&applied| StudioSync { applied, problem: None }).collect(),
            errors: Vec::new(),
            log: vec!["Revision 7: 0 removed, 1 added, 0 updated".into()],
            writeback: true,
            protected: false,
            playtest_sync: false,
            one_way: false,
            diverged: Vec::new(),
            journal: Some(PathBuf::from("/data/journal/Lobby-1a2b3c4d")),
            locked_by: None,
            warning: None,
            rojo: None,
        }
    }

    /// The cloud tool's description sends agents to docs cloud, so every action must be there.
    #[test]
    fn render_offers_fullscreen_only_when_the_user_allows_it() {
        let offers = |allowed| {
            let specs = specs(HostKind::App, false, allowed);
            let render = specs.iter().find(|spec| spec["name"] == "render").unwrap();
            render["inputSchema"]["properties"].get("fullscreen").is_some()
        };
        assert!(!offers(false));
        assert!(offers(true));
    }

    #[test]
    fn docs_cloud_explains_every_cloud_action() {
        for action in cloud_actions() {
            let found = cloud_doc(action).unwrap_or_else(|error| panic!("{error}"));
            assert!(found.lines().nth(1).is_some_and(|line| line.split(':').next().unwrap().contains(action)));
        }
        assert!(cloud_doc("nope").is_err());
    }

    #[test]
    fn places_show_a_place_at_the_game_root_as_dot() {
        let place = |name: &str, folder: &str| PlaceInfo {
            name: name.into(),
            ids: hangar_control::PlaceIds { live: None, test: Some(123456) },
            folder: PathBuf::from(folder),
            mode: SyncMode::Hangar,
            sync: SyncState::Off,
            lanes: 0,
            published_lanes: name == "Arena",
        };
        let places = [place("Lobby", "/work"), place("Arena", "/work/places/Arena")];
        assert_eq!(
            super::places(Path::new("/work"), &places, false),
            "Places (folder, sync, place IDs):\n- Lobby: ., Hangar sync, test 123456\n- Arena: places/Arena, Hangar \
             sync, test 123456; its lanes start from the published place\nStart with lane open on the place you work \
             on."
        );
    }

    #[test]
    fn sync_status_is_short_when_every_studio_has_the_revision() {
        let cwd = Path::new("/work");
        assert_eq!(
            sync_status(cwd, &[target(7, &[Some(7)])], &[]),
            "Lobby lane 1 (places/Lobby): revision 7, every Studio has it\n  \
             Journal (files two-way sync overwrote): /data/journal/Lobby-1a2b3c4d"
        );
    }

    #[test]
    fn applied_revision_with_pending_conflicts_shows_the_count_and_reason() {
        let mut t = target(7, &[Some(7)]);
        t.diverged = (0..102)
            .map(|i| Divergence {
                key: format!("3:{i}"),
                kind: DivergenceKind::Differs,
                instance: format!("StarterGui/Label{i}"),
                file: Some("assets/Hud.rbxm".into()),
                detail: Some("Visible (file true, Studio false)".into()),
            })
            .collect();
        let status = sync_status(Path::new("/work"), &[t], &[]);
        assert!(status.contains("revision 7, 102 unresolved differences"));
        assert!(!status.contains("every Studio has it"));
        assert!(status.contains("3:0 differs StarterGui/Label0  assets/Hud.rbxm  Visible (file true, Studio false)"));
    }

    #[test]
    fn sync_status_names_what_is_behind_and_the_keys_resolve_takes() {
        let mut t = target(8, &[Some(7)]);
        t.state = SyncState::Serving;
        t.writeback = false;
        t.errors = vec!["src/gui/init.meta.json: unknown property Folder.Nope".into()];
        t.diverged = vec![Divergence {
            key: "3:x1".into(),
            kind: DivergenceKind::StudioOnly,
            instance: "ReplicatedStorage/Spare".into(),
            file: None,
            detail: None,
        }];
        let open = OpenStudio { bridge: 3, place_id: 0, universe_id: 0, name: "Lobby.rbxl".into(), syncs: None };
        // Hangar connects every Studio, synced or not.
        let arena = OpenStudio { bridge: 4, name: "Arena".into(), syncs: Some("Arena".into()), ..open.clone() };
        assert_eq!(
            sync_status(Path::new("/work/places/Lobby"), &[t], &[open, arena]),
            "Lobby lane 1: revision 8, 1 unresolved difference, two-way off\n  \
             Studio at revision 7\n  \
             Error: src/gui/init.meta.json: unknown property Folder.Nope\n  \
             Differs from Studio, edits there held until resolved (key, kind, instance, file):\n    \
             3:x1 studioOnly ReplicatedStorage/Spare\n  \
             Last log: Revision 7: 0 removed, 1 added, 0 updated\n\
             Connected Studios (import and lane open studio take the number):\n  \
             3 Lobby.rbxl\n  \
             4 Arena, for Arena, sync off"
        );
    }
}

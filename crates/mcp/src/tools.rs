//! Hangar MCP's tools: which ones a session lists for its host (no tool the host cannot serve), and
//! how each runs. App and sync tools are one control call each, their arguments parsed straight
//! into the call's protocol type, so schema property names match its fields. Studio tools are in
//! `studio`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use hangar_control::{
    Action, ActionReply, ActionRequest, ApprovalId, DivergenceKind, GetSkill, HostKind, Lane, LaneCall, Level,
    ListPlaces, ListSkills, ListStudios, LuauContext, OpenPlace, OpenStudio, PlaceChange, PlaceInfo, PlaceSync,
    RojoPluginState, RunLuau, SetTask, Setup, SetupInfo, Studio, StudioTool, SyncCall, SyncLog, SyncMode, SyncReply,
    SyncState, TargetSync, WaitApproval, studio_lines,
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

/// Which hosts list a tool.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Offered {
    /// Every host: Studio and sync tools (sync offers what the host serves, see `sync_actions`).
    All,
    /// The app alone: the task, lanes, Open Cloud, skills.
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

const CONTEXT: &str = "server: a playtest's server; client: one of its clients";

/// Every tool with who offers it, in the order agents see them.
fn all() -> Vec<(Offered, Value)> {
    let context = json!({"type": "string", "enum": ["edit", "server", "client"], "description": CONTEXT});
    let player = json!({"type": "string", "description": "For client: whose; default the first"});
    vec![
        (
            Offered::App,
            json!({
                "name": "task",
                "description": "Lists your work in Hangar, which shows you once you name a task. title names or \
                    renames the current task, or starts the next once one is finished; goal says what done looks \
                    like, and the user sees it under the title. outcome finishes it. Without title or outcome: \
                    your task and the others running in the game.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "title": {"type": "string", "description": "A few words"},
                    "goal": {"type": "string", "description": "What done looks like, in a sentence"},
                    "outcome": {"type": "string", "enum": ["done", "failed"]},
                    "summary": {"type": "string", "description": "With outcome: what you did, or why it failed"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "places",
                "description": "The game's places: live and test place IDs, project folder, sync mode and state, \
                    lanes in use; outside every game folder, the games you can name with game, and the Studios \
                    connected to Hangar, which lane open picks from. \
                    open opens a place in a Studio the user sees: one of the game's by name, as Open in Studio in \
                    Hangar does (it answers once that Studio is connected, synced or not), or any published place \
                    by place_id, and with version a saved version of either; or a new temporary baseplate, or a \
                    place file in your working directory. Nothing syncs the last four. For your own work, use lane \
                    open. add adds a place to the game by name, with its place_id in env's experience, and \
                    live_universe or test_universe for an experience the game lacks; link gives an existing place \
                    those IDs where it lacks them. Both may wait for the user to approve them in Hangar. An added \
                    place syncs with the user's default tool (Hangar sync, which reads Rojo projects, unless they \
                    changed it), or Argon when its toolchain file lists Argon.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["list", "open", "add", "link"], "description": "Omit to list"},
                    "place": {"type": "string", "description": "For open and link: one of the game's places"},
                    "place_id": {"type": "integer", "minimum": 1, "description": "For open: any published place. \
                        For add and link: the place's ID in env's experience"},
                    "env": {"type": "string", "enum": ["live", "test"], "description": "For add and link, with \
                        place_id"},
                    "name": {"type": "string", "description": "For add: unique in the game"},
                    "folder": {"type": "string", "description": "For add: its project folder, relative to your \
                        working directory; default the game folder"},
                    "live_universe": {"type": "integer", "minimum": 1, "description": "For add and link: the \
                        game's live experience, when it has none"},
                    "test_universe": {"type": "integer", "minimum": 1, "description": "For add and link: the \
                        game's test experience, when it has none"},
                    "version": {"type": "integer", "minimum": 1,
                        "description": "For open: a saved version, as numbered in the place's version history"},
                    "baseplate": {"type": "boolean", "description": "For open: a new baseplate"},
                    "file": {"type": "string", "description": "For open: an .rbxl or .rbxlx, relative to your \
                        working directory"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "lane",
                "description": "Where you work on a place. In the game folder itself, open gives you the place's own \
                    Studio, the user's, opening it if needed; otherwise your lane: the place's folder in your working \
                    copy, synced into a Studio of its own: a place built from the files or, where places says its \
                    lanes start from the published place, a copy of that place with the files served in. Sessions \
                    in one working copy share it; separate true gives you a Studio of your own. open gives the \
                    folder; edit files there; open again to change hidden or \
                    keep_cursor. studio puts you in another open Studio instead, such as a baseplate. Outside every \
                    game folder, game names the game whose places you open, as if from its folder (with one game in \
                    Hangar you get it unnamed); without it, open puts you in a Studio connected to Hangar, by studio \
                    or place (its name or place ID). \
                    close closes a lane's Studio, ending its playtest first and saving to .hangar/unsaved the \
                    instances there that no file holds and Terrain once it changed. It closes only when \
                    every edit there is accounted for (written to a file by two-way sync, saved so, or overwritten \
                    by the files): when saving fails, a service's property or attribute was changed (set it in the \
                    project so it syncs), an edit the files do not hold (make it in the files; one made while \
                    two-way sync was off goes once it is on), or a published lane's own \
                    instances were edited, it stays open naming the first, unless discard. Rojo, Argon and \
                    unsynced lanes alike (with Rojo, sync rojo pull takes an edit to the files); a lane a custom \
                    command syncs closes saving nothing. On an older bridge \
                    build it closes on what that build can check, and the reply says what it could not. The reply \
                    names the lane's journal when it keeps a file \
                    two-way sync deleted. The place's own stays open. Playtests \
                    leave the user's cursor alone while its Studio is hidden; keep_cursor true does so in a shown \
                    one too, so mouse lock never grabs the user's mouse. \
                    save saves the place in your Studio as File > Save does, through Roblox's Studio MCP, and never \
                    publishes: a place from Roblox as a new version, a place file to its file, once that Studio \
                    has your file edits. A lane's place is built again from the files on every open, so it has \
                    nothing to save.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["open", "close", "save"]},
                    "place": {"type": "string", "description": "For open: one of the game's places, not needed when it \
                        has one; outside every game without game, a connected Studio's place name or ID"},
                    "separate": {"type": "boolean", "description": "For open: a lane only you use, a Studio of your \
                        own built from your files, even in the game folder"},
                    "studio": {"type": "integer", "minimum": 1, "description": "For open, instead of place: an open \
                        Studio by its number in sync status, such as a baseplate or a place file"},
                    "hidden": {"type": "boolean", "description": "For open: a lane's Studio without a window. Omit \
                        to show it. The user's setting can overrule it."},
                    "keep_cursor": {"type": "boolean", "description": "For open: playtests leave the user's cursor \
                        alone, hidden or shown. Omit to keep it only while hidden. The user's setting can overrule \
                        it."},
                    "discard": {"type": "boolean", "description": "For close: close the Studio even when Hangar \
                        cannot save what lives only there, losing it (what it can save is still saved). Only on \
                        purpose, after instance save keeps what matters."},
                    "notes": {"type": "string", "description": "For save: a title for this version in the place's \
                        version history, only when the user asked to label it"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "run_luau",
                "description": "Run Luau in Studio with plugin permissions; returns what it returns (Roblox values \
                    as text, an instance as its path) and prints. Hangar stops code still running after timeout \
                    seconds, in a client too. Code that never yields freezes Studio for as long as it runs; start \
                    longer work with task.spawn and read how it goes in later calls. \
                    Where Hangar syncs the place with two-way sync on, edits to synced instances are written to \
                    their files; elsewhere they live only in Studio. In a playtest, game true runs it among the \
                    game's own scripts instead: require gives the modules they hold, with their current state, \
                    without plugin permissions.",
                "inputSchema": {"type": "object", "required": ["code"], "additionalProperties": false, "properties": {
                    "code": {"type": "string"},
                    "context": context,
                    "player": player,
                    "game": {"type": "boolean", "description": "Server or client: run among the game's scripts"},
                    "timeout": {"type": "integer", "minimum": 1, "maximum": 600, "description": "Seconds before \
                        Hangar stops it; default 60"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "tree",
                "description": "Instances as a tree: name, class, the file a synced one comes from. Siblings with \
                    the same name and class show once with a count; a name siblings share shows the Name[n] a path \
                    takes. Without path: the main services.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "path": {"type": "string", "description": "Workspace/Map"},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Default 2"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Default 200"},
                    "context": context,
                    "player": player}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "search",
                "description": "Find instances by name (part, any case), class (IsA), CollectionService tag, \
                    attribute (has it) or script source (shows matching lines), in the main services or under a \
                    path. source matches a line as exact text, any_case, or a Lua pattern (match).",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "name": {"type": "string"},
                    "class": {"type": "string", "description": "BasePart finds every part"},
                    "tag": {"type": "string"},
                    "attribute": {"type": "string", "description": "An attribute's name"},
                    "source": {"type": "string"},
                    "match": {"type": "string", "enum": ["exact", "any_case", "pattern"], "description": "For \
                        source; default exact"},
                    "under": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Default 50"},
                    "context": context,
                    "player": player}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "inspect",
                "description": "One instance: properties that differ from a new one's (or those named), attributes, \
                    tags, children, file. Values come in the form instance set takes. path game: the place's \
                    identity (place, game and creator IDs, version) and main settings.",
                "inputSchema": {"type": "object", "required": ["path"], "additionalProperties": false, "properties": {
                    "path": {"type": "string"},
                    "properties": {"type": "array", "items": {"type": "string"}},
                    "context": context,
                    "player": player}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "instance",
                "description": "Change instances in Studio, one undo step per call. set: properties (null clears \
                    a reference such as PrimaryPart), attributes (null removes) and tags (the whole list) on path or \
                    paths. create: class under parent, with name, properties, attributes, tags, source and children \
                    (each the same shape). delete: path or paths. clone: path into parent (its own when omitted). \
                    move: path or paths into parent. save: path or paths to file, a .rbxm or .rbxmx in your working \
                    directory, up to about 22 MB of model. load: file's instances under parent, up to 32 MB. ops: \
                    several of these, each {action, ...}, in \
                    order, all or nothing; a save among them runs on its own, between the ops around it. Where \
                    Hangar syncs the place with two-way sync on, changes to synced instances are written to their \
                    files (never roblox-ts output: edit its .ts sources); one made under $ignoreUnknownInstances \
                    stays in Studio only, as in Rojo; under Rojo or Argon \
                    they stay in Studio until the next sync of their file. Siblings \
                    sharing a name are Door[1], Door[2] in Studio's order; a change refuses a name siblings share \
                    without one. In a path, a / or \\ in a name is escaped with \\, as in StarterGui/Hud/HP\\/MP.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["set", "create", "delete", "clone", "move", "save", "load"]},
                    "path": {"type": "string"},
                    "paths": {"type": "array", "items": {"type": "string"}},
                    "parent": {"type": "string"},
                    "class": {"type": "string"},
                    "name": {"type": "string"},
                    "properties": {"type": "object", "description": "{\"Anchored\": true, \"Color\": \"#FF8800\", \
                        \"Size\": [4, 1, 2], \"Position\": [0.5, 0, 0.5, -20], \"Material\": \"Neon\"}: a UDim2 is \
                        [xScale, xOffset, yScale, yOffset], a ref is a path, Faces and Axes are lists of names \
                        ([\"Top\", \"Front\"]); inspect shows each type's form"},
                    "attributes": {"type": "object"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "source": {"type": "string"},
                    "children": {"type": "array", "items": {"type": "object"}},
                    "ops": {"type": "array", "items": {"type": "object"}},
                    "file": {"type": "string", "description": "For save and load: .rbxm or .rbxmx, relative to your \
                        working directory, or a full path in the folder you started in or the system's temp folder"},
                    "context": context,
                    "player": player}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "script",
                "description": "Read or change a script. read: numbered lines (from, to). write: the whole source. \
                    replace: old with new (old must match once, or pass all). lines: replace lines start to end with \
                    text. insert: text before line (one past the last appends). delete: lines start to end. \
                    find_replace: find in every script (under, class, match as search) and put replace there, \
                    %1 a pattern's capture; preview lists the changes first. A script synced from a Luau file \
                    (by Hangar, Rojo or Argon) is changed in that file; any other in Studio. A file outside your \
                    folder (another game's) is never changed. read gives the script's version; an edit given that \
                    version is refused if the script changed since, and any edit is refused if it changed while \
                    being made.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false,
                    "properties": {
                        "action": {"type": "string", "enum":
                            ["read", "write", "replace", "lines", "insert", "delete", "find_replace"]},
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
                        "preview": {"type": "boolean"},
                        "version": {"type": "string", "description": "For edits: the version read gave"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "selection",
                "description": "What is selected in Studio, with each synced instance's file. set: select paths, or \
                    what a project file makes (file, from your working directory).",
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
                "description": "An image of the viewport of the Studio you work in, also saved as a file. Edit mode \
                    (default): framed on what is at instance (a part, a model, or a folder of parts), or what the \
                    camera sees, with StarterGui's GUIs over it. A Studio that stopped drawing is an error, not an \
                    old frame. context client: what a playtest's player sees, GUIs included; in multiplayer, player \
                    picks whose, and Studio asks the user once to let Hangar's plugin take screenshots. Input then \
                    takes positions in this image. Roblox's capture leaves out BillboardGuis and SurfaceGuis. An \
                    image is no wider than Studio's viewport; the reply says so, and whether Studio had your latest \
                    file edits. \
                    devices: one image per simulated device (at most 6), then the device goes back; in Edit mode \
                    each takes its device's shape, in a client the window's. seconds: motion (an animation, a \
                    cutscene) as one storyboard image, frames captures spread evenly over that long, left to right \
                    then top to bottom, with each frame's time in the reply. \
                    video (Windows): record the Studio window's viewport (a solo playtest's too) for seconds \
                    (default 5) to an MP4 at 30 fps; the reply gives its path and size, with a storyboard of frames \
                    of it. A hidden lane's window can't be recorded: show it, or use a storyboard.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "instance": {"type": "string"},
                    "width": {"type": "integer", "minimum": 16, "maximum": 1600, "description": "Default 768; a \
                        storyboard's whole width, default 1200"},
                    "context": {"type": "string", "enum": ["edit", "client"], "description": "Default edit"},
                    "player": player,
                    "format": {"type": "string", "enum": ["png", "jpeg"], "description": "Default png"},
                    "quality": {"type": "integer", "minimum": 1, "maximum": 100, "description": "JPEG; default 90"},
                    "devices": {"type": "array", "maxItems": 6, "items": {}, "description": "Each a device id \
                        (playtest simulate or an unknown id's error lists them; phone, tablet, desktop and \
                        console pick a common one) or {id, orientation (landscape, \
                        portrait or a ScreenOrientation), resolution: [w, h] for any size, density, scaling, label}"},
                    "seconds": {"type": "number", "minimum": 0.1, "maximum": 30, "description": "A storyboard over \
                        this long, or a video's length"},
                    "frames": {"type": "integer", "minimum": 2, "maximum": 16, "description": "For seconds and \
                        video; default 9"},
                    "video": {"type": "boolean", "description": "Record an MP4 (Windows)"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "playtest",
                "description": "run: start a playtest, wait until its players have joined and spawned (45 s at \
                    most), wait seconds more, run code in its server and client_code in each client, stop it, and \
                    return what each returned and printed and the playtest's Output, its first warnings and errors \
                    too when more came than fit. start waits for its players \
                    too, and leaves it running until stop; tools then take context server or client. \
                    players 0 runs the server only; 1 is solo; 2 to 8 start a server and that many clients. args: \
                    what game scripts read with StudioTestService:GetTestArgs(); value: what the playtest returns as \
                    Hangar stops it. A game that ends the playtest itself (EndTest) ends a run early, and run returns \
                    what it ended with. status: its players, also of a playtest the user started. add: more \
                    players. leave: player's client leaves. simulate: a device or network in a client until the \
                    playtest stops, or a device in Edit until device off; neither lists the device ids.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["run", "start", "stop", "status", "add", "leave", "simulate"]},
                    "players": {"type": "integer", "minimum": 0, "maximum": 8, "description": "For run, start and \
                        add (1 to 8); default 1"},
                    "seconds": {"type": "integer", "minimum": 0, "maximum": 60, "description": "For run: after the \
                        players load; default 0"},
                    "code": {"type": "string", "description": "For run: Luau for the server"},
                    "client_code": {"type": "string", "description": "For run: Luau for each client"},
                    "game": {"type": "boolean", "description": "For run: run code and client_code among the game's \
                        scripts, as run_luau game does, so require gives the modules they hold"},
                    "timeout": {"type": "integer", "minimum": 1, "maximum": 600, "description": "For run: seconds \
                        code and client_code may each run, as run_luau's; default 60"},
                    "args": {"description": "For run and start"},
                    "value": {"description": "For run and stop"},
                    "player": {"type": "string", "description": "For leave and simulate: whose client; all for \
                        every client (simulate)"},
                    "context": {"type": "string", "enum": ["edit", "client"], "description": "For simulate; \
                        default client"},
                    "device": {"description": "For simulate: a device id (or phone, tablet, desktop, console), \
                        off (as before), or {id, orientation (landscape, portrait or a ScreenOrientation), \
                        resolution: [w, h], density, scaling}"},
                    "network": {"description": "For simulate: great, good, poor, off or false (no delay, jitter \
                        or loss), or {InboundNetworkMinDelayMs, OutboundNetworkMinDelayMs, InboundNetworkJitterMs, \
                        OutboundNetworkJitterMs, InboundNetworkLossPercent, OutboundNetworkLossPercent}"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "input",
                "description": "Input in a playtest's client, as from its keyboard and mouse; the user's cursor \
                    never moves. key: tap key (held hold seconds). key_down, key_up. text: type into the focused \
                    TextBox. click, mouse_down, mouse_up: button at x, y. move: the mouse to x, y. scroll: wheel \
                    notches at x, y. x and y are pixels in this client's last render without devices; \
                    viewport pixels before one. walk: the character to [x, y, z], or along direction [x, z] for \
                    seconds, holding W, A, S and D as a player would, so the game's own movement applies. A press \
                    of a key or button already down releases it first. Roblox's own UI keeps Escape, and the \
                    number keys while the default Backpack hotbar is on; input cannot press those.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum":
                        ["key", "key_down", "key_up", "text", "click", "mouse_down", "mouse_up", "move", "scroll", "walk"]},
                    "key": {"type": "string", "description": "A KeyCode name: W, Space, E, LeftShift, Return"},
                    "hold": {"type": "number", "minimum": 0, "maximum": 10, "description": "Default 0.1"},
                    "text": {"type": "string"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "button": {"type": "string", "enum": ["left", "right", "middle"]},
                    "wheel": {"type": "number"},
                    "to": {"type": "array", "items": {"type": "number"}},
                    "direction": {"type": "array", "items": {"type": "number"}},
                    "seconds": {"type": "number", "minimum": 0, "maximum": 30},
                    "player": player}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "profile",
                "description": "Measure a playtest or Studio. script: sample Luau for seconds in the server or a \
                    client and list the functions taking the most time (file also saves the raw profile JSON). \
                    memory: MB by memory tag. scene: what the scene costs (SceneAnalysisService, a Studio beta), mode \
                    one part or all. microprofiler: record the engine's CPU timings with Studio's MicroProfiler for \
                    seconds (at most 10) and list frame times and the scopes taking the most time; Studio and a solo \
                    playtest are one capture, while a multiplayer test's server and each client are their own. The \
                    capture is saved, and dump reads it again, as it reads a .gprx Studio's MicroProfiler dumped.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["script", "memory", "scene", "microprofiler"]},
                    "context": context,
                    "player": player,
                    "seconds": {"type": "number", "minimum": 0.1, "maximum": 15, "description": "Default 1"},
                    "frequency": {"type": "integer", "minimum": 1, "maximum": 10000, "description": "Samples per \
                        second; default 1000"},
                    "filter": {"type": "string", "description": "Only functions whose name or source holds it \
                        (microprofiler: scopes whose name or group does)"},
                    "top": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Default 20 (script, \
                        microprofiler), 10 (scene)"},
                    "native": {"type": "boolean", "description": "Include native frames"},
                    "plugin": {"type": "boolean", "description": "Include frames of plugins and Roblox's core scripts"},
                    "file": {"type": "string", "description": "For script: save the raw profile here, relative to \
                        your working directory, or a full path in the folder you started in or the system's temp \
                        folder"},
                    "dump": {"type": "string", "description": "For microprofiler: read this capture instead, a .gprx \
                        where file may be or one Hangar saved"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "For memory"},
                    "mode": {"type": "string", "enum":
                        ["all", "instances", "scripts", "unparented", "triangles", "animations", "audio"]}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "breakpoint",
                "description": "Breakpoints and logpoints in Studio's debugger (its Luau API is a Studio beta). set: \
                    at path's line, with condition. It goes on unless pause is true, which holds the playtest until \
                    someone resumes it in Studio, so never pause in a hidden Studio. log makes it a logpoint that \
                    prints its Luau expressions. remove: path, line. clear: the ones you set in that context (all: \
                    every one). list: the ones you set in that context.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum": ["set", "remove", "clear", "list"]},
                    "path": {"type": "string"},
                    "line": {"type": "integer", "minimum": 1},
                    "condition": {"type": "string"},
                    "log": {"type": "string"},
                    "pause": {"type": "boolean"},
                    "all": {"type": "boolean"},
                    "context": context,
                    "player": player}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "asset",
                "description": "The Creator Store. search: by query, type, sort; roblox only Roblox's own. details: \
                    one asset. thumbnail: its image. preview: its tree and every script in it, without inserting. \
                    insert: under parent (Workspace), at position; its scripts are taken out unless keep, and named \
                    either way. generate: a model from prompt (or an image asset) with Roblox's generation.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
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
                    "studs": {"type": "array", "items": {"type": "number"}, "description": "For generate: [x, y, z]"},
                    "triangles": {"type": "integer", "minimum": 1},
                    "textures": {"type": "boolean"},
                    "context": context}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "studio_output",
                "description": "Studio's Output (Edit, playtest server and clients) since your last read, oldest \
                    first; once a playtest prints, each run of lines starts with [edit], [server] or [client]. \
                    Warnings and errors are kept longer than other lines, so level error finds the first ones \
                    even after a game printed a lot. Lines other Studio plugins print (each Studio loads the \
                    user's plugins) are left out and counted; plugins true keeps them.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "all": {"type": "boolean", "description": "Everything kept, not just new lines"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Default 200, the newest"},
                    "level": {"type": "string", "enum": ["output", "info", "warning", "error"], "description": "Only \
                        lines at least this severe; default output, every line"},
                    "plugins": {"type": "boolean", "description": "Also lines other plugins printed"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "sync",
                "description": "Hangar Sync between your files and Studio. status: each target (folder, mode, \
                    revision, each Studio's applied revision, files that failed to load, last log, writeback on or \
                    off, divergences, journal) and the Studios import can read. resolve: settle divergences by key \
                    (none for all, where studio leaves files-only ones listed), keep files or studio. build: a .rbxl \
                    of the project at path. import: a project in \
                    path (an empty folder) from a Studio listed by status. rojo: for a lane that syncs with Rojo, \
                    where Studio edits reach files only with a pull. log: the whole log of your lane's sync, or a \
                    place's, with a Rojo, Argon or custom server's own output, to see why it failed. start and \
                    stop: a place's own sync, as the user's tray does, never a protected place's.",
                "inputSchema": {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {
                    "action": {"type": "string", "enum":
                        ["status", "resolve", "build", "import", "rojo", "log", "start", "stop"]},
                    "rojo": {"type": "string", "enum":
                        ["connect", "disconnect", "accept", "abort", "pull", "restore"],
                        "description": "For rojo. accept or abort answers Rojo's first sync. pull writes what Studio \
                            has to the files: Studio wins, so preview first. restore puts back a backup of what Rojo \
                            removed from Studio"},
                    "preview": {"type": "boolean", "description": "For pull: only list the files"},
                    "backup": {"type": "string", "description": "For restore: an id from status; the newest if \
                        omitted"},
                    "path": {"type": "string", "description": "Relative to your working directory"},
                    "place": {"type": "string", "description": "For build, log, start and stop in Hangar; omit for \
                        your lane's"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 2000,
                        "description": "For log: the newest lines; default 200"},
                    "keys": {"type": "array", "items": {"type": "string"}},
                    "keep": {"type": "string", "enum": ["files", "studio"]},
                    "studio": {"type": "integer", "description": "For import: a bridge id from status"},
                    "name": {"type": "string", "description": "For import; default the folder's"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "check",
                "description": "Type check the project with luau-lsp, its sourcemap and Roblox's API types. Returns \
                    file:line:column kind: message. Listed only while luau-lsp runs in the project folder.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "files": {"type": "array", "items": {"type": "string"},
                        "description": "Relative to the project folder; omit for all"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "docs",
                "description": "Roblox's engine reference, as Roblox publishes it: a class, datatype, enum, library \
                    or global (Part, Vector3, Enum.Material, math), one member (Part.Anchored, \
                    BasePart:ApplyImpulse, Vector3.Lerp, Enum.Material.Neon, print), or a section of a page. Names \
                    match in any case; an inherited member is read from the class that has it. Long pages are cut, \
                    with their sections listed.",
                "inputSchema": {"type": "object", "required": ["name"], "additionalProperties": false, "properties": {
                    "name": {"type": "string"},
                    "section": {"type": "string", "description": "A page's section: Description, Properties, \
                        Methods, Events, Code Samples, Items..."}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "setup",
                "description": "What Hangar needs on this computer: the Studio plugin (bridge) installed and its \
                    version, Hangar's Rojo plugin, and whether Roblox Studio is installed. install installs or \
                    updates the bridge, as Update bridge in Hangar does; open Studios reload it. Use it \
                    when Studio cannot reach Hangar.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "install": {"type": "boolean", "description": "Install or update the bridge first"}}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "cloud",
                "description": "An Open Cloud action on one of the game's experiences. The game's rules allow, \
                    deny, or ask the user, so this may wait. Each param says which actions take it. \
                    read_datastore: no datastore lists the stores, no entry lists a store's entries, else one entry \
                    (at revision, or its revisions). write_datastore keeps an entry's users and attributes unless \
                    given; delete_entry deletes one, even if it changed since you read it; increment_entry adds to \
                    a number. ordered true makes these four work on an OrderedDataStore (whole-number values, \
                    listed by value). delete_datastore deletes a whole store, which undelete_datastore brings back \
                    within 30 days; snapshot_datastores keeps today's data before a migration. read_memory, \
                    write_memory and delete_memory work on a MemoryStore sorted map; queue_add, queue_read and \
                    queue_discard on a queue (items read stay hidden, then come back unless discarded); \
                    flush_memory deletes every map and queue. publish replaces the whole place with a build of \
                    your working copy's files alone: anything kept only in the published place (map, terrain, \
                    lighting, UI made in Studio) is lost, so it needs replace true. restart_servers moves players on \
                    servers of older versions to the latest. place_versions lists a place's versions. \
                    upload_asset makes an asset from a file; update_asset renames one or uploads a model's new \
                    version; get_asset and asset_versions read one; rollback_asset, archive_asset and \
                    restore_asset change which version loads or whether any does. grant_asset lets this experience \
                    use assets, such as audio or a mesh owned by another account or group the key can share from, \
                    for good. list_, get_, create_ and edit_ product or pass manage developer products and game \
                    passes; list_badges and edit_badge, badges. read_settings and edit_settings: the experience's \
                    settings, and a place's (name, description, server_size; the root place's name and description \
                    are the experience's). list_secrets, set_secret and delete_secret: the secrets the servers read \
                    with HttpService:GetSecret. read_bans, ban_user and unban_user: who may not join. \
                    publish_message reaches the live servers' MessagingService. Long actions keep running in \
                    Hangar: when one is still running or waiting, call wait; never ask again, which would run it \
                    twice.",
                "inputSchema": {"type": "object", "required": ["action"],
                    "additionalProperties": false,
                    "properties": {
                        "action": {"type": "string", "enum": cloud_actions()},
                        "env": {"type": "string", "enum": ["live", "test"], "description": "Omit for the game's test \
                            experience, or its only one; changing a live-only game needs live. Uploads belong to \
                            no experience: env only picks the rule"},
                        "params": cloud_params()}},
            }),
        ),
        (
            Offered::App,
            json!({
                "name": "wait",
                "description": "Keep waiting for a cloud action or place change reported as waiting or running. \
                    Without approval, wait for Hangar itself, such as after the user quit it: it answers once \
                    Hangar is back, so you carry on without asking again.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "approval": {"type": "integer"},
                    "seconds": {"type": "integer", "minimum": 1, "maximum": 600,
                        "description": "Without approval: how long to wait for Hangar; default 45"}}},
            }),
        ),
        (
            Offered::All,
            json!({
                "name": "skill",
                "description": "Read a skill by name. Without name: the game's skills, then the skills built into \
                    the user's Roblox Studio Assistant (rbx-...).",
                "inputSchema": {"type": "object", "additionalProperties": false,
                    "properties": {"name": {"type": "string"}}},
            }),
        ),
    ]
}

/// Every action the cloud tool takes, in the order its rules list them.
fn cloud_actions() -> Vec<&'static str> {
    Action::ALL.iter().flat_map(|action| action.calls().iter().copied()).collect()
}

/// The cloud tool's params: one flat object, each field naming the actions that take it, since
/// MCP clients differ in how much JSON Schema they read.
fn cloud_params() -> Value {
    let string = |description: &str| json!({"type": "string", "description": description});
    let integer = |description: &str| json!({"type": "integer", "minimum": 0, "description": description});
    let integer_signed = |description: &str| json!({"type": "integer", "description": description});
    let boolean = |description: &str| json!({"type": "boolean", "description": description});
    let link =
        json!({"type": ["object", "null"], "properties": {"title": {"type": "string"}, "uri": {"type": "string"}}});
    json!({"type": "object", "additionalProperties": false, "description": "The action's fields", "properties": {
        "datastore": string("read_datastore, write_datastore, delete_entry, increment_entry, delete_datastore, \
            undelete_datastore"),
        "entry": string("read_datastore, write_datastore, delete_entry, increment_entry: the entry's key. \
            read_memory, write_memory, delete_memory: the item's key"),
        "scope": string("Datastore actions; default global, - lists every scope's entries"),
        "ordered": boolean("read_datastore, write_datastore, delete_entry, increment_entry: an OrderedDataStore"),
        "descending": boolean("read_datastore with ordered, read_memory lists: highest first"),
        "amount": integer_signed("increment_entry: added to the number, negative subtracts"),
        "map": string("read_memory, write_memory, delete_memory: the sorted map"),
        "queue": string("queue_add, queue_read, queue_discard"),
        "ttl_secs": {"type": "integer", "minimum": 1, "maximum": 3_888_000,
            "description": "write_memory (required), queue_add: how long the item lives, at most 45 days"},
        "sort_key": {"type": ["string", "number"], "description": "write_memory: sorted before the item's key"},
        "priority": {"type": "number", "description": "queue_add: higher goes nearer the front"},
        "count": {"type": "integer", "minimum": 1, "maximum": 100, "description": "queue_read: default 1"},
        "invisible_secs": integer("queue_read: how long read items stay hidden from other readers; default 30"),
        "read_id": string("queue_discard: the id queue_read gave"),
        "prefix": string("read_datastore lists: names starting with this"),
        "page_token": string("Lists: the next page, from the previous reply (next_page_token, or nextCursor for \
            place_versions)"),
        "revision": string("read_datastore: the entry as it was then, a revision from revisions"),
        "revisions": boolean("read_datastore: list the entry's revisions, newest first"),
        "value": {"description": "write_datastore: the entry's new value, any JSON (a whole number when ordered). \
            write_memory, queue_add: any JSON. set_secret: the secret, a string"},
        "users": {"type": "array", "items": {"type": ["integer", "string"]},
            "description": "write_datastore: user IDs, as numbers or users/123"},
        "attributes": {"type": "object", "description": "write_datastore"},
        "etag": string("write_datastore: the etag read_datastore gave; the write fails if the entry changed since. \
            Pass it when you edit what you read"),
        "place": string("publish, execute_luau: one of the game's places. read_settings, edit_settings: the place \
            whose name, description and server_size; default the root place. place_versions: default the root \
            place. restart_servers: default every place"),
        "version_type": {"type": "string", "enum": ["published", "saved"],
            "description": "publish: saved keeps the new version unpublished; default published"},
        "replace": boolean("publish: true confirms the place becomes only what your files hold. Only for places \
            whose files hold everything, map included; Roblox also skips unions, SurfaceAppearance and \
            Editable instances, so publish those from Studio"),
        "bleed_off_minutes": {"type": "integer", "minimum": 1, "maximum": 60,
            "description": "restart_servers: stop matchmaking at once but keep old servers up this long; default \
            restart them now"},
        "code": string("execute_luau"),
        "version": integer("execute_luau: a place version; default the latest. rollback_asset: the version to \
            make the latest again"),
        "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 300, "description": "execute_luau; default 300"},
        "file": string("upload_asset, update_asset (a model's new version): relative to your working directory; \
            the format comes from its extension"),
        "type": {"type": "string", "enum": ["image", "decal", "audio", "model", "animation", "video"],
            "description": "upload_asset: image for textures and UI (a decal ID is not an image ID)"},
        "group": integer("upload_asset: the owning group; default the key's owner, its group for a group's key"),
        "asset": integer("update_asset, get_asset, asset_versions, rollback_asset, archive_asset, restore_asset"),
        "assets": {"type": "array", "items": {"type": "integer", "minimum": 0},
            "description": "grant_asset: the asset IDs this experience may use, for good"},
        "product": integer("get_product, edit_product: its ID"),
        "pass": integer("get_pass, edit_pass: its ID"),
        "badge": integer("edit_badge: its ID"),
        "enabled": boolean("edit_badge: whether players can earn it"),
        "name": string("upload_asset, update_asset, create_ and edit_ product or pass, edit_badge, edit_settings \
            (the place's name)"),
        "description": string("upload_asset, update_asset, create_ and edit_ product or pass, edit_badge, \
            edit_settings (the place's)"),
        "price": integer("create_ and edit_ product or pass: in Robux"),
        "for_sale": boolean("create_ and edit_ product or pass"),
        "managed_pricing": boolean("create_ and edit_ product or pass: Roblox's price optimization sets the price"),
        "icon": string("create_ and edit_ product or pass: a .png, .jpg or .bmp, relative to your working directory"),
        "server_size": {"type": "integer", "minimum": 1, "description": "edit_settings: the place's players per server"},
        "voice_chat": boolean("edit_settings"),
        "private_server_price": integer("edit_settings: private servers on, at this price in Robux. Changing the \
            price cancels every private server subscription"),
        "private_servers": boolean("edit_settings: false turns private servers off and shuts down every active one"),
        "devices": {"type": "object", "description": "edit_settings: devices players may join from, on or off",
            "additionalProperties": false, "properties": {
                "desktop": {"type": "boolean"}, "mobile": {"type": "boolean"}, "tablet": {"type": "boolean"},
                "console": {"type": "boolean"}, "vr": {"type": "boolean"}}},
        "social_links": {"type": "object", "description": "edit_settings: {title, uri} sets a link, null removes it",
            "additionalProperties": false, "properties": {
                "facebook": link, "twitter": link, "youtube": link, "twitch": link, "discord": link,
                "roblox_group": link, "guilded": link}},
        "topic": string("publish_message: at most 80 characters"),
        "message": string("publish_message: at most 1 kB"),
        "user": {"type": ["integer", "string"], "description": "read_bans (one player's ban, or with logs their \
            log), ban_user, unban_user: a user ID or users/123"},
        "logs": boolean("read_bans: who banned and unbanned whom, newest first"),
        "display_reason": string("ban_user: what the player sees, at most 400 characters"),
        "private_reason": string("ban_user: what moderators see; default display_reason"),
        "duration_secs": integer("ban_user: default until lifted"),
        "exclude_alts": boolean("ban_user: leave the player's other accounts unbanned"),
        "secret": string("set_secret, delete_secret: its ID, letters, digits and underscores"),
        "domain": string("set_secret: where the servers may send it, *.example.com or * for anywhere; default \
            nowhere for a new secret, as it was for one already set")}})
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
const OWNED: [&str; 16] = [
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
const NAMES_GAME: [&str; 3] = ["task", "places", "lane"];

/// The tools/list entries for `host`. `check` lists the check tool: luau-lsp is there, and so is a
/// project.
pub fn specs(host: HostKind, check: bool) -> Vec<Value> {
    let owner = json!({"type": "string", "maxLength": hangar_control::MAX_OWNER, "pattern": "^[A-Za-z0-9_-]+$",
        "description": "Yours alone when you share this connection with other agents (subagents): a short key such \
            as your name. lane open with separate true gives each owner a lane of its own, and every call that \
            passes it works there."});
    let game = json!({"type": "string", "description": "Outside every game folder: the game to work on, by its \
        name as places lists it. You then work in it as if from its folder (the files tools take are in it), and so \
        does every agent sharing this connection; naming another switches once your lanes are closed and no other \
        call is running."});
    all()
        .into_iter()
        .filter(|(offered, spec)| offered.by(host) && (check || spec["name"] != "check"))
        .map(|(_, mut spec)| {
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
    Set {
        #[serde(default)]
        paths: Option<Vec<String>>,
        #[serde(default)]
        file: Option<PathBuf>,
    },
}

#[derive(Deserialize)]
struct OutputArgs {
    #[serde(default)]
    all: bool,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    level: Option<Level>,
    #[serde(default)]
    plugins: bool,
}

#[derive(Deserialize)]
struct WaitArgs {
    #[serde(default)]
    approval: Option<ApprovalId>,
    #[serde(default)]
    seconds: Option<u64>,
}

#[derive(Deserialize)]
struct DocsArgs {
    name: String,
    #[serde(default)]
    section: Option<String>,
}

#[derive(Deserialize)]
struct CheckArgs {
    #[serde(default)]
    files: Vec<PathBuf>,
}

/// Runs a tool the session's host offers; the reply is the agent's result. Its `owner`, when it
/// has one, goes with every call it makes (see `hangar_control::owner`).
pub fn run(session: &Session, name: &str, args: &Args) -> Result<Reply, String> {
    let host = session.host();
    let offered = all().into_iter().find(|(_, spec)| spec["name"] == name).map(|(offered, _)| offered);
    if !offered.is_some_and(|offered| offered.by(host)) {
        return Err(format!("Unknown tool {name}"));
    }
    let mut args = args.clone();
    let owner = match args.remove("owner") {
        // Subagents pass theirs on every call; a tool that works in no lane has no use for it.
        _ if !OWNED.contains(&name) => None,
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
        None if name != "lane" && OWNED.contains(&name) && !owners.is_empty() => {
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
    reply.map(|mut reply| {
        if let Some(unverified) = unverified {
            reply.text.push('\n');
            reply.text.push_str(&unverified);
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
                // Wait right away, as cloud does: most approvals settle within this one call.
                let reply = match session.call(&parse::<PlaceChange>(args)?)? {
                    ActionReply::Pending { approval } | ActionReply::Running { approval } => {
                        session.call(&WaitApproval { approval })?
                    }
                    reply => reply,
                };
                settled(reply)
            }
            _ => {
                // Outside every game, until a game comes to hold the folder or the session names one:
                // the call that finds a game holds it registers the session there again.
                let no_game = || session.registered().is_some_and(|r| r.no_game);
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
            Some("status") => Err("lane has no status: sync status lists the open Studios and lanes.".into()),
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
        "script" => studio::script(session, parse(args)?, args.get("version").and_then(Value::as_str)),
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
        "playtest" => studio::playtest(session, parse(args)?),
        "input" => studio::input(session, value),
        "profile" => studio::profile(session, parse(args)?, value),
        "breakpoint" => studio::breakpoint(session, value),
        "studio_output" => {
            let OutputArgs { all, limit, level, plugins } = parse(args)?;
            studio::read_output(session, all, limit, level, plugins)
        }
        "sync" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
            if !sync_actions(host).contains(&action) {
                return Err(format!("sync {action} needs a synced project; this session has none."));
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
            docs::lookup(&data, &name, section.as_deref())
        }
        "cloud" => match session.call(&parse::<ActionRequest>(&with_params(args))?)? {
            // Wait right away, so most approvals and actions settle within this one call.
            ActionReply::Pending { approval } | ActionReply::Running { approval } => {
                settled(session.call(&WaitApproval { approval })?)
            }
            reply => settled(reply),
        },
        "wait" => match parse::<WaitArgs>(args)? {
            WaitArgs { approval: Some(approval), .. } => settled(session.call(&WaitApproval { approval })?),
            WaitArgs { approval: None, seconds } => {
                let limit = std::time::Duration::from_secs(seconds.unwrap_or(45).clamp(1, 600));
                session.wait_for_host(limit, crate::rpc::cancelled)
            }
        },
        "setup" => {
            let mut text = setup(&session.call(&parse::<Setup>(args)?)?);
            // Outside every game, which Studios the tools can reach.
            if session.registered().is_some_and(|r| r.no_game) {
                let _ = write!(text, "\n{}", studios(&session.call(&ListStudios)?));
            }
            Ok(text)
        }
        "skill" => match args.contains_key("name") {
            true => {
                let call = parse::<GetSkill>(args)?;
                let game = match host {
                    HostKind::App => session.call(&call),
                    _ => Err(format!("No skill named {}.", call.name)),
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
        _ => Err(format!("Unknown tool {name}")),
    }
}

/// The `lane` tool's text: where the session works now, who else works there, and what its files
/// could not load.
fn lane(cwd: &Path, lane: Option<Lane>) -> String {
    let closed = "Your lane is closed. lane open opens it again.";
    let Some(lane) = lane else { return closed.into() };
    if lane.studio == Studio::Closed
        && let Some(saved) = &lane.saved
    {
        return format!("{closed} {saved}");
    }
    let folder = studio::shown(cwd, &lane.folder.to_string_lossy());
    let mut text = if lane.picked {
        match lane.syncs {
            true => format!("You work in the open Studio of {}; file edits sync into it as before.", lane.place),
            false => {
                format!("You work in the open Studio of {}, where nothing syncs: use the Studio tools.", lane.place)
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
        format!("You work in {}'s own Studio, the user's: {files}. The user may watch.", lane.place)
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
        (n, false) => format!(" Shared with {n} other session(s); separate true gives you a Studio of your own."),
    };
    text.push_str(&shared);
    if lane.held {
        text.push_str(
            " Your session already worked in this lane, so agents sharing your connection (subagents) share it: give \
             each its own owner, with separate true for a Studio each.",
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
        RojoPluginState::Missing => "not installed; only places that sync with Rojo need it".to_string(),
        RojoPluginState::Installed { rojo, current: true } => format!("Rojo {rojo}, current"),
        RojoPluginState::Installed { rojo, current: false } => format!("Rojo {rojo}, outdated"),
        RojoPluginState::RojoManager => "Rojo Manager's, which Hangar leaves alone".to_string(),
    };
    let studio = if info.studio { "installed" } else { "not found; the user installs it from create.roblox.com" };
    let mut text = info.installed.as_ref().map(|done| format!("{done}\n")).unwrap_or_default();
    let _ = writeln!(text, "Studio plugin (bridge): {bridge}.");
    let _ = writeln!(text, "Rojo plugin: {rojo}. The user installs and updates it in Settings > Agents.");
    let _ = write!(text, "Roblox Studio: {studio}.");
    text
}

/// The games a session outside every game folder can name, as `places` lists them.
fn games_line(games: &[hangar_control::GameInfo]) -> String {
    if games.is_empty() {
        return "No game in Hangar has a folder yet.".into();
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
        [] => format!("{head} No Studio is connected to Hangar; the user opens one, or places open does."),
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
            (SyncMode::Hangar, _) if !behind => format!("revision {}, every Studio has it", t.revision),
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
                lines.push(format!("    {} {kind} {}{file}", d.key, d.instance));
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
        lines.push("Open Studios (import and lane open studio take the number):".into());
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
        true => "Nothing syncs and no Studio is connected.".into(),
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
                let places = session.registered().map(|r| r.places).unwrap_or_default();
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
        }];
        let open = OpenStudio { bridge: 3, place_id: 0, universe_id: 0, name: "Lobby.rbxl".into(), syncs: None };
        // Hangar connects every Studio, synced or not.
        let arena = OpenStudio { bridge: 4, name: "Arena".into(), syncs: Some("Arena".into()), ..open.clone() };
        assert_eq!(
            sync_status(Path::new("/work/places/Lobby"), &[t], &[open, arena]),
            "Lobby lane 1: revision 8, two-way off\n  \
             Studio at revision 7\n  \
             Error: src/gui/init.meta.json: unknown property Folder.Nope\n  \
             Differs from Studio, edits there held until resolved (key, kind, instance, file):\n    \
             3:x1 studioOnly ReplicatedStorage/Spare\n  \
             Last log: Revision 7: 0 removed, 1 added, 0 updated\n\
             Open Studios (import and lane open studio take the number):\n  \
             3 Lobby.rbxl\n  \
             4 Arena, for Arena, sync off"
        );
    }
}

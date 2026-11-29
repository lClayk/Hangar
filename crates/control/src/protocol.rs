//! The calls HangarMCP makes and the replies the host gives, one typed pair per call.
//!
//! On the wire every call is one `POST /call` with `{"op": Call::OP, "session": id, "args": call}`;
//! the reply body is `Call::Reply` as JSON, or `{"error": message}` with an error status.
//! `register` is the only call without a session.

use std::path::PathBuf;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ControlError;

/// One request type and the reply it gets.
pub trait Call: Serialize + DeserializeOwned {
    /// The call's name on the wire.
    const OP: &'static str;
    /// How long the client waits for the reply.
    const TIMEOUT: Duration;
    type Reply: Serialize + DeserializeOwned;
}

/// The host's id for one agent session, given by `register`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalId(pub u64);

/// The MCP client running the agent, from MCP `initialize`'s clientInfo.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

/// Opens a session. The host matches `cwd`, the agent's working directory, to a workspace by its
/// places' project folders, and refuses with a message the agent can act on when none matches.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Register {
    pub client: ClientInfo,
    pub cwd: PathBuf,
    /// HangarMCP's process, so the host can tell when a session died without ending.
    pub pid: u32,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Registered {
    pub session: SessionId,
    /// The game's name.
    pub workspace: String,
    /// Tasks the user queued for an agent to claim.
    pub tasks: Vec<QueuedTask>,
    /// The skills index before a task picks a role: the general skills.
    pub skills: Vec<SkillSummary>,
    /// Set when the game takes its Studio tools from an outside MCP instead of Hangar's.
    #[serde(default)]
    pub studio_mcp: Option<StudioMcp>,
}

/// An outside Studio MCP, run by HangarMCP as a child process and offered with a prefix.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct StudioMcp {
    /// A short name such as "robloxstudio"; its tools are offered as `<name>_<tool>`.
    pub name: String,
    /// The executable, with its extension (a `.cmd` needs it on Windows).
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct QueuedTask {
    pub id: TaskId,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
}

/// The tasks the user queued.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListTasks;

/// Takes a task the user queued.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ClaimTask {
    pub task: TaskId,
}

/// Starts the session's own task.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct StartTask {
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub place: Option<String>,
}

/// The session's task, with the skills index for its role.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    pub skills: Vec<SkillSummary>,
}

/// A keyed Open Cloud action. Each game sets a rule (Allow, Ask, Deny) per action and environment.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    ReadDatastore,
    WriteDatastore,
    Publish,
    ExecuteLuau,
    UploadAsset,
    EditProduct,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Env {
    Live,
    Test,
}

/// Asks to run a gated action. `target` is what the agent says it touches; the host should show
/// what `params` actually touch, since agents are untrusted.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ActionRequest {
    pub action: Action,
    pub env: Env,
    pub target: String,
    #[serde(default)]
    pub params: Map<String, Value>,
}

/// Where a gated action stands.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ActionReply {
    /// Allowed and run; the Open Cloud result.
    Done { result: Value },
    /// Refused by a rule or the user, or no key reaches the experience.
    Denied { reason: String },
    /// Waiting on the user. From `wait`, it means still waiting: call again.
    Pending { approval: ApprovalId },
}

/// Waits for an approval to settle. The server holds it up to its wait limit (about 45 s), then
/// answers `Pending` so client tool timeouts never fire.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct WaitApproval {
    pub approval: ApprovalId,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LuauContext {
    #[default]
    Edit,
    /// A running playtest's server.
    Server,
}

/// Runs Luau in the session's Studio.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RunLuau {
    pub code: String,
    #[serde(default)]
    pub context: LuauContext,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct LuauResult {
    pub ok: bool,
    /// What the code returned, or the error when not `ok`.
    pub value: Value,
    /// Output printed while it ran.
    pub output: Vec<OutputLine>,
}

/// Starts or stops a playtest in the session's Studio.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Playtest {
    Start {
        #[serde(default = "one")]
        players: u8,
    },
    Stop,
}

fn one() -> u8 {
    1
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlaytestStatus {
    pub running: bool,
    pub players: u8,
}

/// Reads the session's Studio Output, oldest first: lines after `after`, at most `limit`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ReadOutput {
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Output {
    pub lines: Vec<OutputLine>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct OutputLine {
    /// Increases by one per line, so `after` can resume.
    pub seq: u64,
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// The game's places.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListPlaces;

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlaceInfo {
    pub name: String,
    pub place_id: u64,
    /// The project folder it syncs from.
    pub folder: PathBuf,
    pub sync: SyncState,
    /// Lanes in use.
    pub lanes: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Off,
    /// Serving, but no Studio is connected.
    Serving,
    Connected,
}

/// Opens the session's lane on a place (a copy with its own Studio, synced from its own folder),
/// or closes it. Replies with the lane, None once closed.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LaneCall {
    Open {
        place: String,
        /// Studio without a window; None leaves it to the user's setting.
        #[serde(default)]
        hidden: Option<bool>,
    },
    Close,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Lane {
    pub place: String,
    pub lane: u8,
    /// Where the agent edits files; Rojo syncs them into the lane's Studio.
    pub folder: PathBuf,
    pub studio: Studio,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Studio {
    Shown,
    Hidden,
    Closed,
}

/// The skills index for the session: general skills, plus its role's once it has a task.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListSkills;

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub summary: String,
    /// None for a general skill.
    #[serde(default)]
    pub role: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct GetSkill {
    pub name: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub summary: String,
    pub body: String,
}

/// Reports a call HangarMCP is about to forward to the outside Studio MCP, so it shows in
/// Activity. Refusing it (an ended session) stops the call.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ProxyCall {
    /// The outside MCP's own tool name, without the prefix.
    pub tool: String,
    pub arguments: Value,
}

/// Ends the session: its tools are revoked and its Studio and lane closed.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct EndSession {
    pub reason: EndReason,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    Done,
    Failed,
    /// The agent's MCP client closed HangarMCP without ending.
    Disconnected,
}

impl Call for Register {
    const OP: &'static str = "register";
    const TIMEOUT: Duration = Duration::from_secs(15);
    type Reply = Registered;
}

impl Call for WaitApproval {
    const OP: &'static str = "wait";
    // Longer than the server holds a wait, plus an allowed action running once it settles.
    const TIMEOUT: Duration = Duration::from_secs(120);
    type Reply = ActionReply;
}

/// The calls that go straight to one `Handler` method each: `Call` type => method -> reply, client
/// timeout in seconds. Generates the `Call` impls, the `Handler` trait and the server's dispatch.
macro_rules! calls {
    ($($(#[$doc:meta])* $call:ty => $method:ident -> $reply:ty, $secs:literal;)*) => {
        $(impl Call for $call {
            const OP: &'static str = stringify!($method);
            const TIMEOUT: Duration = Duration::from_secs($secs);
            type Reply = $reply;
        })*

        /// What the host implements. Methods run on the control server's worker threads and may
        /// block (opening Studio, running an allowed action). Errors reach the agent as tool errors.
        pub trait Handler: Send + Sync + 'static {
            /// Opens a session for an agent (see `Register`).
            fn register(&self, call: Register) -> Result<Registered, ControlError>;
            /// Where an approval stands right now. It must not wait for the user: the server holds
            /// waits and asks again after each `Notifier::notify`. It may run the action once the user
            /// allowed it, answering `Done`.
            fn approval(&self, session: SessionId, approval: ApprovalId) -> Result<ActionReply, ControlError>;
            $($(#[$doc])* fn $method(&self, session: SessionId, call: $call) -> Result<$reply, ControlError>;)*
        }

        /// Runs `op` on the handler, or None for an op not listed here.
        pub(crate) fn dispatch(
            handler: &dyn Handler,
            session: SessionId,
            op: &str,
            args: Value,
        ) -> Option<Result<Value, ControlError>> {
            match op {
                $(stringify!($method) => Some(run(args, |call: $call| handler.$method(session, call))),)*
                _ => None,
            }
        }
    };
}

calls! {
    ListTasks => tasks -> Vec<QueuedTask>, 15;
    ClaimTask => claim_task -> Task, 30;
    StartTask => start_task -> Task, 30;
    /// Applies the game's rule: runs an allowed action and answers `Done`, or `Denied`, or `Pending`.
    ActionRequest => request -> ActionReply, 120;
    RunLuau => run_luau -> LuauResult, 90;
    Playtest => playtest -> PlaytestStatus, 90;
    ReadOutput => output -> Output, 15;
    ListPlaces => places -> Vec<PlaceInfo>, 15;
    /// Opening may create the lane and open its Studio.
    LaneCall => lane -> Option<Lane>, 180;
    ListSkills => skills -> Vec<SkillSummary>, 15;
    GetSkill => skill -> Skill, 15;
    ProxyCall => proxy_call -> (), 15;
    /// Ends the session; anything still waiting is denied. Ending an ended session is fine.
    EndSession => end -> (), 15;
}

/// Parses a call's args, runs it, and serializes its reply.
pub(crate) fn run<C: DeserializeOwned, R: Serialize>(
    args: Value,
    handle: impl FnOnce(C) -> Result<R, ControlError>,
) -> Result<Value, ControlError> {
    let call =
        serde_json::from_value(args).map_err(|error| ControlError::bad(format!("Invalid arguments: {error}")))?;
    serde_json::to_value(handle(call)?).map_err(|error| ControlError::new(error.to_string(), 500))
}

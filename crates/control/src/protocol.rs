//! The calls HangarMCP makes and the replies the host gives, one typed pair per call.
//!
//! On the wire every call is one `POST /call` with `{"op": Call::OP, "session": id, "args": call}`,
//! and `"owner"` when the agent named one (see [`owner`]); the reply body is `Call::Reply` as JSON,
//! or `{"error": message}` with an error status. `register` is the only call without a session.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hangar_core::Scopes;
pub use hangar_core::app_tool::AppCall;
use hangar_core::guidance::Block;
pub use hangar_core::{
    Action, Divergence, DivergenceKind, Env, Keep, Level, OpenStudio, PlaceIds, RojoAction, RojoDone, RojoPluginState,
    RojoSync, Rule, Studio, StudioWrite, SyncMode, SyncState,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ControlError;

/// User IDs as numbers or `users/{id}` paths, the form `read_datastore` returns them in.
fn user_ids<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<u64>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(u64),
        Path(String),
    }
    let ids = Option::<Vec<Id>>::deserialize(deserializer)?;
    let parse = |id: Id| match id {
        Id::Number(id) => Ok(id),
        Id::Path(path) => path
            .strip_prefix("users/")
            .unwrap_or(&path)
            .parse()
            .map_err(|_| serde::de::Error::custom(format!("{path} is not a user ID"))),
    };
    ids.map(|ids| ids.into_iter().map(parse).collect()).transpose()
}

/// One user ID, as a number or a `users/{id}` path.
fn user_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let id = Value::deserialize(deserializer)?;
    let ids = user_ids(serde_json::json!([id])).map_err(serde::de::Error::custom)?;
    Ok(ids.and_then(|ids| ids.first().copied()).unwrap_or_default())
}

fn user_id_opt<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let id = Option::<Value>::deserialize(deserializer)?;
    id.map(|id| user_id(id).map_err(serde::de::Error::custom)).transpose()
}

/// A list from a newer host, without the entries this build cannot read (an action, guidance block
/// or sync mode added since), so an older HangarMCP still registers after Hangar updates.
fn known<'de, D: serde::Deserializer<'de>, T: DeserializeOwned>(deserializer: D) -> Result<Vec<T>, D::Error> {
    let values = Vec::<Value>::deserialize(deserializer)?;
    Ok(values.into_iter().filter_map(|value| serde_json::from_value(value).ok()).collect())
}

/// `known` for a map: the entries whose key this build can read.
fn known_keys<'de, D, K, V>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: DeserializeOwned + Ord,
    V: DeserializeOwned,
{
    let entries = BTreeMap::<String, Value>::deserialize(deserializer)?;
    let read = |(key, value): (String, Value)| {
        Some((serde_json::from_value(Value::String(key)).ok()?, serde_json::from_value(value).ok()?))
    };
    Ok(entries.into_iter().filter_map(read).collect())
}

/// One request type and the reply it gets.
pub trait Call: Serialize + DeserializeOwned {
    /// The call's name on the wire.
    const OP: &'static str;
    /// How long the client waits for the reply.
    const TIMEOUT: Duration;
    type Reply: Serialize + DeserializeOwned;

    /// How long the client waits for this call's reply: `TIMEOUT`, unless the call names a time of
    /// its own (`RunLuau::timeout`).
    fn timeout(&self) -> Duration {
        Self::TIMEOUT
    }
}

/// The host's id for one agent session, given by `register`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalId(pub u64);

thread_local! {
    static OWNER: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The longest owner an agent may pass.
pub const MAX_OWNER: usize = 32;

/// Whether `owner` may name a caller within a session: 1 to 32 letters, digits, - and _.
pub fn valid_owner(owner: &str) -> bool {
    (1..=MAX_OWNER).contains(&owner.len()) && owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Runs `call` as `owner`: a key an agent picks for one caller within its session, such as each of
/// several subagents that share one MCP connection, so `lane open` with `separate` gives each a lane
/// of its own and Studio calls go to it. HangarMCP sends the owner of the tool call it runs (see
/// `Client::call_as`); the host's control server runs the call as the owner it got.
pub fn with_owner<R>(owner: Option<String>, call: impl FnOnce() -> R) -> R {
    let before = OWNER.with(|cell| cell.replace(owner));
    let result = call();
    OWNER.with(|cell| *cell.borrow_mut() = before);
    result
}

/// The owner this thread runs as (see `with_owner`); None for the session itself.
pub fn owner() -> Option<String> {
    OWNER.with(|cell| cell.borrow().clone())
}

/// The MCP client running the agent, from MCP `initialize`'s clientInfo.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

/// Opens a session. The host matches `cwd`, the agent's working directory, to the workspace whose
/// game folder holds it, and refuses with a message the agent can act on when none matches.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Register {
    pub client: ClientInfo,
    pub cwd: PathBuf,
    /// HangarMCP's process, so the host can tell when a session died without ending.
    pub pid: u32,
    /// The session HangarMCP had before the host restarted, so it carries on with its entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<SessionId>,
    /// The game a session outside every game folder names, by its name: it works in that game as if
    /// from the game's folder (`Registered::folder`). HangarMCP names it again whenever it registers
    /// anew, so a host that restarted keeps it. A session in a game folder naming another is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Registered {
    pub session: SessionId,
    /// The game's name.
    pub workspace: String,
    /// The skills index: every skill, which every agent gets.
    pub skills: Vec<SkillSummary>,
    /// What kind of host answered, so an agent tool offers only the calls it serves.
    #[serde(default)]
    pub host: HostKind,
    /// The game's experiences and the rules on each, the default one (`Workspace::default_env`)
    /// first. Empty from hosts without Open Cloud.
    #[serde(default, deserialize_with = "known")]
    pub sides: Vec<Side>,
    /// The game's places, as `places` lists them. Empty from hosts without places.
    #[serde(default, deserialize_with = "known")]
    pub places: Vec<PlaceInfo>,
    /// The guidance blocks the user rewrote; the rest read Hangar's text (`Block::default_text`).
    #[serde(default, deserialize_with = "known_keys")]
    pub guidance: BTreeMap<Block, String>,
    /// The session's folder is in no game: no places, tasks or Open Cloud, only the Studio tools on
    /// the Studios connected to the app (`ListStudios`). `workspace` is empty then, or names the
    /// game whose Studio it works in, which records what it does there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_game: bool,
    /// For a session outside every game folder that works in a game it named (`Register::game`), or
    /// got as the only game: that game's folder, where its file edits go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// Another Studio MCP server whose tools the session lists in place of Hangar's own Studio
    /// tools (Settings > Agents > Studio tools); None for Hangar's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_tools: Option<StudioServer>,
    /// The user lets agents record full-screen videos (Settings > Agents > Full-screen
    /// recordings), so `render` lists `fullscreen`. As with the Studio tools, a session gets what
    /// the setting was when it registered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fullscreen_recordings: bool,
}

/// A tool of the session's other Studio MCP server (`Registered::studio_tools`) it is about to run,
/// for the window to show as it shows Hangar's own.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct UsedTool {
    pub tool: String,
}

/// A Studio MCP server HangarMCP runs for its session: its name, as agents and the user read it, and
/// the program and arguments that start it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct StudioServer {
    pub name: String,
    pub argv: Vec<String>,
}

/// One of the game's experiences, as an agent learns of it at registration.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Side {
    pub env: Env,
    /// The rule for each action, in `Action::ALL` order.
    #[serde(deserialize_with = "known")]
    pub rules: Vec<(Action, Rule)>,
    /// Whether a key reaches it; without one every cloud call there fails.
    #[serde(default)]
    pub key: bool,
    /// Actions its rules let agents try that no key reaching it has the scope for
    /// (`Workspace::gaps`), in `Action::ALL` order.
    #[serde(default, deserialize_with = "known")]
    pub missing: Vec<Action>,
}

/// The kinds of host that answer the control API.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    /// The Hangar app: every call.
    #[default]
    App,
    /// hangar-sync serve (Attach with a project): Studio and sync calls.
    Sync,
    /// A bridge hosted without a project (Attach, as Hangar MCP hosts it): Studio calls, and sync
    /// status and import.
    Studio,
}

/// Names the session's current task or finishes it; optional, since the host records a session's
/// work from its first call. `title` names or renames the running task, or starts the next one once
/// the last finished; `outcome` finishes it, after any rename in the same call. The reply says what
/// changed.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct SetTask {
    pub title: Option<String>,
    pub goal: Option<String>,
    pub outcome: Option<TaskOutcome>,
    pub summary: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    Done,
    Failed,
}

/// Asks to run a gated action: `{"action", "env", "params"}` on the wire. The approval shows what
/// `call` touches, never the agent's word for it, since agents are untrusted.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ActionRequest {
    /// None: the game's test experience, or its only one (`Workspace::default_env`).
    pub env: Option<Env>,
    #[serde(flatten)]
    pub call: CloudCall,
}

/// A keyed Open Cloud action with its params, shaped after the hangar-cloud call the host makes
/// for it; `action` names the rule that gates it, and its tag is among that rule's
/// `Action::calls`. The host resolves names (places) and picks the key; the universe is the
/// experience `ActionRequest::env` resolves to.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", content = "params", rename_all = "snake_case")]
pub enum CloudCall {
    /// No `datastore`: the experience's data stores (`list_data_stores`). No `entry`: the store's
    /// entry keys (`list_entries`; scope `-` lists every scope). Both: one entry (`get_entry`), as
    /// it was at `revision` (`get_revision`), or with `revisions`, its revisions (`list_revisions`).
    ReadDatastore {
        datastore: Option<String>,
        entry: Option<String>,
        scope: Option<String>,
        /// For lists: only names starting with this.
        prefix: Option<String>,
        /// For lists: the next page, from the previous reply.
        page_token: Option<String>,
        revision: Option<String>,
        #[serde(default)]
        revisions: bool,
        /// An ordered data store: its entries by value, or one entry.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordered: bool,
        /// For an ordered store's list: highest value first.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        descending: bool,
    },
    /// Writes one entry, creating it if missing (`set_entry`). Roblox replaces an entry's users and
    /// attributes on every write, so the host keeps the entry's own for any left out (None).
    WriteDatastore {
        datastore: String,
        entry: String,
        value: Value,
        scope: Option<String>,
        /// User IDs, as numbers or as `read_datastore` gives them (`users/123`).
        #[serde(default, deserialize_with = "user_ids")]
        users: Option<Vec<u64>>,
        attributes: Option<Value>,
        /// The etag a read gave: the write fails if the entry changed since.
        etag: Option<String>,
        /// An ordered data store, whose values are whole numbers and have no users or attributes.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordered: bool,
    },
    /// Deletes one entry (`delete_entry`).
    DeleteEntry {
        datastore: String,
        entry: String,
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordered: bool,
    },
    /// Adds `amount` to a number entry, creating it if missing (`increment_entry`).
    IncrementEntry {
        datastore: String,
        entry: String,
        amount: i64,
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordered: bool,
    },
    /// Deletes a whole data store, which Roblox keeps 30 days for `UndeleteDatastore`.
    DeleteDatastore {
        datastore: String,
    },
    UndeleteDatastore {
        datastore: String,
    },
    /// Snapshots every data store, at most once per UTC day, before a data migration.
    SnapshotDatastores {},
    /// No `entry`: a sorted map's items in order. Else one item.
    ReadMemory {
        map: String,
        entry: Option<String>,
        #[serde(default)]
        descending: bool,
        page_token: Option<String>,
    },
    /// Sets a sorted map item, creating it if missing.
    WriteMemory {
        map: String,
        entry: String,
        value: Value,
        /// How long it lives, at most 45 days (`hangar_cloud::MAX_TTL_SECS`).
        ttl_secs: u64,
        /// A string or number Roblox sorts by before the item's key.
        sort_key: Option<Value>,
    },
    DeleteMemory {
        map: String,
        entry: String,
    },
    QueueAdd {
        queue: String,
        value: Value,
        ttl_secs: Option<u64>,
        /// Higher goes nearer the front.
        priority: Option<f64>,
    },
    /// Reads items from a queue's front, hidden from other readers for `invisible_secs` (Roblox's
    /// default 30) unless `QueueDiscard` removes them first.
    QueueRead {
        queue: String,
        count: Option<u32>,
        invisible_secs: Option<u64>,
    },
    QueueDiscard {
        queue: String,
        read_id: String,
    },
    /// Deletes every sorted map and queue of the experience.
    FlushMemory {},
    /// Builds the place from its project folder alone and uploads it as a new version
    /// (`publish_place`), so it replaces the whole place: the host refuses it without `replace`.
    Publish {
        place: String,
        #[serde(default)]
        version_type: VersionType,
        /// The agent confirms the place becomes only what the files hold.
        #[serde(default)]
        replace: bool,
    },
    /// Restarts the experience's servers that run an older version of one of the game's places,
    /// else of every place, so players get the latest publish (`restart_servers`).
    RestartServers {
        place: Option<String>,
        /// Matchmaking stops at once but old servers stay up this long, 1 to 60.
        bleed_off_minutes: Option<u32>,
    },
    /// Runs Luau in the place on Roblox's servers and waits for it (`run_luau`).
    ExecuteLuau {
        place: String,
        code: String,
        /// A place version; the latest when absent.
        version: Option<u64>,
        /// The script's own limit, at most 5 min; Roblox's default (5 min) when absent.
        timeout_secs: Option<u64>,
    },
    /// Uploads a file as a new asset (`upload_asset`); the format comes from its extension.
    UploadAsset {
        file: PathBuf,
        name: String,
        #[serde(default)]
        description: String,
        #[serde(rename = "type")]
        asset_type: AssetType,
        /// Owned by this group; by the key's user when absent.
        group: Option<u64>,
    },
    /// Changes an asset's name or description, or uploads a new version of a model's file.
    UpdateAsset {
        asset: u64,
        file: Option<PathBuf>,
        name: Option<String>,
        description: Option<String>,
    },
    /// Lets the game's experience use assets, for good: Roblox never takes a grant back.
    GrantAsset {
        assets: Vec<u64>,
    },
    GetAsset {
        asset: u64,
    },
    AssetVersions {
        asset: u64,
        page_token: Option<String>,
    },
    /// Makes an older version the asset's latest again.
    RollbackAsset {
        asset: u64,
        version: u64,
    },
    ArchiveAsset {
        asset: u64,
    },
    RestoreAsset {
        asset: u64,
    },
    /// The experience's developer products, a page at a time (`list_items`).
    ListProducts {
        page_token: Option<String>,
    },
    GetProduct {
        product: u64,
    },
    /// A new developer product; `fields` must name it (`create_item`).
    CreateProduct {
        #[serde(flatten)]
        fields: ItemFields,
    },
    /// Changes the given fields of a developer product (`update_item`).
    EditProduct {
        product: u64,
        #[serde(flatten)]
        fields: ItemFields,
    },
    ListPasses {
        page_token: Option<String>,
    },
    /// The experience's badges, from Roblox's public API.
    ListBadges {
        page_token: Option<String>,
    },
    EditBadge {
        badge: u64,
        name: Option<String>,
        description: Option<String>,
        /// Whether players can earn it.
        enabled: Option<bool>,
    },
    GetPass {
        pass: u64,
    },
    CreatePass {
        #[serde(flatten)]
        fields: ItemFields,
    },
    EditPass {
        pass: u64,
        #[serde(flatten)]
        fields: ItemFields,
    },
    /// The experience's settings, and a place's: one of the game's by name, else the root place,
    /// whose name and description are the experience's (`get_universe`, `get_place`).
    ReadSettings {
        place: Option<String>,
    },
    /// Changes the given settings (`update_universe`); `name`, `description` and `server_size` are
    /// the place's, as `ReadSettings` picks it (`update_place`).
    EditSettings {
        place: Option<String>,
        #[serde(flatten)]
        settings: SettingsChange,
    },
    /// Sends a message to the experience's live servers (`publish_message`).
    PublishMessage {
        topic: String,
        message: String,
    },
    /// A place's saved and published versions, newest first: one of the game's places by name,
    /// else the root place.
    PlaceVersions {
        place: Option<String>,
        page_token: Option<String>,
    },
    /// No `user`: the experience's bans. With `logs`, who banned and unbanned whom (only `user`'s
    /// when given). Else one player's ban state.
    ReadBans {
        #[serde(default, deserialize_with = "user_id_opt")]
        user: Option<u64>,
        #[serde(default)]
        logs: bool,
        page_token: Option<String>,
    },
    /// Bans a player from the experience; until lifted when `duration_secs` is absent.
    BanUser {
        #[serde(deserialize_with = "user_id")]
        user: u64,
        /// What the player sees.
        display_reason: String,
        /// What moderators see; default the display reason.
        private_reason: Option<String>,
        duration_secs: Option<u64>,
        /// Leave the player's other accounts unbanned.
        #[serde(default)]
        exclude_alts: bool,
    },
    UnbanUser {
        #[serde(deserialize_with = "user_id")]
        user: u64,
    },
    /// The experience's secrets, by ID, without their values.
    ListSecrets {
        page_token: Option<String>,
    },
    /// Sets a secret the experience's servers read with HttpService:GetSecret, creating it if
    /// missing; `domain` limits where it may be sent.
    SetSecret {
        secret: String,
        value: String,
        domain: Option<String>,
    },
    DeleteSecret {
        secret: String,
    },
}

impl CloudCall {
    /// The action the game's rules gate this call by.
    pub fn action(&self) -> Action {
        match self {
            CloudCall::ReadDatastore { .. } | CloudCall::ReadMemory { .. } => Action::ReadData,
            CloudCall::WriteDatastore { .. }
            | CloudCall::DeleteEntry { .. }
            | CloudCall::IncrementEntry { .. }
            | CloudCall::DeleteDatastore { .. }
            | CloudCall::UndeleteDatastore { .. }
            | CloudCall::SnapshotDatastores {}
            | CloudCall::WriteMemory { .. }
            | CloudCall::DeleteMemory { .. }
            | CloudCall::QueueAdd { .. }
            | CloudCall::QueueRead { .. }
            | CloudCall::QueueDiscard { .. }
            | CloudCall::FlushMemory {} => Action::WriteData,
            CloudCall::Publish { .. } | CloudCall::RestartServers { .. } => Action::Publish,
            CloudCall::ExecuteLuau { .. } => Action::ExecuteLuau,
            CloudCall::UploadAsset { .. }
            | CloudCall::UpdateAsset { .. }
            | CloudCall::GrantAsset { .. }
            | CloudCall::GetAsset { .. }
            | CloudCall::AssetVersions { .. }
            | CloudCall::RollbackAsset { .. }
            | CloudCall::ArchiveAsset { .. }
            | CloudCall::RestoreAsset { .. } => Action::Assets,
            CloudCall::ListProducts { .. }
            | CloudCall::GetProduct { .. }
            | CloudCall::ListPasses { .. }
            | CloudCall::GetPass { .. }
            | CloudCall::ListBadges { .. }
            | CloudCall::ReadSettings { .. }
            | CloudCall::ListSecrets { .. }
            | CloudCall::PlaceVersions { .. }
            | CloudCall::ReadBans { .. } => Action::ReadConfig,
            CloudCall::CreateProduct { .. }
            | CloudCall::EditProduct { .. }
            | CloudCall::CreatePass { .. }
            | CloudCall::EditPass { .. }
            | CloudCall::EditBadge { .. } => Action::Products,
            CloudCall::EditSettings { .. } | CloudCall::SetSecret { .. } | CloudCall::DeleteSecret { .. } => {
                Action::Settings
            }
            CloudCall::PublishMessage { .. } => Action::Message,
            CloudCall::BanUser { .. } | CloudCall::UnbanUser { .. } => Action::Bans,
        }
    }

    /// The Open Cloud scopes the call needs, every one, from each endpoint's reference. The host
    /// picks the key by them (`pick_key_for`).
    pub fn scopes(&self) -> Scopes {
        const ORDERED_READ: Scopes = &[("universe.ordered-data-store.scope.entry", "read")];
        const ORDERED_WRITE: Scopes = &[("universe.ordered-data-store.scope.entry", "write")];
        match self {
            CloudCall::ReadDatastore { ordered: true, .. } => ORDERED_READ,
            CloudCall::WriteDatastore { ordered: true, .. }
            | CloudCall::DeleteEntry { ordered: true, .. }
            | CloudCall::IncrementEntry { ordered: true, .. } => ORDERED_WRITE,
            CloudCall::ReadDatastore { datastore: None, .. } => &[("universe-datastores.control", "list")],
            CloudCall::ReadDatastore { entry: None, .. } => &[("universe-datastores.objects", "list")],
            CloudCall::ReadDatastore { revisions: true, .. } => &[("universe-datastores.versions", "list")],
            CloudCall::ReadDatastore { revision: Some(_), .. } => &[("universe-datastores.versions", "read")],
            CloudCall::ReadDatastore { .. } => &[("universe-datastores.objects", "read")],
            CloudCall::WriteDatastore { users: Some(_), attributes: Some(_), .. } => {
                &[("universe-datastores.objects", "update")]
            }
            // The host reads the entry first to keep its users and attributes.
            CloudCall::WriteDatastore { .. } => {
                &[("universe-datastores.objects", "read"), ("universe-datastores.objects", "update")]
            }
            CloudCall::DeleteEntry { .. } => &[("universe-datastores.objects", "delete")],
            CloudCall::IncrementEntry { .. } => {
                &[("universe-datastores.objects", "create"), ("universe-datastores.objects", "update")]
            }
            CloudCall::DeleteDatastore { .. } | CloudCall::UndeleteDatastore { .. } => {
                &[("universe-datastores.control", "delete")]
            }
            CloudCall::SnapshotDatastores {} => &[("universe-datastores.control", "snapshot")],
            CloudCall::ReadMemory { .. } => &[("memory-store.sorted-map", "read")],
            CloudCall::WriteMemory { .. } | CloudCall::DeleteMemory { .. } => &[("memory-store.sorted-map", "write")],
            CloudCall::QueueAdd { .. } => &[("memory-store.queue", "add")],
            CloudCall::QueueRead { .. } => &[("memory-store.queue", "dequeue")],
            CloudCall::QueueDiscard { .. } => &[("memory-store.queue", "discard")],
            CloudCall::FlushMemory {} => &[("memory-store", "flush")],
            CloudCall::Publish { .. } => &[("universe-places", "write")],
            CloudCall::RestartServers { .. } => &[("universe", "write")],
            CloudCall::ExecuteLuau { .. } => &[("universe.place.luau-execution-session", "write")],
            CloudCall::UploadAsset { .. }
            | CloudCall::UpdateAsset { .. }
            | CloudCall::RollbackAsset { .. }
            | CloudCall::ArchiveAsset { .. }
            | CloudCall::RestoreAsset { .. } => &[("asset", "write")],
            CloudCall::GetAsset { .. } | CloudCall::AssetVersions { .. } => &[("asset", "read")],
            CloudCall::GrantAsset { .. } => &[("asset-permissions", "write")],
            CloudCall::ListProducts { .. } | CloudCall::GetProduct { .. } => &[("developer-product", "read")],
            CloudCall::CreateProduct { .. } | CloudCall::EditProduct { .. } => &[("developer-product", "write")],
            CloudCall::ListPasses { .. } | CloudCall::GetPass { .. } => &[("game-pass", "read")],
            CloudCall::CreatePass { .. } | CloudCall::EditPass { .. } => &[("game-pass", "write")],
            // Reading an experience's and a place's settings, or its badges, takes no scope.
            CloudCall::ReadSettings { .. } | CloudCall::ListBadges { .. } => &[],
            CloudCall::EditBadge { .. } => &[("legacy-universe.badge", "write")],
            CloudCall::PlaceVersions { .. } => &[("universe.place", "read")],
            CloudCall::ReadBans { .. } => &[("universe.user-restriction", "read")],
            CloudCall::BanUser { .. } | CloudCall::UnbanUser { .. } => &[("universe.user-restriction", "write")],
            CloudCall::ListSecrets { .. } => &[("universe.secret", "read")],
            // The host reads the experience's public key to seal the value.
            CloudCall::SetSecret { .. } => &[("universe.secret", "read"), ("universe.secret", "write")],
            CloudCall::DeleteSecret { .. } => &[("universe.secret", "write")],
            CloudCall::EditSettings { settings, .. } => match (settings.of_experience(), settings.of_place()) {
                (true, true) => &[("universe", "write"), ("universe.place", "write")],
                (false, true) => &[("universe.place", "write")],
                _ => &[("universe", "write")],
            },
            CloudCall::PublishMessage { .. } => &[("universe-messaging-service", "publish")],
        }
    }
}

/// A developer product's or game pass's fields to set; `None` leaves one as it is.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct ItemFields {
    pub name: Option<String>,
    pub description: Option<String>,
    /// In Robux.
    pub price: Option<u64>,
    pub for_sale: Option<bool>,
    /// Roblox's price optimization sets the price.
    pub managed_pricing: Option<bool>,
    /// A PNG, JPEG or BMP file for its icon, relative to the agent's working directory.
    pub icon: Option<PathBuf>,
}

/// Experience and place settings to change; `None` leaves one as it is.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct SettingsChange {
    pub name: Option<String>,
    pub description: Option<String>,
    pub server_size: Option<u32>,
    pub voice_chat: Option<bool>,
    /// Turns private servers on at this price in Robux.
    pub private_server_price: Option<u64>,
    /// false turns private servers off.
    pub private_servers: Option<bool>,
    /// The devices players may join from, those given set on or off.
    #[serde(default)]
    pub devices: BTreeMap<Device, bool>,
    /// Social links to set; null removes one.
    #[serde(default)]
    pub social_links: BTreeMap<SocialLink, Option<Link>>,
}

impl SettingsChange {
    /// Whether it changes the place's settings: name, description, server size.
    pub fn of_place(&self) -> bool {
        self.name.is_some() || self.description.is_some() || self.server_size.is_some()
    }

    /// Whether it changes the experience's settings: everything else.
    pub fn of_experience(&self) -> bool {
        self.voice_chat.is_some()
            || self.private_server_price.is_some()
            || self.private_servers.is_some()
            || !self.devices.is_empty()
            || !self.social_links.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Device {
    Desktop,
    Mobile,
    Tablet,
    Console,
    Vr,
}

impl Device {
    /// Its field in Open Cloud's universe.
    pub fn field(self) -> &'static str {
        match self {
            Device::Desktop => "desktopEnabled",
            Device::Mobile => "mobileEnabled",
            Device::Tablet => "tabletEnabled",
            Device::Console => "consoleEnabled",
            Device::Vr => "vrEnabled",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocialLink {
    Facebook,
    Twitter,
    Youtube,
    Twitch,
    Discord,
    RobloxGroup,
    Guilded,
}

impl SocialLink {
    /// Its field in Open Cloud's universe.
    pub fn field(self) -> &'static str {
        match self {
            SocialLink::Facebook => "facebookSocialLink",
            SocialLink::Twitter => "twitterSocialLink",
            SocialLink::Youtube => "youtubeSocialLink",
            SocialLink::Twitch => "twitchSocialLink",
            SocialLink::Discord => "discordSocialLink",
            SocialLink::RobloxGroup => "robloxGroupSocialLink",
            SocialLink::Guilded => "guildedSocialLink",
        }
    }
}

/// A social link as Open Cloud takes it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Link {
    #[serde(default)]
    pub title: String,
    pub uri: String,
}

/// `saved` keeps the new version unpublished; `published` also makes it live.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionType {
    Saved,
    #[default]
    Published,
}

/// The asset types Open Cloud takes uploads of an agent's files for (Roblox takes meshes only as
/// Asset Delivery data). hangar-cloud has its own, named as Roblox wants.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetType {
    Animation,
    Audio,
    Decal,
    Image,
    Model,
    Video,
}

impl AssetType {
    /// The file extensions Roblox takes for it.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            AssetType::Animation => &["rbxm", "rbxmx"],
            AssetType::Audio => &["mp3", "ogg", "wav", "flac"],
            AssetType::Decal | AssetType::Image => &["png", "jpg", "jpeg", "bmp", "tga"],
            AssetType::Model => &["fbx", "gltf", "glb", "rbxm", "rbxmx"],
            AssetType::Video => &["mp4", "mov"],
        }
    }
}

/// Where a gated action stands.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ActionReply {
    /// Allowed and run on `env`'s experience; the Open Cloud result.
    Done { env: Env, result: Value },
    /// Refused by a rule or the user, or no key reaches the experience.
    Denied { reason: String },
    /// Waiting on the user. From `wait`, it means still waiting: call again.
    Pending { approval: ApprovalId },
    /// Allowed and running on Roblox; `wait` answers `Done` once it finishes. Waiting again never
    /// runs it twice.
    Running { approval: ApprovalId },
}

/// Waits for an approval to settle. The server holds it up to its wait limit (about 45 s), then
/// answers `Pending` so client tool timeouts never fire.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct WaitApproval {
    pub approval: ApprovalId,
}

/// Where Luau and Studio tools run.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LuauContext {
    #[default]
    Edit,
    /// A running playtest's server.
    Server,
    /// A running playtest's client (bridge 18): a player's by name, else the first whose bridge
    /// answers. Its server passes the call on.
    Client,
}

/// Runs Luau in the session's Studio.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RunLuau {
    pub code: String,
    #[serde(default)]
    pub context: LuauContext,
    /// For `Client`: the player whose client runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
    /// In a playtest: run among the game's own scripts, so `require` answers the modules they hold,
    /// without plugin permissions (bridge 18).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub game: bool,
    /// Seconds it may run before the bridge stops it: `LUAU_SECONDS` when None, `MAX_LUAU_SECONDS`
    /// at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

/// How long agent Luau may run in Studio by default, and at most when a call names its own time.
pub const LUAU_SECONDS: u64 = 60;
pub const MAX_LUAU_SECONDS: u64 = 600;

impl RunLuau {
    /// How long the Luau may run in Studio (see `timeout`).
    pub fn limit(&self) -> Duration {
        Duration::from_secs(self.timeout.unwrap_or(LUAU_SECONDS).clamp(1, MAX_LUAU_SECONDS))
    }

    /// How long a client waits: the Luau's limit, and 30 s more for the host's sync barrier (10 s)
    /// and the reply.
    fn wait(&self) -> Duration {
        self.limit() + Duration::from_secs(30)
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct LuauResult {
    pub ok: bool,
    /// What the code returned, or the error when not `ok`.
    pub value: Value,
    /// Output printed while it ran.
    pub output: Vec<OutputLine>,
    /// What two-way sync wrote to files for the edits it made in Studio.
    pub wrote: Option<StudioWrite>,
    /// A tool Hangar hears nothing from (Rojo, Argon) syncs the place: why it cannot tell whether
    /// this Edit-mode call saw the latest file edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified: Option<String>,
}

/// Runs one of the bridge's Studio tools (bridge 8, batch from 9, `Tools.luau`) in the session's Studio, in Edit
/// mode after the sync barrier as Luau runs, or in a playtest's server or client. `args` are the
/// tool's own, as `Tools.luau` reads them; instances are named by their path ("Workspace/Map/Door").
/// In a client, `args.player` names the player whose client runs it.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct StudioCall {
    pub tool: StudioTool,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub context: LuauContext,
}

// Serialization and activity must use the same tool name, including for older bridges.
macro_rules! studio_tools {
    ($($(#[$doc:meta])* $tool:ident => $name:literal,)*) => {
        /// The bridge's Studio tools.
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
        pub enum StudioTool {
            $($(#[$doc])* #[serde(rename = $name)] $tool,)*
        }

        impl StudioTool {
            pub fn name(self) -> &'static str {
                match self { $(Self::$tool => $name,)* }
            }
        }
    };
}

studio_tools! {
    Tree => "tree",
    Search => "search",
    Inspect => "inspect",
    Source => "source",
    Selection => "selection",
    Set => "set",
    Create => "create",
    Delete => "delete",
    Clone => "clone",
    Move => "move",
    Insert => "insert",
    Write => "write",
    /// Several changes in one undo step: `{ "ops": [{ "action": "set", ... }] }`.
    Batch => "batch",
    // Bridge 18:
    /// Look inside a Creator Store asset without inserting it.
    Preview => "preview",
    /// Save instances as a binary model, posted to /upload: `{ "paths" }`.
    Save => "save",
    /// Put a binary model's instances under a parent: `{ "parent", "data" }` (base64).
    Load => "load",
    /// Find and replace in texts with Lua's gsub; changes nothing in Studio.
    Gsub => "gsub",
    /// A playtest's players; with `count`, waits until that many are ready.
    Players => "players",
    AddPlayers => "add_players",
    /// A client leaves the playtest.
    Leave => "leave",
    /// Test args for the next playtest, its end value, or the last one's result.
    Test => "test",
    /// Keyboard, mouse and character input in a client.
    Input => "input",
    /// Device and network simulation.
    Simulate => "simulate",
    /// The script profiler.
    Profile => "profile",
    Memory => "memory",
    /// SceneAnalysisService.
    Scene => "scene",
    Breakpoint => "breakpoint",
    /// A model from a prompt, through GenerationService.
    Generate => "generate",
    // Bridge 21:
    /// A MicroProfiler capture (or a dump, `data`) summed up; Edit mode and a server also post the
    /// capture to /upload.
    Microprofiler => "microprofiler",
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct StudioReply {
    /// The tool's result; a synced instance carries `file`, the file it comes from.
    pub result: Value,
    /// What two-way sync wrote to files for the edits it made.
    pub wrote: Option<StudioWrite>,
    /// A tool Hangar hears nothing from (Rojo, Argon) syncs the place: why it cannot tell whether
    /// this Edit-mode call saw the latest file edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified: Option<String>,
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
    /// A started playtest's place syncs through a tool Hangar hears nothing from (Rojo, Argon): why
    /// it cannot tell whether the playtest has the latest file edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified: Option<String>,
}

/// Collects the answer to a Studio command whose caller stopped waiting while Studio ran it: the
/// error that said so names it ("command 12"). The host waits up to `seconds` (45 by default) for
/// it, and answers {"action", "tool", "result"}: "luau" with a `LuauResult`, or "tool" with that
/// Studio tool's result.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LateCommand {
    pub command: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
}

impl LateCommand {
    /// How long the host waits for Studio's answer.
    pub fn limit(&self) -> Duration {
        Duration::from_secs(self.seconds.unwrap_or(45).clamp(1, 300))
    }

    /// How long a client waits: the host's limit and a little more for the reply.
    fn wait(&self) -> Duration {
        self.limit() + Duration::from_secs(15)
    }
}

/// Reads the session's Studio Output, oldest first: lines after `after`, at most `limit`, the
/// newest unless `oldest`, and only those at least as severe as `level` and holding `contains`
/// (ignoring case) when given. Warnings and errors stay longer than other lines, so a chatty game
/// never pushes out its first errors.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct ReadOutput {
    pub after: Option<u64>,
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub oldest: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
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
    /// Where it was printed: Edit mode, or a playtest's server or client.
    #[serde(default)]
    pub context: LuauContext,
    pub text: String,
    /// Another Studio plugin printed it, not the game or Hangar, as far as its text tells.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plugin: bool,
}

/// The game's places.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListPlaces;

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlaceInfo {
    pub name: String,
    /// The place's ID in the live and test experience; publish and execute_luau use the env's.
    pub ids: PlaceIds,
    /// Its project folder in the agent's working copy: what its lane syncs and a publish builds.
    pub folder: PathBuf,
    /// How its files reach Studio; its lanes sync the same way.
    pub mode: SyncMode,
    pub sync: SyncState,
    /// Lanes in use.
    pub lanes: u8,
    /// Its lanes start from its published place, with the files served into it, rather than from
    /// the files alone. The user's switch, in the place's menu.
    #[serde(default)]
    pub published_lanes: bool,
}

/// Opens a place in a shown Studio, replying with what happens next, in a sentence. One of the
/// game's places by name opens as the window's Open in Studio does, and replies once that Studio
/// connects for the Studio tools; it syncs while the place's sync runs. Any
/// published place by `place_id`, or a saved `version` of either, opens as it is on Roblox, synced
/// by nothing; so do a new temporary `baseplate` and a place `file` in the agent's working directory.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct OpenPlace {
    pub place: Option<String>,
    pub place_id: Option<u64>,
    /// A saved version, as numbered in the place's version history.
    pub version: Option<u64>,
    /// A temporary file preview with the same ownership and close rules as `file`.
    #[serde(default)]
    pub baseplate: bool,
    /// An .rbxl or .rbxlx preview, relative to the agent's working directory. When picked
    /// as a lane, only its opener can ask its unshared window to close.
    pub file: Option<PathBuf>,
}

/// What Hangar needs on this computer, for the setup tool. With `install`, the bridge plugin is
/// installed or updated first, as the window's Update bridge does; with `rojo`, Hangar's Rojo
/// plugin starts installing, unless Rojo Manager's is there, which only the user replaces.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Setup {
    #[serde(default)]
    pub install: bool,
    #[serde(default)]
    pub rojo: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SetupInfo {
    /// HangarBridge.rbxm is in Studio's Plugins folder.
    pub bridge_installed: bool,
    /// The installed bridge's version, when Hangar recorded it.
    pub bridge_version: Option<u32>,
    /// That bridge is another build of `bridge_bundled`, which `bridge_version` counts as one older.
    #[serde(default)]
    pub bridge_older_build: bool,
    /// The bridge version this Hangar carries.
    pub bridge_bundled: u32,
    /// Hangar's Rojo plugin, which places that sync with Rojo connect with.
    pub rojo: RojoPluginState,
    /// Roblox Studio is installed.
    pub studio: bool,
    /// What the install did, when asked for one; an install that failed is the call's error.
    pub installed: Option<String>,
}

/// Opens the session's lane on a place (the place's folder in the session's working copy, synced
/// into a Studio of its own), or closes it; the owner's lane when the call has one (see `owner`).
/// Replies with the opened lane or the closed lane (studio `Closed`) with the outcome in `saved`.
/// None means the caller had no active lane to close.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LaneCall {
    Open {
        /// One of the game's places; not needed with `studio`, or when the game has one place.
        place: Option<String>,
        /// A lane only this session uses, a Studio of its own built from the files, even in the game
        /// folder or beside other sessions in the same working copy.
        #[serde(default)]
        separate: bool,
        /// Work in an open Studio instead, by the number sync status lists it under: a baseplate, a
        /// place file, or a place of no game. Nothing syncs into one that syncs no place.
        studio: Option<u64>,
        /// Studio without a window; None leaves it to the user's setting.
        hidden: Option<bool>,
        /// Playtests in the lane's Studio keep the user's cursor, hidden or shown; None keeps it while
        /// hidden. The user's keep cursor setting can overrule it. Each open says it again.
        keep_cursor: Option<bool>,
    },
    Close {
        /// Close the lane's Studio even when Hangar cannot save what lives only there, losing it
        /// (see `Engine::close_studio`). Without it, that Studio stays open.
        #[serde(default)]
        discard: bool,
    },
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Lane {
    pub place: String,
    pub lane: u8,
    /// Where the agent edits files; they sync into the lane's Studio.
    pub folder: PathBuf,
    pub studio: Studio,
    /// Whether file edits sync into its Studio. A place's own Studio (lane 0) may not.
    #[serde(default)]
    pub syncs: bool,
    /// Why the session got a lane though the user has the place's own Studio open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
    /// Why the place's own Studio (lane 0) has a place built from its files rather than its
    /// published place, with what would fix it, such as an open Studio's place to link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built: Option<String>,
    /// An open Studio picked by number (`LaneCall::Open::studio`), not a place's own or a lane's.
    #[serde(default)]
    pub picked: bool,
    /// The Studio number when this caller picked its own standalone preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<u64>,
    /// How many other sessions work in the same Studio.
    #[serde(default)]
    pub shared: usize,
    /// Another owner in this session, or the session itself, already works in this lane: callers
    /// sharing the agent's MCP connection (subagents) share it unless each passes its own owner.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// What closing the lane did, including where it saved changes or why a window stayed open, or what
    /// opening it did to show a Studio on a hidden desktop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
    /// Files the lane's project could not load, such as a gitignored folder a fresh working copy lacks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// The Studios connected to the app that a session outside every game can work in, by
/// `lane open` with their number or place (see `pick_studio`).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListStudios;

/// Saves the place open in the Studio the session works in, as File > Save does, through Roblox's
/// Studio MCP: a new version of a published place (never published), or its place file. Replies
/// with what happened, in a sentence.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SaveStudio {
    /// The version's title in the place's version history.
    pub notes: Option<String>,
}

/// The games in the app with a folder, which a session outside every game folder can name
/// (`Register::game`).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListGames;

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct GameInfo {
    pub name: String,
    /// Its places' names.
    pub places: Vec<String>,
}

/// Adds the Roblox project in `folder` to the app as a game, as an agent starting there does, for
/// one that started elsewhere, such as a scratch folder it made the project from. It sets no IDs
/// and reaches nothing on Roblox, so it needs no approval. Replies with the game and how to work
/// on it, in a sentence.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AddGame {
    /// Holds a project file, or lies in the git repo that does. Relative to the session's folder.
    pub folder: PathBuf,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct StudioChoice {
    /// Its number, as `lane open studio` and sync status take it.
    pub studio: u64,
    /// Its PlaceId; 0 for a place file or a new baseplate.
    pub place_id: u64,
    /// The place's name in Studio.
    pub name: String,
    /// The lane it is, as "Lobby lane 2"; None for one of the user's own Studios.
    pub lane: Option<String>,
}

/// The connected Studios as an agent reads them, a line each: "- 3: Lobby, place 123456, the
/// user's Studio".
pub fn studio_lines(studios: &[StudioChoice]) -> String {
    let line = |s: &StudioChoice| {
        let place = match s.place_id {
            0 => "a place file".to_string(),
            id => format!("place {id}"),
        };
        let whose = match &s.lane {
            Some(lane) => format!("{lane}'s Studio"),
            None => "the user's Studio".to_string(),
        };
        format!("- {}: {}, {place}, {whose}", s.studio, s.name)
    };
    studios.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// How a session outside every game picks a Studio, for `pick_studio`'s errors.
const PICK_STUDIO: &str =
    "Pick one with lane open: studio takes its number, place its name or place ID. You stay in it until it closes.";

/// `pick_studio`'s error when no Studio is connected.
const NO_STUDIO: &str = "No Studio is connected to Hangar for you to work in. Ask the user to open one, or open a \
                         published place, a baseplate or a place file with places open.";

/// The Studio a session outside every game works in: the one whose place name or ID is `place`,
/// else the only one connected. Never a guess between several, which the error lists.
pub fn pick_studio(studios: &[StudioChoice], place: Option<&str>) -> Result<u64, String> {
    let lines = studio_lines(studios);
    let Some(place) = place.map(str::trim) else {
        return match studios {
            [] => Err(NO_STUDIO.to_string()),
            [only] => Ok(only.studio),
            several => Err(format!("{} Studios are connected to Hangar. {PICK_STUDIO}\n{lines}", several.len())),
        };
    };
    let named = |s: &&StudioChoice| s.name.eq_ignore_ascii_case(place) || s.place_id.to_string() == place;
    let found: Vec<&StudioChoice> = studios.iter().filter(named).collect();
    match found.as_slice() {
        [only] => Ok(only.studio),
        // A place file opens in Studio first, as no Studio has it until then.
        [] if [".rbxl", ".rbxlx"].iter().any(|ext| place.to_lowercase().ends_with(ext)) => Err(format!(
            "No connected Studio has the place file {place}: places open file opens it. {PICK_STUDIO}\n{lines}"
        )),
        [] => Err(format!("No connected Studio has the place {place}. {PICK_STUDIO}\n{lines}")),
        several => Err(format!(
            "{} connected Studios have the place {place}; pick one by its number with lane open studio.\n{lines}",
            several.len()
        )),
    }
}

/// Adds a place to the session's game (`Add`), or links IDs to one it has (`Link`). Replies as a
/// cloud call does: `Pending` while it waits in the user's Inbox (Settings > Agents > Approve
/// place changes), `Running` once allowed, and `Done` with what changed in a sentence. It touches
/// only place entries and their IDs, never a place's sync or Protected switch.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PlaceChange {
    Add {
        /// Unique within the game.
        name: String,
        /// Its project folder, inside the agent's working directory; the game folder when absent.
        folder: Option<PathBuf>,
        #[serde(flatten)]
        link: PlaceLink,
    },
    Link {
        /// One of the game's places.
        place: String,
        #[serde(flatten)]
        link: PlaceLink,
    },
}

/// The IDs a place change sets: the place's ID in the `env` experience, and the game's
/// experiences (universe IDs), each only where the game has none yet.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct PlaceLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place_id: Option<u64>,
    /// The experience `place_id` belongs to; needed with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Env>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_universe: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_universe: Option<u64>,
}

/// Hangar sync for the session. `status`: its lane and the game's syncing places, and the Studios
/// `import` can read. `build`: a place file of `place` (default: the lane's place) from the
/// session's working copy, written to `path` inside it. `resolve`: settle the lane's divergences
/// (`keys`, none for all) for the files or for Studio. `select`: select in the lane's Studio what
/// the file at `path` makes. `import`: a new project at `path` (an empty folder inside the working
/// directory) from the place open in the Studio `studio` (a bridge id from `status`). `barrier`:
/// wait (10 s at most) until every Studio of the lane has applied the latest file change; replies
/// with that revision. `rojo`: what the app's engine does with Rojo in a lane that syncs with it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SyncCall {
    Status,
    Build {
        path: PathBuf,
        place: Option<String>,
    },
    Resolve {
        #[serde(default)]
        keys: Vec<String>,
        keep: Keep,
    },
    Select {
        path: PathBuf,
    },
    Import {
        studio: u64,
        path: PathBuf,
        /// The project's name; the folder's when absent.
        name: Option<String>,
    },
    Barrier,
    Rojo(RojoAction),
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SyncReply {
    Status {
        targets: Vec<TargetSync>,
        #[serde(default)]
        studios: Vec<OpenStudio>,
    },
    Built {
        built: PathBuf,
    },
    Resolved {
        resolved: String,
    },
    /// The instances selected, by their path in the place.
    Selected {
        selected: Vec<String>,
    },
    Imported {
        imported: PathBuf,
        /// Files and folders written, the project file among them.
        files: usize,
        skipped: Vec<String>,
    },
    /// Every Studio has applied this revision. `note`: what the Studio keeps as its own (see
    /// `Server::kept_once`), said once a Studio.
    Synced {
        synced: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A tool Hangar hears nothing from (Rojo, Argon) syncs the place: why the barrier cannot tell.
    Unverified {
        unverified: String,
    },
    Rojo {
        rojo: RojoDone,
    },
}

/// One place's or lane's sync.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct TargetSync {
    /// "Lobby", or "Lobby lane 2".
    pub target: String,
    /// The project folder it syncs from.
    #[serde(default)]
    pub folder: PathBuf,
    pub mode: SyncMode,
    pub state: SyncState,
    /// A tool server's port.
    pub port: Option<u16>,
    /// Hangar sync: changes synced since it started.
    pub revision: u64,
    /// Each Studio of it, and the revision it applied.
    pub studios: Vec<StudioSync>,
    /// Files Hangar sync could not load.
    pub errors: Vec<String>,
    /// The newest lines of its log.
    pub log: Vec<String>,
    /// Two-way sync: edits made in its Studio come back as file changes. Set by the user per place.
    #[serde(default)]
    pub writeback: bool,
    /// A live place: file changes never reach its Studio.
    #[serde(default)]
    pub protected: bool,
    /// File changes also reach a running playtest's server.
    #[serde(default)]
    pub playtest_sync: bool,
    /// Two-way sync is on but a Studio's bridge is too old to send edits back.
    #[serde(default)]
    pub one_way: bool,
    /// Where Studio and the files disagree; Studio edits there are held until resolved.
    #[serde(default)]
    pub diverged: Vec<Divergence>,
    /// The folder holding copies of files two-way sync overwrote or deleted.
    pub journal: Option<PathBuf>,
    /// Team Create: the user whose Studio syncs this place instead.
    pub locked_by: Option<String>,
    /// What to know or do about its sync: Rojo waits for an answer in Studio, or two tools sync it.
    pub warning: Option<String>,
    /// A lane or place that syncs with Rojo: where Rojo stands, and its backups.
    pub rojo: Option<RojoSync>,
}

impl TargetSync {
    /// The agent-facing subset of a host's status. Process IDs, selection and plugin details
    /// stay with the host. Only Hangar sync writes back or syncs into playtests.
    pub fn from_status(
        target: String,
        folder: PathBuf,
        mode: SyncMode,
        sync: hangar_core::SyncStatus,
        writeback: bool,
        protected: bool,
        playtest_sync: bool,
    ) -> Self {
        let hangar = mode == SyncMode::Hangar;
        Self {
            target,
            folder,
            mode,
            state: sync.state,
            port: sync.port,
            revision: sync.revision,
            studios: sync.studios.into_iter().map(|s| StudioSync { applied: s.applied, problem: s.problem }).collect(),
            errors: sync.errors,
            log: sync.log,
            writeback: hangar && writeback,
            protected,
            playtest_sync: hangar && playtest_sync,
            one_way: sync.one_way,
            diverged: sync.diverged,
            journal: sync.journal,
            locked_by: sync.locked_by,
            warning: sync.warning,
            rojo: sync.rojo,
        }
    }
}

/// Starts (`on`) or stops one of the game's places' own sync, as the tray's Sync menu does: `place`,
/// else the session's lane's place, else the game's only place. Replies with what happened, in a
/// sentence. A protected place's sync is the user's alone.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlaceSync {
    pub place: Option<String>,
    pub on: bool,
}

/// A sync's whole log, oldest first, as far as Hangar keeps it (2000 lines): a tool server's own
/// output (Rojo, Argon, a custom command) with its start and exit, or Hangar sync's. `place`: that
/// place's own sync; else the session's lane. At most `limit` of the newest lines (default 200).
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct SyncLog {
    pub place: Option<String>,
    pub limit: Option<u32>,
}

/// An image of the viewport of the Studio the session works in (its lane's, or in the game folder
/// the place's own, the user's): in Edit mode, framed on the part or model at `instance` (its path
/// in the place, "Workspace/Map/Door") or what the camera sees; with context `Client`, what a
/// playtest's player sees (bridge 18 in a solo playtest, where Edit mode reads the client's capture;
/// bridge 21 in multiplayer, where the client reads its own). `width` in pixels. `devices` (bridge 18, at most 6,
/// each a device id or `{id, orientation, resolution, density, scaling, label}`) takes one image
/// per simulated device and puts the device back after. `seconds` (bridge 21) makes it a storyboard:
/// `frames` captures (9 by default) spread evenly over that long, tiled into one image `width` wide.
/// `video` true records Studio's window instead (Windows only): an MP4 of its viewport, with the
/// sound Studio plays, over `seconds` (5 by default), and a storyboard of `frames` of its frames.
/// `record` records across calls instead (and needs no `video`): Start answers once the recording
/// has its first frame, with no images, and Stop ends it and answers with the video, which stops by
/// itself after RECORD_SECS. `video` naming a saved MP4 (in Hangar's videos or the agent's folder)
/// makes a new storyboard of it instead, from `from` to `to` seconds (all of it by default), and
/// needs no Studio. A still Studio cannot capture is taken from its shown window (see `Rendered`).
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Render {
    pub instance: Option<String>,
    pub width: Option<u32>,
    #[serde(default)]
    pub context: LuauContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
    #[serde(default)]
    pub format: ImageFormat,
    /// JPEG quality, 1 to 100; 90 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoAsk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Record>,
    /// With a video: Studio's window grows so its viewport fills the user's screen, up to a
    /// video's widest, while it records, then goes back. Only when the user's settings allow it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fullscreen: bool,
    /// With `instance`, where the camera looks from: degrees around it from its front (90 its
    /// right side) and above it (bridge 23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle: Option<[f64; 2]>,
    /// With a saved `video`: where its new storyboard starts and ends, in seconds into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<f64>,
}

impl Render {
    /// Whether it records a video rather than rendering images.
    pub fn records(&self) -> bool {
        self.video == Some(VideoAsk::Record(true)) || self.record.is_some()
    }

    /// Whether it starts a video with Studio's viewport filling the screen (a stop starts none).
    pub fn fills_screen(&self) -> bool {
        self.fullscreen && self.records() && self.record != Some(Record::Stop)
    }

    /// The saved video it makes a new storyboard of, as the call named it.
    pub fn saved(&self) -> Option<&Path> {
        match &self.video {
            Some(VideoAsk::Saved(path)) => Some(path),
            _ => None,
        }
    }
}

/// What `Render::video` asks: true records Studio's window, and a path names a saved MP4.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VideoAsk {
    Record(bool),
    Saved(PathBuf),
}

/// A still's width when none is asked for, and the widest (the bridge's RENDER_WIDTH and
/// MAX_RENDER_WIDTH).
pub const RENDER_WIDTH: u32 = 768;
pub const MAX_RENDER_WIDTH: u32 = 1600;

/// A video recorded across calls (see `Render::record`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Record {
    Start,
    Stop,
}

/// The longest a video started with `Record::Start` records before it stops by itself.
pub const RECORD_SECS: u64 = 120;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
}

/// The images a render saved, in Hangar's data folder: one, or one per device.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Rendered {
    pub images: Vec<RenderedImage>,
    /// In Edit mode with a sync, whether Studio had the latest file edits when it captured; None in
    /// a client, or where nothing syncs the place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<FilesSynced>,
    /// A storyboard's layout (its one image holds every frame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyboard: Option<Storyboard>,
    /// The video a render with `video` recorded; `images` then holds its storyboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<Video>,
    /// Set when Studio could not capture the still, so Hangar's app took it from Studio's window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<FromWindow>,
}

/// A still taken from Studio's window, as Studio could not capture it: `why` it could not, and
/// whether it shows the `viewport` alone rather than all of the window. It shows what the window
/// does, so BillboardGuis and SurfaceGuis, and Studio's own overlays too.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct FromWindow {
    pub why: String,
    pub viewport: bool,
}

/// How a storyboard's frames sit in its image: `columns` across, left to right then top to bottom,
/// each taken `at` milliseconds after the first, or for a video's, into the video. `same` when
/// every frame came out identical.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Storyboard {
    pub columns: u32,
    pub at: Vec<u32>,
    #[serde(default)]
    pub same: bool,
}

/// An MP4 a render recorded of Studio's window, in Hangar's data folder: `millis` long at `fps`
/// frames a second, `bytes` in size. `drawn` is how many frames Studio drew meanwhile; fewer than
/// the video holds means frames repeat. `viewport`: it shows the viewport alone; false when Hangar
/// could not find the viewport in the window, so it shows all of Studio's window.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Video {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub millis: u32,
    pub fps: u32,
    pub drawn: u32,
    pub bytes: u64,
    pub viewport: bool,
    /// What it holds of what Studio played; None from a Hangar that recorded no sound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<VideoSound>,
}

/// A video's sound: only what its Studio played, never another program.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoSound {
    Recorded,
    /// Studio played nothing the whole time.
    Silent,
    /// Windows could not record it: why.
    Missing(String),
}

/// Whether Studio had the latest file edits, as the sync barrier before a render found.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesSynced {
    /// It had applied every file edit.
    Synced,
    /// A tool Hangar hears nothing from (Rojo, Argon) syncs the place: why it cannot tell.
    Unverified(String),
    /// Sync could not finish: why. The image may show older files.
    Failed(String),
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RenderedImage {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    /// The device it shows, in a device render.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct StudioSync {
    pub applied: Option<u64>,
    /// Why it cannot sync.
    pub problem: Option<String>,
}

/// The skills index: every skill of the game.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ListSkills;

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub summary: String,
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
    /// The GitHub file it was imported from, if any.
    pub source: Option<String>,
    /// Whether the last update check found a newer version there; None when never checked.
    pub update: Option<bool>,
}

/// The agent's MCP client closed HangarMCP: the session ends, an unfinished task with it, and its
/// lane's Studio closes unless another session shares the lane.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct EndSession;

/// hangar-sync import: makes a Rojo project in `folder`, absolute and empty or new, from the place
/// open in the Studio `studio` names, else the one connected (see `pick`). Needs no session, like
/// `register`, since the folder need not be in any game. Answers `SyncReply::Imported`; a host
/// without it answers 404.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ImportFolder {
    pub folder: PathBuf,
    pub name: String,
    /// A connected Studio's bridge id or place name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio: Option<String>,
}

impl ImportFolder {
    /// The bridge of the Studio to import from: the one `studio` names, else the only one
    /// connected. Never a guess between several, since which connected last says nothing.
    pub fn pick(&self, studios: &[OpenStudio]) -> Result<u64, String> {
        let Some(named) = self.studio.as_deref().map(str::trim) else {
            return match studios {
                [] => Err("No Studio is connected. Connect one first.".into()),
                [only] => Ok(only.bridge),
                several => Err(format!(
                    "{} Studios are connected, so which place to import is unclear. Name one with --studio (its \
                     place name or bridge id), or use Import place in Hangar, which asks.",
                    several.len()
                )),
            };
        };
        let found: Vec<&OpenStudio> =
            studios.iter().filter(|s| s.name == named || s.bridge.to_string() == named).collect();
        match found.as_slice() {
            [only] => Ok(only.bridge),
            [] if studios.is_empty() => Err("No Studio is connected.".into()),
            [] => {
                let open: Vec<String> = studios.iter().map(|s| format!("{} (bridge {})", s.name, s.bridge)).collect();
                Err(format!("No connected Studio has the place or bridge id {named}. Open: {}.", open.join(", ")))
            }
            several => Err(format!("{} Studios have the place {named}; name one by its bridge id.", several.len())),
        }
    }
}

impl Call for Register {
    const OP: &'static str = "register";
    const TIMEOUT: Duration = Duration::from_secs(15);
    type Reply = Registered;
}

impl Call for ImportFolder {
    const OP: &'static str = "import";
    const TIMEOUT: Duration = Duration::from_secs(120);
    type Reply = SyncReply;
}

/// How long a client waits on a cloud call: the host answers within a held wait (about 45 s),
/// since allowed actions run in the background (`ActionReply::Running`); this is a backstop.
const CLOUD_TIMEOUT: u64 = 120;
/// How long a call that opens a Studio waits: longer than the host waits for the Studio and its
/// bridge (hangar-places checks it), so a bridge that never reports reaches the agent as the host's
/// own error rather than a timeout.
pub const STUDIO_OPEN_SECS: u64 = 300;

impl Call for WaitApproval {
    const OP: &'static str = "wait";
    const TIMEOUT: Duration = Duration::from_secs(CLOUD_TIMEOUT);
    type Reply = ActionReply;
}

/// The calls that go straight to one `Handler` method each: `Call` type => method -> reply, client
/// timeout in seconds, and optionally the function that gives a call's own (`Call::timeout`).
/// Generates the `Call` impls, the `Handler` trait and the server's dispatch.
macro_rules! calls {
    ($($(#[$doc:meta])* $call:ty => $method:ident -> $reply:ty, $secs:expr $(, $wait:path)?;)*) => {
        $(impl Call for $call {
            const OP: &'static str = stringify!($method);
            const TIMEOUT: Duration = Duration::from_secs($secs);
            type Reply = $reply;
            $(fn timeout(&self) -> Duration {
                $wait(self)
            })?
        })*

        /// What the host implements: the Hangar app all of it, hangar-sync serve the Studio and
        /// sync calls. Methods run on a thread of their own per call and may block (opening Studio,
        /// running an allowed action). Errors reach the agent as tool errors; a call the host does
        /// not offer answers 404.
        pub trait Handler: Send + Sync + 'static {
            /// Opens a session for an agent (see `Register`).
            fn register(&self, call: Register) -> Result<Registered, ControlError>;
            /// Where an approval stands right now. It must not wait for the user or for Roblox: the
            /// server holds waits and asks again after each `Notifier::notify`. It answers `Running`
            /// while an allowed action runs, and `Done` once it finished.
            fn approval(&self, _session: SessionId, _approval: ApprovalId) -> Result<ActionReply, ControlError> {
                Err(unoffered(WaitApproval::OP))
            }
            /// Makes a project from a Studio's place (see `ImportFolder`).
            fn import(&self, _call: ImportFolder) -> Result<SyncReply, ControlError> {
                Err(unoffered(ImportFolder::OP))
            }
            /// A call from `session` started (`true`) or ended (`false`). Every call that names a
            /// session comes through, approval waits included, so the host can tell which
            /// sessions are at work right now.
            fn calling(&self, _session: SessionId, _started: bool) {}
            $($(#[$doc])* fn $method(&self, _session: SessionId, _call: $call) -> Result<$reply, ControlError> {
                Err(unoffered(stringify!($method)))
            })*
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
    SetTask => task -> String, 15;
    /// Records a tool of the session's other Studio MCP server as it runs (see `UsedTool`).
    UsedTool => used_tool -> (), 15;
    /// Applies the game's rule: starts an allowed action and answers `Running`, or `Denied`, or
    /// `Pending`.
    ActionRequest => request -> ActionReply, CLOUD_TIMEOUT;
    /// Its own limit decides (`RunLuau::wait`), 90 s by default.
    RunLuau => run_luau -> LuauResult, 90, RunLuau::wait;
    /// Generating a model can take Roblox two minutes, after the host's sync barrier (10 s).
    StudioCall => studio -> StudioReply, 200;
    /// Its own limit decides (`LateCommand::wait`).
    LateCommand => late -> Value, 60, LateCommand::wait;
    /// Starting one can take the host 100 s: its barrier, the command and the server reporting.
    Playtest => playtest -> PlaytestStatus, 120;
    ReadOutput => output -> Output, 15;
    ListPlaces => places -> Vec<PlaceInfo>, 15;
    /// A local place that syncs waits for its Studio to connect (`STUDIO_OPEN_SECS`).
    OpenPlace => open_place -> String, STUDIO_OPEN_SECS;
    /// Opening may create the lane and open its Studio (`STUDIO_OPEN_SECS`).
    LaneCall => lane -> Option<Lane>, STUDIO_OPEN_SECS;
    /// Import and resolve may wait on Studio for a minute.
    SyncCall => sync -> SyncReply, 120;
    SyncLog => log -> Vec<String>, 15;
    /// Starting waits for a Rojo, Argon or custom server to listen.
    PlaceSync => place_sync -> String, 120;
    /// A client's render is captured in its playtest, then read in Edit mode: a minute each at most,
    /// after the host's sync barrier.
    Render => render -> Rendered, 150;
    ListSkills => skills -> Vec<SkillSummary>, 15;
    GetSkill => skill -> Skill, 15;
    Setup => setup -> SetupInfo, 30;
    /// Anything still waiting is denied. Ending an ended session is fine.
    EndSession => end -> (), 15;
    ListStudios => studios -> Vec<StudioChoice>, 15;
    /// Waits like a cloud call: `wait` takes a pending one.
    PlaceChange => place_change -> ActionReply, CLOUD_TIMEOUT;
    /// Waits as a place change does where the user is asked; `show` answers at once.
    AppCall => app -> ActionReply, CLOUD_TIMEOUT;
    ListGames => games -> Vec<GameInfo>, 15;
    AddGame => add_game -> String, 15;
    /// The host's sync barrier, then starting Roblox's Studio MCP, waiting for Studio to join it and a
    /// save to Roblox.
    SaveStudio => save_place -> String, 165;
}

/// The error for a call this host does not offer.
fn unoffered(op: &str) -> ControlError {
    ControlError::new(format!("This host does not offer {op}"), 404)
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn calls_keep_their_wire_shape_with_core_types() {
        let wire = json!({"action": "write_datastore", "env": "live",
            "params": {"datastore": "PlayerData", "entry": "1", "value": {"coins": 5}}});
        let request: ActionRequest = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(request.env, Some(Env::Live));
        assert_eq!(request.call.action(), Action::WriteData);
        let CloudCall::WriteDatastore { entry, users, .. } = &request.call else { panic!() };
        assert_eq!((entry.as_str(), users), ("1", &None), "left out, the entry keeps its users");
        // User IDs come as numbers or as read_datastore gives them.
        let users = json!({"action": "write_datastore", "params": {"datastore": "D", "entry": "1", "value": 1,
            "users": [5, "users/7"]}});
        let CloudCall::WriteDatastore { users, .. } = serde_json::from_value::<ActionRequest>(users).unwrap().call
        else {
            panic!()
        };
        assert_eq!(users, Some(vec![5, 7]));
        // Without users, the host reads the entry first to keep them, so the key needs both.
        let both = [("universe-datastores.objects", "read"), ("universe-datastores.objects", "update")];
        assert_eq!(request.call.scopes(), both);
        let mut back = serde_json::to_value(&request).unwrap();
        back["params"].as_object_mut().unwrap().retain(|_, value| !value.is_null() && value != &json!([]));
        assert_eq!(back, wire);

        let publish = json!({"action": "publish", "env": "test", "target": "Lobby", "params": {"place": "Lobby"}});
        let CloudCall::Publish { version_type, replace, .. } =
            serde_json::from_value::<ActionRequest>(publish).unwrap().call
        else {
            panic!()
        };
        assert_eq!((version_type, replace), (VersionType::Published, false), "nothing is replaced unless asked");
        // Products, passes and settings take their fields beside the id, and null removes a link.
        let edit = json!({"action": "edit_pass", "params": {"pass": 9, "price": 50, "icon": "vip.png"}});
        let CloudCall::EditPass { pass, fields } = serde_json::from_value::<ActionRequest>(edit).unwrap().call else {
            panic!()
        };
        assert_eq!((pass, fields.price, fields.icon), (9, Some(50), Some("vip.png".into())));
        let settings = json!({"action": "edit_settings", "params": {"name": "MyGame", "devices": {"vr": false},
            "social_links": {"discord": null, "roblox_group": {"uri": "https://example.com/g"}}}});
        let CloudCall::EditSettings { place: None, settings } =
            serde_json::from_value::<ActionRequest>(settings).unwrap().call
        else {
            panic!()
        };
        assert_eq!(
            (settings.name.as_deref(), &settings.devices),
            (Some("MyGame"), &BTreeMap::from([(Device::Vr, false)]))
        );
        assert_eq!(settings.social_links[&SocialLink::Discord], None);
        // Every name a rule lists is a call that rule gates, which is how agents learn the rules.
        let params = json!({"datastore": "D", "entry": "1", "value": "1", "amount": 1, "map": "M", "ttl_secs": 60,
            "queue": "Q", "read_id": "r", "asset": 1, "assets": [1], "version": 1, "file": "a.fbx", "name": "N",
            "type": "model", "product": 1, "pass": 1, "badge": 1, "topic": "t", "message": "m", "place": "Lobby",
            "code": "x", "user": "users/7", "display_reason": "r", "secret": "S"});
        for action in Action::ALL {
            for name in action.calls() {
                let call = json!({"action": name, "params": params});
                let request: ActionRequest = serde_json::from_value(call).unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(request.call.action(), action, "{name}");
            }
        }
        let ban = json!({"action": "ban_user", "params": {"user": "users/7", "display_reason": "Cheating"}});
        let CloudCall::BanUser { user, .. } = serde_json::from_value::<ActionRequest>(ban).unwrap().call else {
            panic!()
        };
        assert_eq!(user, 7, "a user ID comes as a number or as users/7");
        let unknown = json!({"action": "delete_universe", "env": "live", "target": "x", "params": {}});
        assert!(serde_json::from_value::<ActionRequest>(unknown).is_err());

        let place = PlaceInfo {
            name: "Lobby".into(),
            ids: PlaceIds { live: Some(1), test: None },
            folder: "C:/MyGame".into(),
            mode: SyncMode::Custom { command: "tool serve {project}".into() },
            sync: SyncState::Serving,
            lanes: 0,
            published_lanes: false,
        };
        let place = serde_json::to_value(place).unwrap();
        assert_eq!(
            (&place["sync"], &place["mode"]["custom"]["command"]),
            (&json!("serving"), &json!("tool serve {project}"))
        );
        let pull: SyncCall =
            serde_json::from_value(json!({"action": "rojo", "rojo": "pull", "preview": true})).unwrap();
        assert_eq!(pull, SyncCall::Rojo(RojoAction::Pull { preview: true }));
        // Each sync reply comes back as itself.
        let open = OpenStudio { bridge: 7, place_id: 0, universe_id: 0, name: "Lobby.rbxl".into(), syncs: None };
        for reply in [
            SyncReply::Status { targets: Vec::new(), studios: vec![open] },
            SyncReply::Built { built: "C:/MyGame/out.rbxl".into() },
            SyncReply::Resolved { resolved: "Resolved 2 in favor of Studio".into() },
            SyncReply::Selected { selected: vec!["Workspace/Door".into()] },
            SyncReply::Imported { imported: "C:/MyGame/Lobby".into(), files: 3, skipped: vec!["x: y".into()] },
            SyncReply::Synced { synced: 7, note: None },
            SyncReply::Synced { synced: 7, note: Some("Workspace.RejectCharacterDeletions".into()) },
            SyncReply::Unverified { unverified: "Rojo syncs this place".into() },
            SyncReply::Rojo { rojo: RojoDone { message: "Rojo is connected".into(), pulled: None } },
        ] {
            assert_eq!(serde_json::from_value::<SyncReply>(serde_json::to_value(&reply).unwrap()).unwrap(), reply);
        }
        let line =
            OutputLine { seq: 1, level: Level::Output, context: LuauContext::Server, text: "hi".into(), plugin: false };
        assert_eq!(serde_json::to_value(&line).unwrap()["level"], "output");
        assert_eq!(serde_json::to_value(line).unwrap()["context"], "server");
        assert_eq!(serde_json::to_value(Studio::Hidden).unwrap(), "hidden");
    }

    #[test]
    fn a_registration_from_a_newer_host_skips_what_this_build_does_not_know() {
        // An action, a rule, a guidance block and a sync mode added after this build, as an older
        // HangarMCP still running after Hangar updated reads them when it registers again.
        let place = |mode: Value| json!({"name": "Lobby", "ids": {"live": 1}, "folder": "C:/MyGame", "mode": mode, "sync": "off", "lanes": 0});
        let wire = json!({
            "session": 3, "workspace": "MyGame", "skills": [], "host": "app",
            "sides": [
                {"env": "test", "key": true, "rules": [["read_datastore", "allow"], ["delete_universe", "allow"],
                    ["publish", "sometimes"]], "missing": ["delete_universe", "publish"]},
                {"env": "staging", "rules": []},
            ],
            "places": [place(json!("hangar")), place(json!("lune"))],
            "guidance": {"studio": "Mine.", "new_block": "Theirs."},
        });
        let registered: Registered = serde_json::from_value(wire).unwrap();
        assert_eq!(registered.session, SessionId(3));
        let [side] = registered.sides.as_slice() else { panic!("{:?}", registered.sides) };
        assert_eq!((side.env, side.key), (Env::Test, true));
        assert_eq!(side.rules, [(Action::ReadData, Rule::Allow)]);
        assert_eq!(side.missing, [Action::Publish]);
        assert_eq!(registered.places.len(), 1);
        assert_eq!(registered.guidance, BTreeMap::from([(Block::Studio, "Mine.".to_string())]));
        // What this build writes reads back whole.
        let back: Registered = serde_json::from_value(serde_json::to_value(&registered).unwrap()).unwrap();
        assert_eq!(back, registered);
    }

    #[test]
    fn import_takes_the_named_studio_and_never_guesses() {
        let studio =
            |bridge, name: &str| OpenStudio { bridge, place_id: 0, universe_id: 0, name: name.into(), syncs: None };
        let studios = [studio(3, "Lobby"), studio(4, "Shop"), studio(5, "Shop")];
        let import = |named: Option<&str>| ImportFolder {
            folder: "C:/MyGame/Lobby".into(),
            name: "Lobby".into(),
            studio: named.map(Into::into),
        };
        assert_eq!(import(None).pick(&studios[..1]), Ok(3));
        assert!(import(None).pick(&studios).unwrap_err().contains("--studio"));
        assert_eq!(import(Some("Lobby")).pick(&studios), Ok(3));
        assert_eq!(import(Some("5")).pick(&studios), Ok(5));
        assert!(import(Some("Shop")).pick(&studios).unwrap_err().contains("bridge id"));
        assert!(import(Some("Arena")).pick(&studios).unwrap_err().contains("Lobby (bridge 3)"));
    }

    #[test]
    fn a_session_outside_every_game_takes_the_only_studio_or_picks_by_number_or_place() {
        let studio = |studio, place_id, name: &str| StudioChoice { studio, place_id, name: name.into(), lane: None };
        let arena = StudioChoice { lane: Some("Arena lane 1".into()), ..studio(7, 0, "Arena") };
        let studios = [studio(3, 123456, "Lobby"), arena];
        assert_eq!(pick_studio(&studios[..1], None), Ok(3));
        assert_eq!(
            pick_studio(&studios, None).unwrap_err(),
            "2 Studios are connected to Hangar. Pick one with lane open: studio takes its number, place its name or \
             place ID. You stay in it until it closes.\n\
             - 3: Lobby, place 123456, the user's Studio\n\
             - 7: Arena, a place file, Arena lane 1's Studio"
        );
        assert_eq!(pick_studio(&studios, Some("arena")), Ok(7));
        assert_eq!(pick_studio(&studios, Some("123456")), Ok(3));
        assert!(pick_studio(&studios, Some("Shop")).unwrap_err().starts_with("No connected Studio has the place Shop"));
        let file = pick_studio(&studios, Some("Shop.rbxl")).unwrap_err();
        assert!(file.contains("places open file opens it"), "{file}");
        assert!(pick_studio(&[], None).unwrap_err().starts_with("No Studio is connected"));
    }

    #[test]
    fn video_records_when_true_and_names_a_saved_one_as_a_path() {
        let render = |video: Value| serde_json::from_value::<Render>(json!({ "video": video })).unwrap();
        let recorded = render(json!(true));
        assert!(recorded.records() && recorded.saved().is_none());
        assert_eq!(serde_json::to_value(&recorded).unwrap()["video"], json!(true), "as older hosts read it");
        let saved = render(json!("videos/video-1.mp4"));
        assert!(!saved.records());
        assert_eq!(saved.saved(), Some(Path::new("videos/video-1.mp4")));
        assert!(!render(json!(false)).records());
    }
}

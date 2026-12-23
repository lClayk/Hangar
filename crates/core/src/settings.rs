//! The user's app settings, saved as settings.json in Hangar's data folder:
//! `HANGAR_DATA_DIR` when set (isolated test profiles), else `%LOCALAPPDATA%\Hangar`.

use std::path::{Component, Path, PathBuf};
use std::{env, fs, io};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::command::Command;
use crate::store::{SetAside, set_aside, without_bom, write_atomic};
use crate::{PlaceIds, Rule, SyncMode, WorkspaceId};

/// A setting with a few named options, shown as a segmented control.
pub trait Choice: Copy + PartialEq + 'static {
    const ALL: &'static [Self];
    fn label(self) -> &'static str;
}

/// Declares a settings enum with its options, in the order they show, and their labels. The first
/// option is the default, unless `default X` follows the name.
macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $first:ident => $first_label:literal $(, $variant:ident => $label:literal)* $(,)? }) => {
        choice!($(#[$doc])* $name default $first { $first => $first_label $(, $variant => $label)* });
    };
    ($(#[$doc:meta])* $name:ident default $default:ident { $($variant:ident => $label:literal),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)*
        }

        impl Default for $name {
            fn default() -> Self {
                $name::$default
            }
        }

        impl Choice for $name {
            const ALL: &'static [Self] = &[$($name::$variant,)*];
            fn label(self) -> &'static str {
                match self {
                    $($name::$variant => $label,)*
                }
            }
        }
    };
}

choice!(
    /// The window's look. Obsidian, Graphite, Midnight and Espresso are solid; the gradients draw
    /// a gradient behind the window, the halftones a built-in picture, and Custom one of the user's
    /// pictures (`Settings::background`).
    Theme {
        Obsidian => "Obsidian",
        Graphite => "Graphite",
        Midnight => "Midnight",
        Espresso => "Espresso",
        VioletDaybreak => "Violet Daybreak",
        PeachSunrise => "Peach Sunrise",
        LagoonMorning => "Lagoon Morning",
        StarRiver => "Star River",
        EmberDusk => "Ember Dusk",
        SeafoamNoon => "Seafoam Noon",
        DuneAfternoon => "Dune Afternoon",
        GlacierMorning => "Glacier Morning",
        OrchidEvening => "Orchid Evening",
        ForestDawn => "Forest Dawn",
        AuroraNight => "Aurora Night",
        CoralTwilight => "Coral Twilight",
        Paris => "Paris",
        GreatWall => "Great Wall",
        Rome => "Rome",
        Liberty => "Liberty",
        Fuji => "Fuji",
        London => "London",
        Dubai => "Dubai",
        Berlin => "Berlin",
        Custom => "Custom",
    }
);

choice!(
    /// When Hangar closes a Studio no agent has used for a while.
    IdleClose default Never { Minutes10 => "10 min", Minutes30 => "30 min", Hour => "1 hour", Never => "Never" }
);

choice!(
    /// Whether a playtest in a Studio Hangar runs keeps the user's cursor, so Studio's mouse lock
    /// never moves it into the game view: as each agent chooses for its lane, or always, or never.
    KeepCursor { Agent => "Agent", Always => "Always", Never => "Never" }
);

impl KeepCursor {
    /// Whether a Studio keeps the cursor, hidden or shown, given what its agent chose, if anything.
    /// An agent that did not say keeps it while hidden. Always keeps every hidden one, and a shown
    /// one only when its agent asked.
    pub fn keeps(self, agent: Option<bool>, hidden: bool) -> bool {
        match self {
            KeepCursor::Agent => agent.unwrap_or(hidden),
            KeepCursor::Always => hidden || agent == Some(true),
            KeepCursor::Never => false,
        }
    }
}

choice!(
    /// Where a script an Output line names opens: Detect picks the first editor found, System
    /// opens the file without its line.
    Editor { Detect => "Detect", VsCode => "VS Code", Cursor => "Cursor", Zed => "Zed", Windsurf => "Windsurf", System => "System" }
);

choice!(
    /// What happens to an approval nobody answers.
    Unanswered { Wait => "Keep waiting", Deny10 => "Deny after 10 min", Deny60 => "Deny after 1 hour" }
);

choice!(
    /// Light or dark, for the solid and gradient themes, or whichever the system uses (the
    /// default). Pictures always draw dark.
    ColorMode default System { Dark => "Dark", Light => "Light", System => "System" }
);

choice!(
    /// Whose Studio tools agents get: Hangar's own, or another Studio MCP server that each agent's
    /// HangarMCP runs and lists in their place, beside Hangar's own tools for tasks, places, lanes,
    /// sync and Open Cloud (`StudioTools::server`).
    StudioTools {
        Hangar => "Hangar",
        Roblox => "Roblox Studio MCP",
        RobloxStudioMcp => "robloxstudio-mcp",
    }
);

impl StudioTools {
    /// How HangarMCP starts this choice's server, as a program and its arguments: None for
    /// Hangar's own tools. For Roblox's Studio MCP the program is `roblox` (StudioMCP, which Studio
    /// installs); where that is not found, nothing, so the agent hears it could not start.
    pub fn server(self, roblox: Option<&Path>) -> Option<Vec<String>> {
        match self {
            StudioTools::Hangar => None,
            StudioTools::Roblox => Some(roblox.map(|exe| exe.to_string_lossy().into_owned()).into_iter().collect()),
            // Node's npx, a .cmd file on Windows, which a process starts only by its full name.
            StudioTools::RobloxStudioMcp => Some(
                [
                    if cfg!(windows) { "npx.cmd" } else { "npx" },
                    "-y",
                    "@chrrxs/robloxstudio-mcp@latest",
                    "--auto-install-plugin",
                ]
                .map(String::from)
                .to_vec(),
            ),
        }
    }
}

choice!(
    /// Whether a new agent's Studio opens shown or hidden: as its agent asks (shown when it does
    /// not say), or always shown, or always hidden.
    NewStudios { Agent => "Agent", Shown => "Shown", Hidden => "Hidden" }
);

impl NewStudios {
    /// Whether a new Studio opens hidden, given what its agent asked for, if anything.
    pub fn hidden(self, agent: Option<bool>) -> bool {
        match self {
            NewStudios::Agent => agent.unwrap_or(false),
            NewStudios::Shown => false,
            NewStudios::Hidden => true,
        }
    }
}

choice!(
    /// What the title bar's switcher picks: a workspace of games shown together
    /// (`Workspace::group`), the default, or one game at a time.
    Switcher default Workspaces { Games => "Games", Workspaces => "Workspaces" }
);

choice!(
    /// How early keys show as expiring.
    ExpiryWarning default TwoWeeks { Week => "1 week", TwoWeeks => "2 weeks", Month => "1 month" }
);

impl ExpiryWarning {
    pub fn days(self) -> u64 {
        match self {
            ExpiryWarning::Week => 7,
            ExpiryWarning::TwoWeeks => 14,
            ExpiryWarning::Month => 30,
        }
    }
}

choice!(
    /// The sync tool a new place starts with.
    SyncTool { Hangar => "Hangar", Rojo => "Rojo", Argon => "Argon" }
);

/// What a new place starts with, wherever it is added (Add place, the imports, the places a new
/// game's folder holds). Places already added keep their own switches.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewPlaces {
    pub sync: SyncTool,
    pub two_way: bool,
    /// A new live place starts Protected, so files never reach its Studio. Off by default. Saved as
    /// `protect_live`: builds from before it started off saved their default, on, as `protected`,
    /// which kept protecting every place added since, once it went live.
    pub protect_live: bool,
}

impl Default for NewPlaces {
    fn default() -> Self {
        NewPlaces { sync: SyncTool::Hangar, two_way: true, protect_live: false }
    }
}

impl NewPlaces {
    pub fn mode(self) -> SyncMode {
        match self.sync {
            SyncTool::Hangar => SyncMode::Hangar,
            SyncTool::Rojo => SyncMode::Rojo,
            SyncTool::Argon => SyncMode::Argon,
        }
    }

    /// The command adding place `name` with these switches, synced in `mode` (None: the default
    /// tool).
    pub fn add(
        self,
        workspace: WorkspaceId,
        name: String,
        ids: PlaceIds,
        folder: PathBuf,
        project: Option<String>,
        mode: Option<SyncMode>,
    ) -> Command {
        let mode = mode.unwrap_or_else(|| self.mode());
        let (two_way, protected) = (self.two_way, self.protect_live);
        Command::AddPlace { workspace, name, ids, folder, project, mode, two_way, protected }
    }

    /// The command adding game `name` for the live experience `live`, with `places` (name, live place
    /// ID, folder, chosen project file) synced by the default tool with these switches.
    pub fn add_game(self, name: String, live: u64, places: Vec<(String, u64, PathBuf, Option<String>)>) -> Command {
        Command::AddGame { name, live, places, mode: self.mode(), two_way: self.two_way, protected: self.protect_live }
    }
}

impl Choice for Rule {
    const ALL: &'static [Rule] = &Rule::ALL;
    fn label(self) -> &'static str {
        Rule::label(self)
    }
}

/// What agents may change in Hangar itself: the user's rule for each part (`app_tool::Touches` says
/// what belongs to which). Keys and approvals are in none, as they are only the user's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentChanges {
    pub preferences: Rule,
    pub places: Rule,
    pub safeguards: Rule,
    pub removing: Rule,
}

impl Default for AgentChanges {
    fn default() -> Self {
        AgentChanges { preferences: Rule::Allow, places: Rule::Ask, safeguards: Rule::Ask, removing: Rule::Ask }
    }
}

/// Windows notifications, shown while Hangar is not in front.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Notify {
    pub approvals: bool,
    pub finished: bool,
    pub failed: bool,
    pub expiring: bool,
}

impl Default for Notify {
    fn default() -> Self {
        Notify { approvals: true, finished: true, failed: true, expiring: true }
    }
}

/// Fields missing from the file, or one this version can't read (a removed theme), fall back to
/// their defaults, and the others survive (`Settings::read`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    /// Whether a solid theme draws light or dark.
    pub mode: ColorMode,
    /// The picture `Theme::Custom` shows, one of `pictures`.
    pub background: Option<String>,
    /// The user's saved pictures: Hangar's own copies, file names in the data folder
    /// (`custom_background`), so moving the originals breaks nothing.
    pub pictures: Vec<String>,
    pub switcher: Switcher,
    /// Whether a new agent's Studio opens shown or hidden.
    pub new_studios: NewStudios,
    /// Whose Studio tools agents get; agents that connect after a change get the new choice.
    pub studio_tools: StudioTools,
    pub idle_close: IdleClose,
    pub keep_cursor: KeepCursor,
    /// Hidden Studios make sound. Off by default: Hangar mutes them (Windows only).
    pub hidden_sound: bool,
    /// Labs, off by default: a Studio opened hidden runs on a Windows desktop of Hangar's own, so it
    /// never flashes up or takes the focus, and showing it opens it again (Windows only).
    pub hidden_desktop: bool,
    /// Labs, off by default: every hidden Studio rests once nothing uses it, not only a lane's
    /// (Windows only).
    pub rest_all_studios: bool,
    /// Agents may record a video with `fullscreen`: Studio's viewport grows to the user's screen
    /// while it records. Off by default (Windows only).
    pub fullscreen_recordings: bool,
    pub editor: Editor,
    /// A synced script opened in Studio opens in `editor` instead, as Rojo's "Open Scripts
    /// Externally" does. Off by default.
    pub open_scripts: bool,
    pub unanswered: Unanswered,
    pub agent_changes: AgentChanges,
    /// Allow is off for an upload whose file changed after the agent asked, so only what the user
    /// saw is uploaded. Off by default: the approval only says it changed.
    pub refuse_changed_uploads: bool,
    pub expiry_warning: ExpiryWarning,
    pub notify: Notify,
    pub new_places: NewPlaces,
    /// Places may send file edits into a running playtest's server (each place's Playtest sync).
    /// Advanced and off: running scripts keep their old code, so it suits builds and values.
    pub playtest_sync: bool,
    /// The setup was finished once, its privacy step answered. Nothing is sent before that, whatever the switches say.
    pub welcomed: bool,
    /// The daily count of active installs (no ID). Off until the user opts in, like the others: it
    /// keeps `count.json` on the device, which needs consent.
    pub count_installs: bool,
    /// Anonymous usage analytics. Off until the user opts in.
    pub usage_data: bool,
    pub crash_reports: bool,
    /// App updates also offer pre-releases.
    pub beta_updates: bool,
    /// Hangar asks GitHub for a newer release only when the user clicks Check for updates. Off by
    /// default: it also asks on start and every six hours (Automatic update checks).
    pub update_checks_off: bool,
    /// Games whose setup checklist on Overview the user put away.
    pub setup_hidden: Vec<crate::WorkspaceId>,
    /// The guidance blocks the user rewrote (Settings > Advanced).
    pub guidance: crate::guidance::Guidance,
}

impl Settings {
    pub fn load() -> Settings {
        file().and_then(|path| fs::read(path).ok()).and_then(|bytes| Settings::read(&bytes)).unwrap_or_default()
    }

    /// `load` for the host's start: a file that is not settings at all (not a JSON object) is
    /// moved aside first, so the next save cannot overwrite the user's choices in it. The second
    /// value is where it went, for the log and a notice.
    pub fn load_or_set_aside(now: std::time::SystemTime) -> (Settings, Option<SetAside>) {
        let Some(path) = file() else { return (Settings::default(), None) };
        let Ok(bytes) = fs::read(&path) else { return (Settings::default(), None) };
        if let Some(settings) = Settings::read(&bytes) {
            return (settings, None);
        }
        let error =
            serde_json::from_slice::<Map<String, Value>>(&bytes).err().map_or_else(String::new, |e| e.to_string());
        let set = set_aside(&path, now).ok().map(|path| SetAside { path, error });
        (Settings::default(), set)
    }

    /// Reads the file field by field: a field this version can't read keeps its default instead
    /// of losing the whole file. None when it is not a JSON object. Settings from before several
    /// pictures could be saved list none, only the one shown. A UTF-8 BOM, as some editors save,
    /// is skipped.
    fn read(bytes: &[u8]) -> Option<Settings> {
        let fields: Map<String, Value> = serde_json::from_slice(without_bom(bytes)).ok()?;
        let direct = !fields.contains_key("agent_changes") && fields.get("place_changes_direct") == Some(&true.into());
        let mut settings = match serde_json::from_value(Value::Object(fields.clone())) {
            Ok(settings) => settings,
            Err(_) => {
                let mut kept = Map::new();
                for (name, value) in fields {
                    kept.insert(name.clone(), value);
                    if serde_json::from_value::<Settings>(Value::Object(kept.clone())).is_err() {
                        kept.remove(&name);
                    }
                }
                serde_json::from_value::<Settings>(Value::Object(kept)).ok()?
            }
        };
        // Before `agent_changes`, one switch let agents add and link places at once.
        if direct {
            settings.agent_changes.places = Rule::Allow;
        }
        if let Some(shown) = &settings.background
            && !settings.pictures.contains(shown)
        {
            settings.pictures.push(shown.clone());
        }
        Some(settings)
    }

    /// Writes the settings, replacing the file whole so a crash never leaves half of it.
    pub fn save(&self) -> io::Result<()> {
        let path = file().ok_or_else(|| io::Error::other("no data folder"))?;
        write_atomic(&path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Where Hangar keeps its data. `HANGAR_DATA_DIR` is made absolute (`normal`), so it stays put
/// when the working directory changes and each spelling of a folder is one profile.
pub fn data_dir() -> Option<PathBuf> {
    match env::var_os("HANGAR_DATA_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(normal(Path::new(&dir))),
        None if cfg!(target_os = "macos") => {
            Some(PathBuf::from(env::var_os("HOME")?).join("Library/Application Support/Hangar"))
        }
        None if cfg!(windows) => Some(PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Hangar")),
        // Linux, for hangar-sync: XDG's data folder.
        None => {
            let xdg = env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()).map(PathBuf::from);
            Some(xdg.or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".local/share")))?.join("Hangar"))
        }
    }
}

/// `dir` made absolute, without `.` or `..` parts or a trailing separator, and once it exists with
/// links, short names and a `\\?\` prefix resolved, so every spelling of one folder names the same
/// data folder, and so the same host (the app hashes it, ignoring case).
fn normal(dir: &Path) -> PathBuf {
    let lexical = lexical(dir);
    fs::canonicalize(&lexical).map_or(lexical, unverbatim)
}

/// A path `fs::canonicalize` gave, without the `\\?\` prefix it adds on Windows.
fn unverbatim(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else { return path };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(drive) if drive.as_bytes().get(1) == Some(&b':') => PathBuf::from(drive),
        _ => path,
    }
}

/// `dir` made absolute, without `.` or `..` parts or a trailing separator, for a folder not made yet.
fn lexical(dir: &Path) -> PathBuf {
    let absolute = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut normal = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            part => normal.push(part),
        }
    }
    normal
}

/// Where a picture Hangar keeps lives: one named in `Settings::pictures`, or a game's icon. Only a
/// plain file name resolves, so a hand-edited setting can't reach outside the data folder.
pub fn custom_background(name: &str) -> Option<PathBuf> {
    let plain = Path::new(name).file_name().is_some_and(|file| file == name);
    data_dir().filter(|_| plain).map(|dir| dir.join(name))
}

fn file() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falling back to every default would also undo the user's privacy choices and lose their picture.
    #[test]
    fn a_field_that_cannot_be_read_keeps_only_itself_default() {
        let settings = Settings::read(
            br#"{"theme": "colosseum", "background": "background.jpg", "welcomed": true, "count_installs": true,
                "idle_close": 5, "usage_data": true}"#,
        )
        .unwrap();
        assert!(
            settings.theme == Theme::Obsidian && settings.welcomed && settings.count_installs && settings.usage_data
        );
        assert_eq!(settings.idle_close, IdleClose::default(), "a value of the wrong type");
        assert_eq!(settings.pictures, ["background.jpg"]);
        assert_eq!(settings.expiry_warning, ExpiryWarning::TwoWeeks, "the default, though listed second");
        assert!(Settings::read(b"{\"welcomed\": tru").is_none(), "not JSON: the host moves it aside");
        assert!(Settings::read(b"\xEF\xBB\xBF{\"welcomed\": true}").unwrap().welcomed, "a BOM is skipped");
        assert_eq!(settings.switcher, Switcher::Workspaces, "the default, though listed second");
        let single = Settings::read(br#"{"switcher": "games"}"#).unwrap();
        assert_eq!(single.switcher, Switcher::Games);
    }

    /// Builds before Protect live places started off saved it on, though the user never chose it.
    #[test]
    fn protect_live_places_starts_off_even_where_an_old_build_saved_it_on() {
        let old = Settings::read(br#"{"new_places": {"sync": "rojo", "protected": true}}"#).unwrap();
        assert!(!old.new_places.protect_live);
        assert_eq!(old.new_places.sync, SyncTool::Rojo, "the rest is kept");
        let chosen = Settings::read(br#"{"new_places": {"protect_live": true}}"#).unwrap();
        assert!(chosen.new_places.protect_live);
    }

    #[test]
    fn place_changes_once_let_through_stay_allowed() {
        let old = Settings::read(br#"{"place_changes_direct": true}"#).unwrap();
        assert_eq!(old.agent_changes, AgentChanges { places: Rule::Allow, ..AgentChanges::default() });
    }

    /// Two spellings of one folder would start two hosts on it.
    #[test]
    fn each_spelling_of_a_data_folder_is_the_same_folder() {
        // Compared as text: paths compare equal by their parts, trailing separator or not.
        let made = tempfile::tempdir().unwrap();
        let unmade = made.path().join("Hangar");
        for dir in [made.path(), unmade.as_path()] {
            let one = normal(dir);
            let trailing = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
            assert_eq!(normal(Path::new(&trailing)).as_os_str(), one.as_os_str());
            assert_eq!(normal(&dir.join(".").join("Lobby").join("..")).as_os_str(), one.as_os_str());
            assert!(!one.to_string_lossy().starts_with(r"\\?\"), "{one:?}");
        }
        if cfg!(windows) {
            let verbatim = format!(r"\\?\{}", normal(made.path()).display());
            assert_eq!(normal(Path::new(&verbatim)).as_os_str(), normal(made.path()).as_os_str());
        }
    }

    #[test]
    fn a_bad_file_moves_aside_under_a_new_name_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let path = dir.path().join("settings.json");
        let mut moved = Vec::new();
        for _ in 0..2 {
            fs::write(&path, "{").unwrap();
            moved.push(set_aside(&path, now).unwrap());
        }
        assert!(!path.exists());
        assert_eq!(moved[0].file_name().unwrap(), "settings.1800000000.bad.json");
        assert_ne!(moved[0], moved[1], "a second bad file keeps the first");
        assert!(moved.iter().all(|path| path.is_file()));
    }

    #[test]
    fn keep_cursor_follows_the_agent_within_the_users_setting() {
        use KeepCursor::*;
        // (setting, agent's choice, hidden, keeps)
        let cases = [
            (Agent, None, true, true),
            (Agent, None, false, false),
            (Agent, Some(true), false, true),
            (Agent, Some(false), true, false),
            (Always, Some(false), true, true),
            (Always, None, false, false),
            (Always, Some(true), false, true),
            (Never, Some(true), true, false),
        ];
        for (setting, agent, hidden, keeps) in cases {
            assert_eq!(setting.keeps(agent, hidden), keeps, "{setting:?} {agent:?} hidden {hidden}");
        }
    }

    #[test]
    fn a_new_studio_shows_unless_its_agent_or_the_user_hides_it() {
        assert!(!NewStudios::Agent.hidden(None), "an agent that does not say gets a shown Studio");
        assert!(NewStudios::Agent.hidden(Some(true)));
        assert!(!NewStudios::Shown.hidden(Some(true)), "the user's setting wins");
        assert!(NewStudios::Hidden.hidden(Some(false)));
    }
}

//! The user's app settings, saved as settings.json in Hangar's data folder:
//! `HANGAR_DATA_DIR` when set (isolated test profiles), else `%LOCALAPPDATA%\Hangar`.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde::{Deserialize, Deserializer, Serialize};

use crate::command::Command;
use crate::{PlaceIds, SyncMode, WorkspaceId};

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
    IdleClose { Minutes10 => "10 min", Minutes30 => "30 min", Hour => "1 hour", Never => "Never" }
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
    /// Light or dark, for the solid and gradient themes, or whichever the system uses. Pictures
    /// always draw dark.
    ColorMode { Dark => "Dark", Light => "Light", System => "System" }
);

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
    /// A new live place starts Protected: files never reach its Studio until it is turned off.
    pub protected: bool,
}

impl Default for NewPlaces {
    fn default() -> Self {
        NewPlaces { sync: SyncTool::Hangar, two_way: true, protected: false }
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
        mode: Option<SyncMode>,
    ) -> Command {
        let mode = mode.unwrap_or_else(|| self.mode());
        Command::AddPlace { workspace, name, ids, folder, mode, two_way: self.two_way, protected: self.protected }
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

/// Fields missing from the file, or a file that can't be read, fall back to the defaults.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(deserialize_with = "theme")]
    pub theme: Theme,
    /// Whether a solid theme draws light or dark.
    pub mode: ColorMode,
    /// The picture `Theme::Custom` shows, one of `pictures`.
    pub background: Option<String>,
    /// The user's saved pictures: Hangar's own copies, file names in the data folder
    /// (`custom_background`), so moving the originals breaks nothing.
    pub pictures: Vec<String>,
    /// Leave done and ended agents out of the sidebar.
    pub hide_finished: bool,
    pub switcher: Switcher,
    /// Show a new agent's Studio instead of keeping it hidden.
    pub show_new_studios: bool,
    pub idle_close: IdleClose,
    pub keep_cursor: KeepCursor,
    pub editor: Editor,
    pub unanswered: Unanswered,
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
    /// Games whose setup checklist on Overview the user put away.
    pub setup_hidden: Vec<crate::WorkspaceId>,
    /// The guidance blocks the user rewrote (Settings > Advanced).
    pub guidance: crate::guidance::Guidance,
}

/// A theme this version doesn't have (a removed picture) reads as the default, so the other
/// settings survive it.
fn theme<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Theme, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(deserializer)?).unwrap_or_default())
}

impl Settings {
    pub fn load() -> Settings {
        file().and_then(|path| fs::read(path).ok()).and_then(|bytes| Settings::read(&bytes)).unwrap_or_default()
    }

    /// Settings from before several pictures could be saved list none, only the one shown.
    fn read(bytes: &[u8]) -> Option<Settings> {
        let mut settings: Settings = serde_json::from_slice(bytes).ok()?;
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
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(temp, path)
    }
}

/// Where Hangar keeps its data. A relative `HANGAR_DATA_DIR` is made absolute, so it stays put
/// when the working directory changes.
pub fn data_dir() -> Option<PathBuf> {
    match env::var_os("HANGAR_DATA_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(std::path::absolute(&dir).unwrap_or_else(|_| PathBuf::from(dir))),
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
    fn older_settings_keep_everything_but_a_removed_theme() {
        let settings = Settings::read(
            br#"{"theme": "colosseum", "background": "background.jpg", "welcomed": true, "count_installs": true}"#,
        )
        .unwrap();
        assert!(settings.theme == Theme::Obsidian && settings.welcomed && settings.count_installs);
        assert_eq!(settings.pictures, ["background.jpg"]);
        assert_eq!(settings.expiry_warning, ExpiryWarning::TwoWeeks, "the default, though listed second");
        assert_eq!(settings.switcher, Switcher::Workspaces, "the default, though listed second");
        let single = Settings::read(br#"{"switcher": "games"}"#).unwrap();
        assert_eq!(single.switcher, Switcher::Games);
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
}

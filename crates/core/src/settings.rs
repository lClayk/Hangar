//! The user's app settings, saved as settings.json in Hangar's data folder:
//! `HANGAR_DATA_DIR` when set (isolated test profiles), else `%LOCALAPPDATA%\Hangar`.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde::{Deserialize, Serialize};

use crate::command::Command;
use crate::{PlaceIds, SyncMode, WorkspaceId};

/// A setting with a few named options, shown as a segmented control.
pub trait Choice: Copy + PartialEq + 'static {
    const ALL: &'static [Self];
    fn label(self) -> &'static str;
}

/// Declares a settings enum with its options and labels; the first option is the default.
macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $first:ident => $first_label:literal $(, $variant:ident => $label:literal)* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            #[default]
            $first,
            $($variant,)*
        }

        impl Choice for $name {
            const ALL: &'static [Self] = &[$name::$first, $($name::$variant,)*];
            fn label(self) -> &'static str {
                match self {
                    $name::$first => $first_label,
                    $($name::$variant => $label,)*
                }
            }
        }
    };
}

choice!(
    /// The window's look. Obsidian and Graphite are solid grays; the rest draw a gradient or a
    /// picture behind the window, and Custom draws the user's own picture (`Settings::background`).
    Theme {
        Obsidian => "Obsidian",
        Graphite => "Graphite",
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
        Laurel => "Laurel",
        Aqueduct => "Aqueduct",
        Athena => "Athena",
        Frieze => "Frieze",
        Temple => "Temple",
        Colosseum => "Colosseum",
        Nocturne => "Nocturne",
        Redshift => "Redshift",
        Ultraviolet => "Ultraviolet",
        Seal => "Seal",
        Bridge => "Bridge",
        Liberty => "Liberty",
        Gorgon => "Gorgon",
        SunTemple => "Sun Temple",
        GreatWave => "Great Wave",
        HazeRange => "Haze Range",
        JoshuaTree => "Joshua Tree",
        Dune => "Dune",
        Breach => "Breach",
        GreyWolf => "Grey Wolf",
        BullElk => "Bull Elk",
        Earthrise => "Earthrise",
        FreeFlight => "Free Flight",
        DeepSpaceDish => "Deep Space Dish",
        Saturn => "Saturn",
        Liftoff => "Liftoff",
        Herakles => "Herakles",
        Jellyfish => "Jellyfish",
        SynthGrid => "Synth Grid",
        Circuit => "Circuit",
        Nebula => "Nebula",
        Aurora => "Aurora",
        Custom => "Custom",
    }
);

choice!(
    /// When Hangar closes a Studio no agent has used for a while.
    IdleClose { Minutes10 => "10 min", Minutes30 => "30 min", Hour => "1 hour", Never => "Never" }
);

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
    /// How early keys show as expiring.
    ExpiryWarning { TwoWeeks => "2 weeks", Week => "1 week", Month => "1 month" }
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
        NewPlaces { sync: SyncTool::Hangar, two_way: true, protected: true }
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
    pub theme: Theme,
    /// The picture for `Theme::Custom`: Hangar's own copy, a file name in the data folder
    /// (`custom_background`), so moving the original breaks nothing.
    pub background: Option<String>,
    /// Leave done and ended agents out of the sidebar.
    pub hide_finished: bool,
    /// Show a new agent's Studio instead of keeping it hidden.
    pub show_new_studios: bool,
    pub idle_close: IdleClose,
    pub editor: Editor,
    pub unanswered: Unanswered,
    pub expiry_warning: ExpiryWarning,
    pub notify: Notify,
    pub new_places: NewPlaces,
    /// The setup was finished once, its privacy step answered. Nothing is sent before that, whatever the switches say.
    pub welcomed: bool,
    /// The daily count of active installs (no ID) is off. It is on by default.
    pub count_off: bool,
    /// Anonymous usage analytics. Off until the user opts in.
    pub usage_data: bool,
    pub crash_reports: bool,
    /// App updates also offer pre-releases.
    pub beta_updates: bool,
    /// Games whose setup checklist on Overview the user put away.
    pub setup_hidden: Vec<crate::WorkspaceId>,
}

impl Settings {
    pub fn load() -> Settings {
        file()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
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

/// Where the custom background named in `Settings::background` lives. Only a plain file name
/// resolves, so a hand-edited setting can't reach outside the data folder.
pub fn custom_background(name: &str) -> Option<PathBuf> {
    let plain = Path::new(name).file_name().is_some_and(|file| file == name);
    data_dir().filter(|_| plain).map(|dir| dir.join(name))
}

fn file() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("settings.json"))
}

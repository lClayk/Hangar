//! The user's app settings, saved as settings.json in Hangar's data folder:
//! `HANGAR_DATA_DIR` when set (isolated test profiles), else `%LOCALAPPDATA%\Hangar`.

use std::path::PathBuf;
use std::{env, fs, io};

use serde::{Deserialize, Serialize};

use crate::Rule;

/// A setting with a few named options, shown as a segmented control.
pub trait Choice: Copy + PartialEq + 'static {
    const ALL: &'static [Self];
    fn label(self) -> &'static str;
}

/// Declares a settings enum with its options and labels; the first option is the default.
macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $first:ident => $first_label:literal $(, $variant:ident => $label:literal)* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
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
    /// Obsidian is true black and white with grays between; Graphite is soft neutral grays.
    Theme { Obsidian => "Obsidian", Graphite => "Graphite" }
);

choice!(
    /// When Hangar closes a Studio no agent has used for a while.
    IdleClose { Minutes10 => "10 min", Minutes30 => "30 min", Hour => "1 hour", Never => "Never" }
);

choice!(
    /// What happens to an approval nobody answers.
    Unanswered { Wait => "Keep waiting", Deny10 => "Deny after 10 min", Deny60 => "Deny after 1 hour" }
);

choice!(
    /// What a key does for an action it has no rule for.
    Unruled { Deny => "Deny", Ask => "Ask" }
);

choice!(
    /// How early keys show as expiring.
    ExpiryWarning { TwoWeeks => "2 weeks", Week => "1 week", Month => "1 month" }
);

impl Unruled {
    pub fn rule(self) -> Rule {
        match self {
            Unruled::Deny => Rule::Deny,
            Unruled::Ask => Rule::Ask,
        }
    }
}

impl ExpiryWarning {
    pub fn days(self) -> u64 {
        match self {
            ExpiryWarning::Week => 7,
            ExpiryWarning::TwoWeeks => 14,
            ExpiryWarning::Month => 30,
        }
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
    /// Leave done and ended agents out of the sidebar.
    pub hide_finished: bool,
    /// Show a new agent's Studio instead of keeping it hidden.
    pub show_new_studios: bool,
    pub idle_close: IdleClose,
    pub unanswered: Unanswered,
    pub unruled: Unruled,
    pub expiry_warning: ExpiryWarning,
    pub notify: Notify,
    /// Anonymous usage analytics. Off until the user opts in.
    pub usage_data: bool,
    pub crash_reports: bool,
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

/// Where Hangar keeps its data.
pub fn data_dir() -> Option<PathBuf> {
    match env::var_os("HANGAR_DATA_DIR") {
        Some(dir) => Some(PathBuf::from(dir)),
        None if cfg!(target_os = "macos") => {
            Some(PathBuf::from(env::var_os("HOME")?).join("Library/Application Support/Hangar"))
        }
        None => Some(PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Hangar")),
    }
}

fn file() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("settings.json"))
}

//! The user's app settings, saved as settings.json in Hangar's data folder:
//! `HANGAR_DATA_DIR` when set (isolated test profiles), else `%LOCALAPPDATA%\Hangar`.

use std::path::PathBuf;
use std::{env, fs, io};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// True black and white, with grays only between them.
    #[default]
    Obsidian,
    /// Soft neutral grays.
    Graphite,
}

impl Theme {
    pub const ALL: [Theme; 2] = [Theme::Obsidian, Theme::Graphite];

    pub fn label(self) -> &'static str {
        match self {
            Theme::Obsidian => "Obsidian",
            Theme::Graphite => "Graphite",
        }
    }
}

/// Fields missing from the file, or a file that can't be read, fall back to the defaults.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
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

fn file() -> Option<PathBuf> {
    let dir = match env::var_os("HANGAR_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None if cfg!(target_os = "macos") => {
            PathBuf::from(env::var_os("HOME")?).join("Library/Application Support/Hangar")
        }
        None => PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Hangar"),
    };
    Some(dir.join("settings.json"))
}

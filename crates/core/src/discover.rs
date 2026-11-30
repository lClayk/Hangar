//! What a picked folder says about the places in it, so Add place and New game fill themselves in:
//! the name in a Rojo project file, and the sync tool a toolchain file (rokit.toml, aftman.toml,
//! foreman.toml) lists.

use std::fs;
use std::path::{Path, PathBuf};

use crate::SyncMode;

/// What a project folder suggests for its place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The `name` in its project file.
    pub name: Option<String>,
    /// The sync tool a toolchain file in it or above it lists, Argon over Rojo, and that file's name.
    pub mode: Option<(SyncMode, &'static str)>,
}

const TOOLCHAINS: [&str; 3] = ["rokit.toml", "aftman.toml", "foreman.toml"];
/// How far above the folder a toolchain file is looked for when there is no game folder to stop at.
const UP: usize = 3;

/// Reads `folder`'s project file and the toolchain files in it and above it, up to `game` (the
/// game folder) when the folder is inside it.
pub fn project(folder: &Path, game: Option<&Path>) -> Found {
    let name = project_file(folder)
        .and_then(|file| fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|json| json.get("name")?.as_str().map(str::to_string))
        .filter(|name| !name.trim().is_empty());
    let inside = game.filter(|game| folder.starts_with(game));
    let mut mode = None;
    for (depth, dir) in folder.ancestors().enumerate() {
        if mode.is_some() || (inside.is_none() && depth > UP) {
            break;
        }
        for file in TOOLCHAINS {
            let Ok(text) = fs::read_to_string(dir.join(file)) else { continue };
            let text = text.to_lowercase();
            if text.contains("argon-rbx/argon") {
                mode = Some((SyncMode::Argon, file));
            } else if text.contains("rojo-rbx/rojo") {
                mode = Some((SyncMode::Rojo, file));
            }
            if mode.is_some() {
                break;
            }
        }
        if inside.is_some_and(|game| dir == game) {
            break;
        }
    }
    Found { name, mode }
}

/// The folder's Rojo project file: default.project.json, else the first `*.project.json`.
fn project_file(folder: &Path) -> Option<PathBuf> {
    let default = folder.join("default.project.json");
    if default.is_file() {
        return Some(default);
    }
    let mut files: Vec<PathBuf> = fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.to_string_lossy().ends_with(".project.json"))
        .collect();
    files.sort();
    files.into_iter().next()
}

/// The place folders in a game folder, for New game to offer: the folder itself and folders up to
/// two levels down (`Lobby`, `places/Lobby`) that hold a project file, skipping hidden folders and
/// package folders. Sorted by path.
pub fn place_folders(game: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if project_file(dir).is_some() {
            out.push(dir.to_path_buf());
        }
        if depth == 2 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else { return };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| {
                let name = e.file_name().to_string_lossy().to_lowercase();
                !name.starts_with('.') && !matches!(name.as_str(), "node_modules" | "packages" | "serverpackages")
            })
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            walk(&dir, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(game, 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_folder_names_its_place_and_suggests_its_tool() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        let lobby = game.join("places").join("Lobby");
        write(&lobby.join("default.project.json"), r#"{ "name": "Lobby", "tree": {} }"#);
        write(&game.join("rokit.toml"), "[tools]\nrojo = \"rojo-rbx/rojo@7.4.4\"\n");
        let found = project(&lobby, Some(game));
        assert_eq!(found, Found { name: Some("Lobby".into()), mode: Some((SyncMode::Rojo, "rokit.toml")) });

        // Argon wins over Rojo, and the nearest toolchain file wins.
        write(&lobby.join("aftman.toml"), "[tools]\nargon = \"argon-rbx/argon@2.0.0\"\n");
        assert_eq!(project(&lobby, Some(game)).mode, Some((SyncMode::Argon, "aftman.toml")));

        // Nothing above the game folder counts.
        let inner = game.join("Shop");
        write(&inner.join("shop.project.json"), r#"{ "name": "Shop" }"#);
        let outside = project(&inner, Some(&inner));
        assert_eq!(outside, Found { name: Some("Shop".into()), mode: None });

        let folders = place_folders(game);
        assert_eq!(folders, vec![inner, lobby], "depth first, by name");
    }
}

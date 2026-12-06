//! What a picked folder says about the places in it, so Add place and New game fill themselves in:
//! the name in a Rojo project file, and the sync tool a toolchain file (rokit.toml, aftman.toml,
//! foreman.toml) lists. Also the one way the app, the server and the CLI find a folder's project
//! file ([`project_file`]).

use std::fs;
use std::path::{Path, PathBuf};

use crate::SyncMode;

/// What a project folder suggests for its place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The `name` in its project file, or as Rojo names an unnamed default project, its folder's.
    pub name: Option<String>,
    /// The sync tool a toolchain file in it or above it lists, Argon over Rojo, and that file's name.
    pub mode: Option<(SyncMode, &'static str)>,
}

impl Found {
    /// The tool a place added without the user picking one (an agent's `places add`, a game adopted
    /// when an agent starts in its folder) syncs with: Argon when the toolchain lists it, since its
    /// projects can use a file layout of its own, else None for the default tool. A listed Rojo
    /// stays a suggestion: Hangar sync reads Rojo projects unchanged and keeps two-way sync, the
    /// sync barrier and the journal.
    pub fn adopt_mode(&self) -> Option<SyncMode> {
        self.mode.as_ref().map(|(mode, _)| mode.clone()).filter(|mode| *mode == SyncMode::Argon)
    }
}

const TOOLCHAINS: [&str; 3] = ["rokit.toml", "aftman.toml", "foreman.toml"];
/// The files that make a folder a Rojo project, in Rojo's order of preference.
const DEFAULT_PROJECTS: [&str; 2] = ["default.project.json", "default.project.jsonc"];
/// How far above the folder a toolchain file is looked for when there is no game folder to stop at.
const UP: usize = 3;

/// Reads `folder`'s project file and the toolchain files in it and above it, up to `game` (the
/// game folder) when the folder is inside it.
pub fn project(folder: &Path, game: Option<&Path>) -> Found {
    let name = project_file(folder).ok().and_then(|file| project_name(folder, &file));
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

/// The `name` in `folder`'s project file `file` (comments allowed, as Rojo reads it), or for an
/// unnamed default project the folder's name.
pub fn project_name(folder: &Path, file: &str) -> Option<String> {
    let text = fs::read_to_string(folder.join(file)).ok()?;
    let json = jsonc_parser::parse_to_serde_value::<serde_json::Value>(&text, &Default::default()).ok()?;
    match json.get("name") {
        Some(name) => name.as_str().map(str::to_string).filter(|name| !name.trim().is_empty()),
        None if DEFAULT_PROJECTS.contains(&file) => Some(folder.file_name()?.to_string_lossy().into_owned()),
        None => None,
    }
}

/// The Rojo project file in `folder`, by name: `default.project.json`, `default.project.jsonc`,
/// else the first `*.project.json(c)`. Errors say what is missing in plain words.
pub fn project_file(folder: &Path) -> Result<String, String> {
    let entries = fs::read_dir(folder).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            // Name the part that is missing, from the deepest folder that exists.
            let existing = folder.ancestors().skip(1).find(|a| a.is_dir());
            match existing {
                Some(base) => {
                    let missing = folder.strip_prefix(base).unwrap_or(folder).to_string_lossy().replace('\\', "/");
                    format!("the folder {missing} does not exist in {}", base.display())
                }
                None => format!("the folder {} does not exist", folder.display()),
            }
        }
        _ => format!("could not open the folder {}: {e}", folder.display()),
    })?;
    let files = project_names(entries);
    match DEFAULT_PROJECTS.into_iter().find(|default| files.iter().any(|name| name == default)) {
        Some(default) => Ok(default.to_string()),
        None => files
            .into_iter()
            .next()
            .ok_or_else(|| format!("{} has no Rojo project file (default.project.json)", folder.display())),
    }
}

/// Every Rojo project file in `folder`, sorted; empty when it has none or cannot be read. A folder
/// with several (`lobby.project.json`, `match.project.json`) holds a place for each.
pub fn project_files(folder: &Path) -> Vec<String> {
    fs::read_dir(folder).map(project_names).unwrap_or_default()
}

fn project_names(entries: fs::ReadDir) -> Vec<String> {
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".project.json") || name.ends_with(".project.jsonc"))
        .collect();
    files.sort();
    files
}

/// The place folders in a game folder, for New game to offer: the folder itself and folders up to
/// two levels down (`Lobby`, `places/Lobby`) that hold a project file, skipping hidden folders and
/// package folders. Sorted by path.
pub fn place_folders(game: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if project_file(dir).is_ok() {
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
        // A listed Rojo is only suggested: a place added without asking takes the default tool.
        assert_eq!(found.adopt_mode(), None);

        // Argon wins over Rojo, and the nearest toolchain file wins.
        write(&lobby.join("aftman.toml"), "[tools]\nargon = \"argon-rbx/argon@2.0.0\"\n");
        let found = project(&lobby, Some(game));
        assert_eq!(found.mode, Some((SyncMode::Argon, "aftman.toml")));
        assert_eq!(found.adopt_mode(), Some(SyncMode::Argon));

        // Nothing above the game folder counts.
        let inner = game.join("Shop");
        write(&inner.join("shop.project.json"), r#"{ "name": "Shop" }"#);
        let outside = project(&inner, Some(&inner));
        assert_eq!(outside, Found { name: Some("Shop".into()), mode: None });

        // A folder with only an unnamed default.project.jsonc is a place named after the folder, as
        // in Rojo.
        let arena = game.join("Arena");
        write(&arena.join("default.project.jsonc"), "// Arena\n{ \"tree\": {}, }");
        assert_eq!(project_file(&arena), Ok("default.project.jsonc".into()));
        assert_eq!(project(&arena, Some(game)).name, Some("Arena".into()));

        let folders = place_folders(game);
        assert_eq!(folders, vec![arena, inner, lobby], "depth first, by name");
    }
}

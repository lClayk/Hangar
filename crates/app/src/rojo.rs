//! Installing the Rojo plugin that Hangar connects by itself: the official plugin of the installed
//! Rojo's version, from Rojo's releases, changed on this PC (see `hangar_server::rojo`). Also Rojo
//! itself and a project's tools and packages, through Rokit and Wally in a console the user sees.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use hangar_places::install;

/// Far above Rojo's plugin, about 1 MB.
const MAX_PLUGIN: u64 = 32 * 1024 * 1024;

/// Downloads and installs the plugin, with `replace` in place of Rojo Manager's; answers what to show.
/// Blocks for the download.
pub fn install(data: &Path, replace: bool) -> Result<String, String> {
    let plugins = install::plugins_dir().ok_or("Studio has no plugins folder here")?;
    let rojo = hangar_core::find_tool("rojo").ok_or("Rojo is not installed. Click Install again once it is.")?;
    let output = crate::cli::run(&rojo, &["--version"], Duration::from_secs(20))?;
    let version =
        version(&output.stdout).ok_or_else(|| format!("Could not read Rojo's version: {}", output.message()))?;
    let url = format!("https://github.com/rojo-rbx/rojo/releases/download/v{version}/Rojo.rbxm");
    let failed = |e: String| format!("Could not download Rojo {version}'s plugin: {e}");
    let mut response = crate::updates::agent().get(&url).call().map_err(|e| failed(e.to_string()))?;
    if response.status().as_u16() != 200 {
        return Err(failed(format!("GitHub answered {}", response.status().as_u16())));
    }
    let plugin =
        response.body_mut().with_config().limit(MAX_PLUGIN).read_to_vec().map_err(|e| failed(e.to_string()))?;
    install::install_rojo(&plugins, data, &plugin, version, replace)
}

/// The folders that say what a project needs: tools in rokit.toml, aftman.toml or foreman.toml, and
/// packages in wally.toml.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolFiles {
    tools: Option<PathBuf>,
    packages: Option<PathBuf>,
}

/// The nearest of each from `folder` up to the game's; None when there is neither.
pub fn tool_files(folder: &Path, game: Option<&Path>) -> Option<ToolFiles> {
    let top = game.filter(|game| folder.starts_with(game)).unwrap_or(folder);
    let nearest = |names: &[&str]| {
        let mut folders = folder.ancestors().take_while(|f| f.starts_with(top));
        folders.find(|f| names.iter().any(|name| f.join(name).is_file())).map(Path::to_path_buf)
    };
    let files = ToolFiles {
        tools: nearest(&["rokit.toml", "aftman.toml", "foreman.toml"]),
        packages: nearest(&["wally.toml"]),
    };
    (files.tools.is_some() || files.packages.is_some()).then_some(files)
}

/// Opens a console that installs a project's tools and packages.
pub fn install_tools(files: &ToolFiles) -> Result<(), String> {
    let lines = [(&files.tools, "rokit install"), (&files.packages, "wally install")];
    let lines = lines.into_iter().filter_map(|(folder, line)| Some((Some(folder.as_deref()?), line)));
    console(&lines.collect::<Vec<_>>())
}

/// Opens a console that installs Rojo.
pub fn install_rojo() -> Result<(), String> {
    console(&[(None, "rokit add --global rojo-rbx/rojo")])
}

/// Rokit's own install script, for when Rokit is missing too.
const ROKIT: &str = "https://raw.githubusercontent.com/rojo-rbx/rokit/main/scripts/install.ps1";

/// Runs `lines`, each in its folder, in a console that stays until a key is pressed. From a file, so
/// no path has to survive cmd's quoting twice; `start` gives it a console of its own.
fn console(lines: &[(Option<&Path>, &str)]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Could not start the install: {e}");
    let data = hangar_core::data_dir().ok_or("No data folder found")?;
    let file = data.join("install-tools.cmd");
    std::fs::create_dir_all(&data).and_then(|()| std::fs::write(&file, script(lines))).map_err(failed)?;
    let mut command = Command::new("cmd");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(
        &mut command,
        format!("/c start \"Hangar\" cmd /c \"\"{}\"\"", file.display()),
    );
    crate::cli::hidden(&mut command).spawn().map(drop).map_err(failed)
}

fn script(lines: &[(Option<&Path>, &str)]) -> String {
    let mut script = vec![
        "@echo off".to_string(),
        "chcp 65001 >nul".into(),
        "set \"PATH=%USERPROFILE%\\.rokit\\bin;%PATH%\"".into(),
        "where rokit >nul 2>nul || (".into(),
        "  echo Installing Rokit".into(),
        format!("  powershell -NoProfile -ExecutionPolicy Bypass -Command \"irm {ROKIT} | iex\""),
        ")".into(),
    ];
    for (folder, line) in lines {
        if let Some(folder) = folder {
            script.push(format!("cd /d \"{}\"", folder.display().to_string().replace('%', "%%")));
        }
        script.extend([format!("echo ^> {line}"), format!("call {line}")]);
    }
    script.extend(["echo.".into(), "pause".into(), String::new()]);
    script.join("\r\n")
}

/// The version in `rojo --version`'s "Rojo 7.7.1", also one like "7.7.0-rc.1".
fn version(output: &str) -> Option<&str> {
    let version = output.trim().strip_prefix("Rojo ")?;
    let plain = version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    (plain && version.starts_with(|c: char| c.is_ascii_digit())).then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_come_from_the_nearest_files_inside_the_game() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("MyGame");
        let lobby = game.join("places").join("Lobby");
        std::fs::create_dir_all(&lobby).unwrap();
        std::fs::write(dir.path().join("wally.toml"), "").unwrap(); // outside the game
        assert_eq!(tool_files(&lobby, Some(&game)), None);
        std::fs::write(game.join("rokit.toml"), "").unwrap();
        std::fs::write(lobby.join("wally.toml"), "").unwrap();
        let files = ToolFiles { tools: Some(game.clone()), packages: Some(lobby.clone()) };
        assert_eq!(tool_files(&lobby, Some(&game)), Some(files));
    }

    #[test]
    fn a_percent_sign_in_a_folder_is_not_a_variable() {
        let script = script(&[(Some(Path::new("C:/100% MyGame")), "rokit install")]);
        assert!(script.contains("cd /d \"C:/100%% MyGame\"\r\necho ^> rokit install\r\ncall rokit install\r\n"));
    }

    #[test]
    fn the_version_goes_into_a_url_only_when_it_is_one() {
        assert_eq!(version("Rojo 7.7.1\r\n"), Some("7.7.1"));
        assert_eq!(version("Rojo 7.7.0-rc.1"), Some("7.7.0-rc.1"));
        assert_eq!(version("Rojo ../../other"), None);
        assert_eq!(version("error: no such tool"), None);
    }
}

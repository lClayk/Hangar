//! Finding Rojo and Lune, and installing Hangar's bridge: the official Rojo Studio plugin, downloaded
//! from Rojo's GitHub releases on the user's machine, with HangarBridge.luau added by a Lune script.
//! Neither Rojo nor its plugin is redistributed; the bridge is an MPL-2.0 patch (see bridge/LICENSE).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The bridge plugin's file in Studio's Plugins folder. Rojo Manager's is RojoManagerRojo.rbxm.
pub const BRIDGE_PLUGIN: &str = "HangarBridge.rbxm";
/// The `VERSION` in bridge/HangarBridge.luau; raise both together.
pub const BRIDGE_VERSION: u32 = 4;
const BRIDGE_SCRIPT: &str = include_str!("../bridge/HangarBridge.luau");
const PATCH_SCRIPT: &str = include_str!("../bridge/patch_rojo_plugin.luau");
const STAMP_SCRIPT: &str = include_str!("../bridge/stamp_token.luau");
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// The largest plugin download accepted.
const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;

/// What an installed bridge was built from, recorded as bridge.json in Hangar's data folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeBuild {
    /// The Rojo version whose plugin it patched ("7.4.4").
    pub rojo: String,
    /// The bridge module's VERSION.
    pub bridge: u32,
    /// The plugin file's size, so a record left from another Plugins folder or a replaced plugin is
    /// not trusted. Old records have none.
    #[serde(default)]
    pub size: u64,
}

/// Studio's local plugins folder: %LOCALAPPDATA%\Roblox\Plugins, or HANGAR_PLUGINS_DIR when set
/// (to try an install somewhere else). Only for the host to pass to `install_bridge`; tests never
/// use it.
pub fn plugins_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("HANGAR_PLUGINS_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::home_dir().unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA").map_or_else(|| home.join("AppData").join("Local"), PathBuf::from);
    local.join("Roblox").join("Plugins")
}

/// A tool by its executable name ("rojo"): Rokit's bin first (it may be newer than this process's
/// PATH), then PATH.
pub fn find_tool(executable: &str) -> Option<PathBuf> {
    let file = format!("{executable}{}", std::env::consts::EXE_SUFFIX);
    let rokit = std::env::home_dir().map(|home| home.join(".rokit").join("bin").join(&file));
    if let Some(candidate) = rokit.filter(|candidate| candidate.is_file()) {
        return Some(candidate);
    }
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = match cfg!(windows) {
        true => {
            let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
            pathext.split(';').filter(|ext| !ext.is_empty()).map(str::to_ascii_lowercase).collect()
        }
        false => vec![String::new()],
    };
    std::env::split_paths(&path)
        .flat_map(|folder| extensions.iter().map(move |ext| folder.join(format!("{executable}{ext}"))))
        .find(|candidate| candidate.is_file())
}

/// The version in `<tool> --version` output, prerelease included: "7.4.4" from "Rojo 7.4.4".
fn version_word(text: &str) -> Option<&str> {
    text.split_whitespace().map(|word| word.trim_start_matches('v')).find(|word| {
        let numbers: Vec<&str> = word.split(['-', '+']).next().unwrap_or_default().split('.').collect();
        numbers.len() == 3 && numbers.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Run a program with a hidden console; its stdout, or what it said went wrong.
fn run(program: &Path, args: &[&OsStr], cwd: &Path) -> Result<String, String> {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd).stdin(Stdio::null());
    crate::procs::no_window(&mut command);
    let output = command.output().map_err(|e| format!("Could not run {}: {e}", program.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if stderr.trim().is_empty() { stdout.trim().to_string() } else { stderr.trim().to_string() };
    Err(format!("{} failed: {detail}", program.display()))
}

/// The installed bridge's build, if Hangar installed the plugin now in `plugins`.
pub fn installed_bridge(plugins: &Path, data_dir: &Path) -> Option<BridgeBuild> {
    let size = std::fs::metadata(plugins.join(BRIDGE_PLUGIN)).ok()?.len();
    let data = std::fs::read(data_dir.join("bridge.json")).ok()?;
    serde_json::from_slice::<BridgeBuild>(&data).ok().filter(|built| built.size == size)
}

/// Download the official Rojo plugin matching the installed Rojo, add Hangar's bridge with Lune, and
/// write it to `plugins` as BRIDGE_PLUGIN. Nothing else in `plugins` is touched, so Rojo Manager's
/// plugin stays. Rojo and Lune must be installed (Rokit installs both).
pub fn install_bridge(plugins: &Path, data_dir: &Path) -> Result<String, String> {
    let rojo = find_tool("rojo").ok_or("Rojo is not installed. Install it with Rokit.")?;
    let lune =
        find_tool("lune").ok_or("Lune is not installed. Install it with Rokit: rokit add --global lune-org/lune")?;
    let home = std::env::home_dir().ok_or("Could not find your home folder")?;
    let output = run(&rojo, &[OsStr::new("--version")], &home)?;
    let version = version_word(&output).ok_or("Could not read the installed Rojo version")?.to_string();
    let temporary = tempfile::Builder::new().prefix("hangar-bridge-").tempdir().map_err(|e| e.to_string())?;
    let folder = temporary.path();
    let (script, bridge) = (folder.join("patch_rojo_plugin.luau"), folder.join("HangarBridge.luau"));
    std::fs::write(&script, PATCH_SCRIPT).map_err(|e| e.to_string())?;
    std::fs::write(&bridge, BRIDGE_SCRIPT).map_err(|e| e.to_string())?;
    let (original, patched) = (folder.join("Rojo.rbxm"), folder.join(BRIDGE_PLUGIN));
    download(&format!("https://github.com/rojo-rbx/rojo/releases/download/v{version}/Rojo.rbxm"), &original)?;
    let args = [OsStr::new("run"), script.as_os_str(), original.as_os_str(), bridge.as_os_str(), patched.as_os_str()];
    run(&lune, &args, folder)?;
    std::fs::create_dir_all(plugins).map_err(|e| format!("Could not make {}: {e}", plugins.display()))?;
    let size = std::fs::copy(&patched, plugins.join(BRIDGE_PLUGIN))
        .map_err(|e| format!("Could not install the plugin: {e}"))?;
    // Only used to tell when the bridge needs rebuilding; the plugin works without it.
    let built = BridgeBuild { rojo: version.clone(), bridge: BRIDGE_VERSION, size };
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join("bridge.json"), serde_json::to_vec(&built).map_err(|e| e.to_string())?);
    Ok(format!("Installed with Rojo {version}. Open Studios load it on their next start."))
}

/// Write the one-time token the bridge activates with into the place file at `place`, with the
/// bridge port that confirms it, with Lune.
pub(crate) fn stamp_token(place: &Path, token: &str, port: u16) -> Result<(), String> {
    let lune =
        find_tool("lune").ok_or("Lune is not installed. Install it with Rokit: rokit add --global lune-org/lune")?;
    let temporary = tempfile::Builder::new().prefix("hangar-token-").tempdir().map_err(|e| e.to_string())?;
    let script = temporary.path().join("stamp_token.luau");
    std::fs::write(&script, STAMP_SCRIPT).map_err(|e| e.to_string())?;
    let port = port.to_string();
    let args = [OsStr::new("run"), script.as_os_str(), place.as_os_str(), OsStr::new(token), OsStr::new(&port)];
    run(&lune, &args, temporary.path()).map(drop)
}

/// Save `url` to `destination` over HTTPS, trusting the Windows certificate store.
fn download(url: &str, destination: &Path) -> Result<(), String> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent("Hangar")
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|e| format!("Could not download {url}: {e}"))?;
    let data = response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .read_to_vec()
        .map_err(|e| format!("Could not download {url}: {e}"))?;
    std::fs::write(destination, data).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_version_matches_the_bridge_module() {
        let line = BRIDGE_SCRIPT.lines().find_map(|line| line.strip_prefix("local VERSION = ")).unwrap();
        assert_eq!(line.trim().parse::<u32>().unwrap(), BRIDGE_VERSION);
    }

    #[test]
    fn a_bridge_record_counts_only_for_the_plugin_it_was_written_for() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, data) = (dir.path().join("plugins"), dir.path().join("data"));
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let built = BridgeBuild { rojo: "7.4.4".into(), bridge: BRIDGE_VERSION, size: 4 };
        std::fs::write(data.join("bridge.json"), serde_json::to_vec(&built).unwrap()).unwrap();
        assert_eq!(installed_bridge(&plugins, &data), None, "no plugin");
        std::fs::write(plugins.join(BRIDGE_PLUGIN), b"four").unwrap();
        assert_eq!(installed_bridge(&plugins, &data), Some(built));
        std::fs::write(plugins.join(BRIDGE_PLUGIN), b"another plugin").unwrap();
        assert_eq!(installed_bridge(&plugins, &data), None, "replaced since");
    }

    #[test]
    fn rojo_versions_are_read_with_prereleases() {
        assert_eq!(version_word("Rojo 7.4.4\n"), Some("7.4.4"));
        assert_eq!(version_word("Rojo v7.7.0-rc.1"), Some("7.7.0-rc.1"));
        assert_eq!(version_word("Rojo 7.4"), None);
    }
}

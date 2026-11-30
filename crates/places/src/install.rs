//! Installing Hangar's bridge, HangarBridge.rbxm: built in process from the Luau sources in
//! bridge/ (MPL-2.0, see bridge/LICENSE), a Script with its Sync module. Also finds the sync tools
//! (Rojo, Argon) a place may use; Rokit installs them, Hangar never bundles them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The bridge plugin's file in Studio's Plugins folder. Rojo Manager's is RojoManagerRojo.rbxm.
pub const BRIDGE_PLUGIN: &str = "HangarBridge.rbxm";
/// The `VERSION` in bridge/HangarBridge.luau; raise both together.
pub const BRIDGE_VERSION: u32 = 6;
const BRIDGE_SCRIPT: &str = include_str!("../bridge/HangarBridge.luau");
const SYNC_MODULE: &str = include_str!("../bridge/Sync.luau");

/// What an installed bridge was built from, recorded as bridge.json in Hangar's data folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeBuild {
    /// The bridge module's VERSION.
    pub bridge: u32,
    /// The plugin file's size, so a record left from another Plugins folder or a replaced plugin is
    /// not trusted.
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

/// The bridge plugin: the HangarBridge Script with its Sync ModuleScript.
pub fn bridge_plugin() -> Vec<u8> {
    hangar_sync::script_model(("Script", "HangarBridge", BRIDGE_SCRIPT), &[("ModuleScript", "Sync", SYNC_MODULE)])
}

/// The installed bridge's build, if Hangar installed the plugin now in `plugins`.
pub fn installed_bridge(plugins: &Path, data_dir: &Path) -> Option<BridgeBuild> {
    let size = std::fs::metadata(plugins.join(BRIDGE_PLUGIN)).ok()?.len();
    let data = std::fs::read(data_dir.join("bridge.json")).ok()?;
    serde_json::from_slice::<BridgeBuild>(&data).ok().filter(|built| built.size == size)
}

/// Build the bridge plugin and write it to `plugins` as BRIDGE_PLUGIN. Nothing else in `plugins` is
/// touched, so Rojo Manager's plugin stays.
pub fn install_bridge(plugins: &Path, data_dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(plugins).map_err(|e| format!("Could not make {}: {e}", plugins.display()))?;
    let plugin = bridge_plugin();
    // Written beside it first, so Studio never loads half a plugin.
    let partial = plugins.join(format!("{BRIDGE_PLUGIN}.partial"));
    std::fs::write(&partial, &plugin)
        .and_then(|()| std::fs::rename(&partial, plugins.join(BRIDGE_PLUGIN)))
        .map_err(|e| format!("Could not install the plugin: {e}"))?;
    // Only used to tell when the bridge needs updating; the plugin works without it.
    let built = BridgeBuild { bridge: BRIDGE_VERSION, size: plugin.len() as u64 };
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join("bridge.json"), serde_json::to_vec(&built).map_err(|e| e.to_string())?);
    Ok(format!("Installed bridge {BRIDGE_VERSION}. Open Studios load it on their next start."))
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
    fn the_installed_plugin_is_the_bridge_script_with_its_sync_module() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, data) = (dir.path().join("plugins"), dir.path().join("data"));
        install_bridge(&plugins, &data).unwrap();
        let file = std::fs::read(plugins.join(BRIDGE_PLUGIN)).unwrap();
        let dom = rbx_binary::from_reader(file.as_slice()).unwrap();
        let script = dom.get_by_ref(dom.root().children()[0]).unwrap();
        let source = |instance: &rbx_dom_weak::Instance| match instance.properties.get(&"Source".into()) {
            Some(rbx_dom_weak::types::Variant::String(source)) => source.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!((script.name.as_str(), script.class.as_str()), ("HangarBridge", "Script"));
        assert_eq!(source(script), BRIDGE_SCRIPT);
        let sync = dom.get_by_ref(script.children()[0]).unwrap();
        assert_eq!(
            (sync.name.as_str(), sync.class.as_str(), source(sync)),
            ("Sync", "ModuleScript", SYNC_MODULE.into())
        );
        let built = BridgeBuild { bridge: BRIDGE_VERSION, size: file.len() as u64 };
        assert_eq!(installed_bridge(&plugins, &data), Some(built));
        // A record left from another plugin file does not count.
        std::fs::write(plugins.join(BRIDGE_PLUGIN), b"another plugin").unwrap();
        assert_eq!(installed_bridge(&plugins, &data), None);
    }
}

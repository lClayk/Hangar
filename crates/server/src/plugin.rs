//! Installing Hangar's bridge, HangarBridge.rbxm: built in process from the Luau sources in
//! bridge/ (MPL-2.0, see bridge/LICENSE), a Script with its Sync, Tools, Widget and MicroProfiler
//! modules. The Hangar app, hangar-sync and Hangar MCP install the same plugin.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The bridge plugin's file in Studio's Plugins folder. Rojo Manager's is RojoManagerRojo.rbxm.
pub const BRIDGE_PLUGIN: &str = "HangarBridge.rbxm";
/// The `VERSION` in bridge/HangarBridge.luau; raise both together.
pub const BRIDGE_VERSION: u32 = 20;
const BRIDGE_SCRIPT: &str = include_str!("../bridge/HangarBridge.luau");
const SYNC_MODULE: &str = include_str!("../bridge/Sync.luau");
const TOOLS_MODULE: &str = include_str!("../bridge/Tools.luau");
const WIDGET_MODULE: &str = include_str!("../bridge/Widget.luau");
const MICROPROFILER_MODULE: &str = include_str!("../bridge/MicroProfiler.luau");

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

/// Studio's local plugins folder: %LOCALAPPDATA%\Roblox\Plugins on Windows, ~/Documents/Roblox/Plugins
/// on macOS, or HANGAR_PLUGINS_DIR when set (to install somewhere else). None where Studio does not
/// run. Only for hosts to pass to `install_bridge`; tests never use it.
pub fn plugins_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HANGAR_PLUGINS_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = std::env::home_dir()?;
    if cfg!(target_os = "macos") {
        return Some(home.join("Documents").join("Roblox").join("Plugins"));
    }
    if !cfg!(windows) {
        return None;
    }
    let local = std::env::var_os("LOCALAPPDATA").map_or_else(|| home.join("AppData").join("Local"), PathBuf::from);
    Some(local.join("Roblox").join("Plugins"))
}

/// The bridge plugin: the HangarBridge Script with its Sync, Tools, Widget and MicroProfiler ModuleScripts.
pub fn bridge_plugin() -> Vec<u8> {
    let modules = [
        ("ModuleScript", "Sync", SYNC_MODULE),
        ("ModuleScript", "Tools", TOOLS_MODULE),
        ("ModuleScript", "Widget", WIDGET_MODULE),
        ("ModuleScript", "MicroProfiler", MICROPROFILER_MODULE),
    ];
    hangar_sync::script_model(("Script", "HangarBridge", BRIDGE_SCRIPT), &modules)
}

/// The installed bridge's build, if Hangar installed the plugin now in `plugins`.
pub fn installed_bridge(plugins: &Path, data_dir: &Path) -> Option<BridgeBuild> {
    let size = std::fs::metadata(plugins.join(BRIDGE_PLUGIN)).ok()?.len();
    let data = std::fs::read(data_dir.join("bridge.json")).ok()?;
    serde_json::from_slice::<BridgeBuild>(&data).ok().filter(|built| built.size == size)
}

/// Build the bridge plugin and write it to `plugins` as BRIDGE_PLUGIN. Nothing else in `plugins` is
/// touched, so Rojo's and Rojo Manager's plugins stay.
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
    fn the_installed_plugin_is_the_bridge_script_with_its_modules() {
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
        let modules: Vec<_> = script.children().iter().map(|child| dom.get_by_ref(*child).unwrap()).collect();
        let modules: Vec<_> = modules.iter().map(|m| (m.name.as_str(), m.class.as_str(), source(m))).collect();
        assert_eq!(
            modules,
            [
                ("Sync", "ModuleScript", SYNC_MODULE.into()),
                ("Tools", "ModuleScript", TOOLS_MODULE.into()),
                ("Widget", "ModuleScript", WIDGET_MODULE.into()),
                ("MicroProfiler", "ModuleScript", MICROPROFILER_MODULE.into())
            ]
        );
        let built = BridgeBuild { bridge: BRIDGE_VERSION, size: file.len() as u64 };
        assert_eq!(installed_bridge(&plugins, &data), Some(built));
        // A record left from another plugin file does not count.
        std::fs::write(plugins.join(BRIDGE_PLUGIN), b"another plugin").unwrap();
        assert_eq!(installed_bridge(&plugins, &data), None);
    }
}

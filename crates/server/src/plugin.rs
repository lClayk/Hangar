//! Installing Hangar's bridge, HangarBridge.rbxm: built in process from the Luau sources in
//! bridge/ (MPL-2.0, see bridge/LICENSE), a Script with its Sync, Tools, Widget and MicroProfiler
//! modules. The Hangar app, hangar-sync and Hangar MCP install the same plugin.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The bridge plugin's file in Studio's Plugins folder. Rojo Manager's is RojoManagerRojo.rbxm.
pub const BRIDGE_PLUGIN: &str = "HangarBridge.rbxm";
/// The `VERSION` in bridge/HangarBridge.luau; raise both together.
pub const BRIDGE_VERSION: u32 = 22;
const BRIDGE_SCRIPT: &str = include_str!("../bridge/HangarBridge.luau");
/// The HangarBridge Script's ModuleScripts, by name.
const MODULES: [(&str, &str); 4] = [
    ("Sync", include_str!("../bridge/Sync.luau")),
    ("Tools", include_str!("../bridge/Tools.luau")),
    ("Widget", include_str!("../bridge/Widget.luau")),
    ("MicroProfiler", include_str!("../bridge/MicroProfiler.luau")),
];
/// The line in HangarBridge.luau that the plugin build replaces with this build's id.
const BUILD_LINE: &str = "local BUILD = \"\"";

/// This build of the bridge: a hash of its Luau sources, which the bridge reports as `build` (16 hex
/// digits). Two builds that both report BRIDGE_VERSION can differ in what they take, so only this
/// exact build counts as BRIDGE_VERSION (see `effective_version`), and VERSION need not change
/// for an unreleased edit.
pub const BRIDGE_BUILD: u64 = build_id(BRIDGE_SCRIPT, &MODULES);

/// FNV-1a over the script and each module's name and source, each followed by a 0xff byte (never
/// in UTF-8), so text moved between them changes it too.
const fn build_id(script: &str, modules: &[(&str, &str)]) -> u64 {
    const fn eat(mut hash: u64, text: &str) -> u64 {
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            hash = (hash ^ bytes[i] as u64).wrapping_mul(0x0100_0000_01b3);
            i += 1;
        }
        (hash ^ 0xff).wrapping_mul(0x0100_0000_01b3)
    }
    let mut hash = eat(0xcbf2_9ce4_8422_2325, script);
    let mut i = 0;
    while i < modules.len() {
        hash = eat(eat(hash, modules[i].0), modules[i].1);
        i += 1;
    }
    hash
}

/// The version a bridge that reports `version` and `build` counts as: BRIDGE_VERSION only for this
/// exact build, and one older for any other build of it (one from before builds were reported
/// included), so it is offered Update bridge and never sent what only this build takes.
pub fn effective_version(version: u32, build: Option<&str>) -> u32 {
    let current = build.and_then(|build| u64::from_str_radix(build, 16).ok()) == Some(BRIDGE_BUILD);
    match version == BRIDGE_VERSION && !current {
        true => version - 1,
        false => version,
    }
}

/// What an installed bridge was built from, recorded as bridge.json in Hangar's data folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeBuild {
    /// The bridge module's VERSION.
    pub bridge: u32,
    /// The plugin file's size, so a record left from another Plugins folder or a replaced plugin is
    /// not trusted.
    #[serde(default)]
    pub size: u64,
    /// Its BRIDGE_BUILD, in hex; missing in records from before builds were recorded.
    #[serde(default)]
    pub build: Option<String>,
}

impl BridgeBuild {
    /// The version the installed bridge counts as (see `effective_version`).
    pub fn version(&self) -> u32 {
        effective_version(self.bridge, self.build.as_deref())
    }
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

/// The bridge plugin: the HangarBridge Script, with this build's id in it, and its ModuleScripts.
pub fn bridge_plugin() -> Vec<u8> {
    let script = BRIDGE_SCRIPT.replacen(BUILD_LINE, &format!("local BUILD = \"{BRIDGE_BUILD:016x}\""), 1);
    let modules = MODULES.map(|(name, source)| ("ModuleScript", name, source));
    hangar_sync::script_model(("Script", "HangarBridge", script.as_str()), &modules)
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
    let build = Some(format!("{BRIDGE_BUILD:016x}"));
    let built = BridgeBuild { bridge: BRIDGE_VERSION, size: plugin.len() as u64, build };
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join("bridge.json"), serde_json::to_vec(&built).map_err(|e| e.to_string())?);
    Ok(format!("Installed bridge {BRIDGE_VERSION}. Open Studios reload it."))
}

/// Whether the plugin in `plugins` is an older bridge Hangar wrote (its record in bridge.json
/// matches the file), which `install_bridge` may update. False for a plugin Hangar did not write,
/// this build, or a newer bridge. Studio reloads a plugin whose file changes, so a host updates it
/// only while no open Studio holds work its files do not (see `hangar_places::Engine::update_bridge`).
pub fn bridge_outdated(plugins: &Path, data_dir: &Path) -> bool {
    installed_bridge(plugins, data_dir).is_some_and(|installed| installed.version() < BRIDGE_VERSION)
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
    fn the_build_id_changes_with_any_bridge_source() {
        assert_eq!(build_id(BRIDGE_SCRIPT, &MODULES), BRIDGE_BUILD);
        assert_ne!(build_id(&format!("{BRIDGE_SCRIPT} "), &MODULES), BRIDGE_BUILD);
        for (i, (name, source)) in MODULES.iter().enumerate() {
            let edited = format!("{source} ");
            let mut modules: [(&str, &str); 4] = MODULES;
            modules[i].1 = &edited;
            assert_ne!(build_id(BRIDGE_SCRIPT, &modules), BRIDGE_BUILD, "{name}");
        }
        // Only this build counts as BRIDGE_VERSION, as a poll reads it; any other build of it, or
        // none, is one older.
        let reads = |status: serde_json::Value| {
            let poll = serde_json::json!({ "placeId": 1, "status": status });
            serde_json::from_value::<crate::bridge::Poll>(poll).unwrap().status.bridge
        };
        let this = format!("{BRIDGE_BUILD:016x}");
        assert_eq!(reads(serde_json::json!({ "bridge": BRIDGE_VERSION, "build": this })), Some(BRIDGE_VERSION));
        let other = serde_json::json!({ "bridge": BRIDGE_VERSION, "build": "0123456789abcdef" });
        assert_eq!(reads(other), Some(BRIDGE_VERSION - 1));
        assert_eq!(reads(serde_json::json!({ "bridge": BRIDGE_VERSION })), Some(BRIDGE_VERSION - 1));
        assert_eq!(reads(serde_json::json!({ "bridge": 3 })), Some(3));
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
        // The script carries this build's id in place of its BUILD line.
        let build = format!("{BRIDGE_BUILD:016x}");
        assert_eq!(BRIDGE_SCRIPT.matches(BUILD_LINE).count(), 1);
        assert_eq!(source(script), BRIDGE_SCRIPT.replace(BUILD_LINE, &format!("local BUILD = \"{build}\"")));
        let modules: Vec<_> = script.children().iter().map(|child| dom.get_by_ref(*child).unwrap()).collect();
        let modules: Vec<_> = modules.iter().map(|m| (m.name.as_str(), m.class.as_str(), source(m))).collect();
        let names = ["Sync", "Tools", "Widget", "MicroProfiler"];
        let expected = MODULES.iter().map(|(name, source)| (*name, "ModuleScript", source.to_string()));
        let expected: Vec<_> = expected.collect();
        assert_eq!(MODULES.map(|(name, _)| name), names);
        assert_eq!(modules, expected);
        let built = BridgeBuild { bridge: BRIDGE_VERSION, size: file.len() as u64, build: Some(build) };
        assert_eq!(installed_bridge(&plugins, &data).map(|b| (b.version(), b)), Some((BRIDGE_VERSION, built)));
        assert!(!bridge_outdated(&plugins, &data), "this build stays");
        // A record from before builds were recorded counts as one older, and is updated.
        let old = serde_json::json!({ "bridge": BRIDGE_VERSION, "size": file.len() });
        std::fs::write(data.join("bridge.json"), old.to_string()).unwrap();
        assert_eq!(installed_bridge(&plugins, &data).map(|b| b.version()), Some(BRIDGE_VERSION - 1));
        assert!(bridge_outdated(&plugins, &data));
        install_bridge(&plugins, &data).unwrap();
        assert_eq!(installed_bridge(&plugins, &data).map(|b| b.version()), Some(BRIDGE_VERSION));
        // A newer bridge is left as it is.
        let newer = serde_json::json!({ "bridge": BRIDGE_VERSION + 1, "size": file.len() });
        std::fs::write(data.join("bridge.json"), newer.to_string()).unwrap();
        assert!(!bridge_outdated(&plugins, &data));
        // A record left from another plugin file does not count, and that plugin is never touched.
        std::fs::write(plugins.join(BRIDGE_PLUGIN), b"another plugin").unwrap();
        assert_eq!(installed_bridge(&plugins, &data), None);
        assert!(!bridge_outdated(&plugins, &data));
        assert_eq!(std::fs::read(plugins.join(BRIDGE_PLUGIN)).unwrap(), b"another plugin");
    }
}

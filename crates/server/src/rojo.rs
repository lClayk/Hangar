//! The Rojo plugin that Hangar connects by itself: the official Rojo.rbxm, downloaded on the user's
//! machine (never bundled), with bridge/HangarRojo.luau added in process and Rojo's App calling it.

use std::path::Path;

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde::{Deserialize, Serialize};

/// The plugin's file in Studio's Plugins folder.
pub const ROJO_PLUGIN: &str = "HangarRojo.rbxm";
/// The `VERSION` in bridge/HangarRojo.luau; raise both together.
pub const ROJO_MODULE_VERSION: u32 = 3;
/// What `rojo plugin install` writes: Rojo without the module, which would load as a second Rojo.
const OFFICIAL_PLUGIN: &str = "RojoManagedPlugin.rbxm";
/// Rojo Manager's plugin, Rojo with a module of its own. Removed only when the user replaces it.
const ROJO_MANAGER_PLUGIN: &str = "RojoManagerRojo.rbxm";
/// Rojo's plugin on the Creator Store, which Studio installs under its asset id.
const CREATOR_STORE_ROJO: &str = "13916111004";
const MODULE_NAME: &str = "HangarRojo";
const MODULE: &str = include_str!("../bridge/HangarRojo.luau");

/// What the installed plugin was built from, recorded as rojo.json in Hangar's data folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RojoBuild {
    /// Rojo's version: "7.7.1".
    pub rojo: String,
    pub module: u32,
}

/// The installed plugin's build, if `plugins` has it and Hangar recorded one.
pub fn installed_rojo(plugins: &Path, data_dir: &Path) -> Option<RojoBuild> {
    plugins.join(ROJO_PLUGIN).is_file().then_some(())?;
    serde_json::from_slice(&std::fs::read(data_dir.join("rojo.json")).ok()?).ok()
}

/// Whether Rojo Manager's Rojo plugin is installed; it and Hangar's cannot both be.
pub fn has_rojo_manager(plugins: &Path) -> bool {
    plugins.join(ROJO_MANAGER_PLUGIN).is_file()
}

/// Add the module to `official`, the Rojo.rbxm of Rojo `version`'s release, and write it to `plugins`
/// in place of the copy from `rojo plugin install`. Fails with nothing written when the plugin is not
/// laid out as expected, or Rojo Manager's is installed and `replace` does not say to remove it.
pub fn install_rojo(
    plugins: &Path,
    data_dir: &Path,
    official: &[u8],
    version: &str,
    replace: bool,
) -> Result<String, String> {
    if has_rojo_manager(plugins) && !replace {
        return Err("Rojo Manager's Rojo plugin is installed, and Studio would load two Rojos".into());
    }
    let plugin = patch(official)?;
    let failed = |e: std::io::Error| format!("Could not install the plugin: {e}");
    std::fs::create_dir_all(plugins).map_err(failed)?;
    // Written beside it first, so Studio never loads half a plugin.
    let partial = plugins.join(format!("{ROJO_PLUGIN}.partial"));
    std::fs::write(&partial, plugin).map_err(failed)?;
    // Rojo Manager's goes before ours arrives, so two Rojos are never there at once.
    if let Err(e) = remove(&plugins.join(ROJO_MANAGER_PLUGIN)) {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("Could not remove Rojo Manager's plugin: {e}"));
    }
    std::fs::rename(&partial, plugins.join(ROJO_PLUGIN)).map_err(failed)?;
    let _ = std::fs::create_dir_all(data_dir);
    let built = RojoBuild { rojo: version.into(), module: ROJO_MODULE_VERSION };
    let _ = std::fs::write(data_dir.join("rojo.json"), serde_json::to_vec(&built).map_err(|e| e.to_string())?);
    remove(&plugins.join(OFFICIAL_PLUGIN))
        .map_err(|e| format!("Installed, but the other Rojo plugin ({OFFICIAL_PLUGIN}) could not be removed: {e}"))?;
    let mut done = format!("Installed Rojo {version}'s plugin. Open Studios load it on their next start.");
    if has_creator_store_rojo(plugins) {
        done.push_str(" Turn off the Creator Store's Rojo in Studio (Plugins > Manage Plugins), so only one runs.");
    }
    Ok(done)
}

/// Removes `file`; one that is not there is fine.
fn remove(file: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether a Studio account has Rojo from the Creator Store: <Roblox>/<user>/InstalledPlugins/<id>.
fn has_creator_store_rojo(plugins: &Path) -> bool {
    let users = plugins.parent().and_then(|roblox| std::fs::read_dir(roblox).ok());
    users.into_iter().flatten().flatten().any(|e| e.path().join("InstalledPlugins").join(CREATOR_STORE_ROJO).exists())
}

/// The official plugin with the module under Plugin, and Plugin.App calling it.
fn patch(official: &[u8]) -> Result<Vec<u8>, String> {
    let mut dom = rbx_binary::from_reader(official).map_err(|e| format!("Could not read Rojo's plugin: {e}"))?;
    let child = |dom: &WeakDom, parent: Ref, name: &str| {
        dom.get_by_ref(parent)?.children().iter().copied().find(|c| dom.get_by_ref(*c).is_some_and(|c| c.name == name))
    };
    let root = dom.root().children().first().copied();
    let plugin = root.and_then(|root| child(&dom, root, "Plugin"));
    let app = plugin.and_then(|plugin| child(&dom, plugin, "App"));
    let (Some(plugin), Some(app)) = (plugin, app) else {
        return Err("This Rojo version is not supported: its plugin has no Plugin.App".into());
    };
    let source = match dom.get_by_ref_mut(app).and_then(|app| app.properties.get_mut(&"Source".into())) {
        Some(Variant::String(source)) => source,
        _ => return Err("This Rojo version is not supported: Plugin.App has no source".into()),
    };
    *source = call_module(source)?;
    dom.insert(plugin, InstanceBuilder::new("ModuleScript").with_name(MODULE_NAME).with_property("Source", MODULE));
    let mut out = Vec::new();
    let roots = dom.root().children().to_vec();
    rbx_binary::to_writer(&mut out, &dom, &roots).map_err(|e| format!("Could not write Rojo's plugin: {e}"))?;
    Ok(out)
}

/// App's source with its three calls into the module. Each place must be there exactly once.
fn call_module(source: &str) -> Result<String, String> {
    let require = format!("require(script.Parent.{MODULE_NAME})");
    let calls = [
        ("function App:init()", format!("function App:init()\n\t{require}.attach(self)")),
        ("function App:willUnmount()", format!("function App:willUnmount()\n\t{require}.detach(self)")),
        ("serveSession:start()", format!("{require}.session(self, serveSession)\n\tserveSession:start()")),
    ];
    let mut patched = source.to_string();
    for (anchor, call) in calls {
        if source.matches(anchor).count() != 1 {
            return Err(format!("This Rojo version is not supported: its App should have one \"{anchor}\""));
        }
        patched = patched.replace(anchor, &call);
    }
    Ok(patched)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "function App:init()\nend\nfunction App:willUnmount()\nend\n\tserveSession:start()\n";

    /// A plugin laid out as Rojo's release: Rojo > Plugin > App.
    fn plugin(app: &str) -> Vec<u8> {
        let app = InstanceBuilder::new("ModuleScript").with_name("App").with_property("Source", app);
        let plugin = InstanceBuilder::new("Script").with_name("Plugin").with_child(app);
        let dom = WeakDom::new(
            InstanceBuilder::new("DataModel")
                .with_child(InstanceBuilder::new("Folder").with_name("Rojo").with_child(plugin)),
        );
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
        out
    }

    #[test]
    fn module_version_matches_the_module() {
        let line = MODULE.lines().find_map(|line| line.strip_prefix("local VERSION = ")).unwrap();
        assert_eq!(line.trim().parse::<u32>().unwrap(), ROJO_MODULE_VERSION);
    }

    #[test]
    fn rojos_plugin_gets_the_module_and_replaces_the_unpatched_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, data) = (dir.path().join("Plugins"), dir.path().join("data"));
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join(OFFICIAL_PLUGIN), b"").unwrap();
        install_rojo(&plugins, &data, &plugin(APP), "7.7.1", false).unwrap();
        assert!(!plugins.join(OFFICIAL_PLUGIN).exists());
        assert_eq!(
            installed_rojo(&plugins, &data),
            Some(RojoBuild { rojo: "7.7.1".into(), module: ROJO_MODULE_VERSION })
        );
        let file = std::fs::read(plugins.join(ROJO_PLUGIN)).unwrap();
        let dom = rbx_binary::from_reader(file.as_slice()).unwrap();
        let source = |name: &str| {
            let found = dom.descendants().find(|i| i.name == name).unwrap();
            match found.properties.get(&"Source".into()) {
                Some(Variant::String(source)) => source.clone(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(source(MODULE_NAME), MODULE);
        assert_eq!(
            source("App"),
            "function App:init()\n\trequire(script.Parent.HangarRojo).attach(self)\nend\n\
             function App:willUnmount()\n\trequire(script.Parent.HangarRojo).detach(self)\nend\n\
             \trequire(script.Parent.HangarRojo).session(self, serveSession)\n\tserveSession:start()\n"
        );
    }

    #[test]
    fn rojo_managers_plugin_goes_only_when_replaced_by_a_plugin_that_fits() {
        let dir = tempfile::tempdir().unwrap();
        let (plugins, data) = (dir.path().join("Plugins"), dir.path().join("data"));
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join(OFFICIAL_PLUGIN), b"").unwrap();
        std::fs::write(plugins.join(ROJO_MANAGER_PLUGIN), b"").unwrap();
        assert!(install_rojo(&plugins, &data, &plugin(&APP.repeat(2)), "9.0.0", true).is_err());
        assert!(install_rojo(&plugins, &data, &plugin(APP), "7.7.1", false).is_err());
        assert!(plugins.join(OFFICIAL_PLUGIN).exists() && has_rojo_manager(&plugins));
        assert!(!plugins.join(ROJO_PLUGIN).exists());
        install_rojo(&plugins, &data, &plugin(APP), "7.7.1", true).unwrap();
        let left: Vec<_> = std::fs::read_dir(&plugins).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, [ROJO_PLUGIN]);
    }
}

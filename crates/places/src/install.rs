//! The bridge plugin (Hangar Sync's, see `hangar_server::plugin`) and the sync tools Hangar runs.

use std::path::PathBuf;

pub use hangar_server::plugin::{
    BRIDGE_PLUGIN, BRIDGE_VERSION, BridgeBuild, bridge_plugin, install_bridge, installed_bridge, plugins_dir,
};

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

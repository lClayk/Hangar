//! The bridge plugin (Hangar Sync's, see `hangar_server::plugin`), and the Rojo plugin that Hangar
//! connects by itself (see `hangar_server::rojo`).

pub use hangar_server::plugin::{
    BRIDGE_PLUGIN, BRIDGE_VERSION, BridgeBuild, bridge_outdated, bridge_plugin, install_bridge, installed_bridge,
    plugins_dir,
};
pub use hangar_server::rojo::{ROJO_MODULE_VERSION, RojoBuild, has_rojo_manager, install_rojo, installed_rojo};

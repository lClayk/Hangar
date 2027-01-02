//! Putting back what lived only in a Studio that opens again so it can show (see `Engine::reopen`):
//! the models and Terrain Hangar saved as it closed (see `unsaved`), and where its camera was. Each
//! goes through the Studio tools, as an agent's own changes do, so any bridge that has them will do.

use hangar_control::RunLuau;
use hangar_server::{Context, Server, TargetId, Unsaved};
use serde_json::{Value, json};

use crate::unsaved;

const CAMERA: &str = "Workspace/Camera";

/// Replaces Terrain with the tiles just put in Workspace (see `terrainTiles` in HangarBridge.luau),
/// all of it or none, and takes them out again.
const TERRAIN: &str = r#"
local tiles = {}
for _, tile in workspace:GetChildren() do
	if tile:IsA("TerrainRegion") and tile.Name == "SavedTerrain" and typeof(tile:GetAttribute("Corner")) == "Vector3" then
		table.insert(tiles, tile)
	end
end
local whole = #tiles == COUNT
if whole then
	workspace.Terrain:Clear()
	for _, tile in tiles do
		local corner = tile:GetAttribute("Corner")
		workspace.Terrain:PasteRegion(tile, Vector3int16.new(corner.X, corner.Y, corner.Z), true)
	end
end
for _, tile in tiles do
	tile:Destroy()
end
assert(whole, "not all of Terrain came back")
"#;

/// Where the camera of the Studio of `id` is, for `put`; None when it does not say.
pub fn camera(server: &Server, id: &TargetId) -> Option<Value> {
    let args = json!({ "path": CAMERA, "properties": ["CFrame"] });
    let (mut reply, _) = server.studio(id, "inspect", args, Context::Edit).ok()?;
    Some(reply.get_mut("properties")?.get_mut("CFrame")?.take()).filter(Value::is_string)
}

/// Whether `found` holds nothing to put back.
pub fn nothing(found: &Unsaved) -> bool {
    found.models.iter().all(unsaved::studios_own) && found.terrain.is_empty() && !found.cleared
}

/// Put `found` and the camera back in the Studio of `id`, which opened on the same files. Goes on past
/// what fails, and fails with the first reason. The camera is a courtesy: nothing says when it stays.
pub fn put(server: &Server, id: &TargetId, found: Option<&Unsaved>, camera: Option<Value>) -> Result<(), String> {
    use base64::Engine as _;
    let load = |parent: &str, model: &[u8]| {
        let data = base64::engine::general_purpose::STANDARD.encode(model);
        server.studio(id, "load", json!({ "parent": parent, "data": data }), Context::Edit).map(drop)
    };
    let luau = |code: String| {
        let call = RunLuau { code, context: Default::default(), player: None, game: false, timeout: None };
        server.run_luau(id, &call).map(drop)
    };
    let mut results = Vec::new();
    if let Some(found) = found {
        // First, while the tiles are the only ones there.
        if !found.terrain.is_empty() {
            let loaded: Result<(), String> = found.terrain.iter().try_for_each(|tile| load("Workspace", tile));
            let pasted = luau(TERRAIN.replace("COUNT", &found.terrain.len().to_string()));
            results.push(loaded.and(pasted));
        } else if found.cleared {
            results.push(luau("workspace.Terrain:Clear()".into()));
        }
        for model in &found.models {
            match unsaved::parts(model) {
                Ok(parts) => results.extend(parts.iter().map(|(parent, model)| load(parent, model))),
                Err(error) => results.push(Err(error)),
            }
        }
    }
    if let Some(camera) = camera {
        let _ = server.studio(id, "set", json!({ "path": CAMERA, "properties": { "CFrame": camera } }), Context::Edit);
    }
    results.into_iter().collect()
}

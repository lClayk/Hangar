//! Putting back what lived only in a Studio that opens again so it can show (see `Engine::reopen`):
//! the models and Terrain Hangar saved as it closed (see `unsaved`), and where its camera was. Each
//! model is loaded into a folder of its own in CoreGui, which no place saves and nothing syncs, and
//! moved from there by Luau: the Studio tools refuse to add to what the files own while two-way sync
//! is off, and this was there before. Any bridge that has those tools will do.

use std::cell::Cell;

use hangar_control::RunLuau;
use hangar_server::{Context, Reference, Server, TargetId, Unsaved};
use serde_json::{Value, json};

use crate::unsaved;

const CAMERA: &str = "Workspace/Camera";
const STAGE: &str = "CoreGui/HangarPutBack";

/// As much of a value as a search shows (see `handlers.search` in Tools.luau), so a path this long may
/// be cut.
const SHOWN: usize = 200;

const SILENT: &str = "the new Studio stopped answering";

const MAKE_STAGE: &str = r#"
local gui = game:GetService("CoreGui")
local old = gui:FindFirstChild("HangarPutBack")
if old then
	old:Destroy()
end
local stage = Instance.new("Folder")
stage.Name = "HangarPutBack"
stage.Parent = gui
"#;

const DROP_STAGE: &str = r#"
local stage = game:GetService("CoreGui"):FindFirstChild("HangarPutBack")
if stage then
	stage:Destroy()
end
"#;

/// Moves what was loaded to the parent NAMES lead to from the DataModel, as the bridge wrote its path.
/// One several siblings could be is left alone, rather than guessed.
const MOVE: &str = r#"
local at = game
for _, name in { NAMES } do
	local found = {}
	for _, child in at:GetChildren() do
		if child.Name == name then
			table.insert(found, child)
		end
	end
	assert(#found == 1, `{#found} instances are at {at:GetFullName()}.{name}, where it was`)
	at = found[1]
end
for _, instance in game:GetService("CoreGui").HangarPutBack:GetChildren() do
	instance.Parent = at
end
"#;

/// Replaces Terrain with the COUNT tiles that were loaded (see `terrainTiles` in HangarBridge.luau).
const TERRAIN: &str = r#"
local tiles = game:GetService("CoreGui").HangarPutBack:GetChildren()
assert(#tiles == COUNT, "not all of Terrain loaded")
for _, tile in tiles do
	assert(tile:IsA("TerrainRegion") and typeof(tile:GetAttribute("Corner")) == "Vector3", "Terrain loaded damaged")
end
workspace.Terrain:Clear()
for _, tile in tiles do
	local corner = tile:GetAttribute("Corner")
	workspace.Terrain:PasteRegion(tile, Vector3int16.new(corner.X, corner.Y, corner.Z), true)
end
"#;

/// Where the camera of the Studio of `id` is, for `put`; None when it does not say.
pub fn camera(server: &Server, id: &TargetId) -> Option<Value> {
    let args = json!({ "path": CAMERA, "properties": ["CFrame"] });
    let (mut reply, _) = server.studio(id, "inspect", args, Context::Edit).ok()?;
    Some(reply.get_mut("properties")?.get_mut("CFrame")?.take()).filter(Value::is_string)
}

/// Whether `found` holds nothing to put back.
pub fn nothing(found: &Unsaved) -> bool {
    let none = |model| unsaved::parts(model).is_ok_and(|parts| parts.models.is_empty() && parts.changed.is_empty());
    found.models.iter().all(none) && found.terrain.is_empty() && !found.cleared
}

/// Put `found` and the camera back in the Studio of `id`, which opened on the same files. Goes on past
/// what fails, and fails with the first reason. Terrain replaces the new Studio's, so it stays out
/// unless `terrain`. The camera is a courtesy: nothing says when it stays. Once that Studio, whose
/// bridge is `bridge`, no longer answers, nothing more is asked of it: each would wait for its own time.
pub fn put(
    server: &Server,
    (id, bridge): (&TargetId, u64),
    found: Option<&Unsaved>,
    terrain: bool,
    camera: Option<Value>,
) -> Result<(), String> {
    use base64::Engine as _;
    let silent = Cell::new(false);
    let ask = |ask: &dyn Fn() -> Result<(), String>| {
        if silent.get() {
            return Err(SILENT.to_string());
        }
        let answer = ask();
        // Asked, not told from its bridge: one that froze between two commands still counts as waiting.
        silent.set(answer.is_err() && server.look(bridge, "inspect", json!({ "path": "Workspace" })).is_err());
        answer
    };
    let luau = |code: String| {
        let call = RunLuau { code, context: Default::default(), player: None, game: false, timeout: None };
        ask(&|| server.run_luau(id, &call).map(drop))
    };
    let tool = |tool: &str, args: Value| ask(&|| server.studio(id, tool, args.clone(), Context::Edit).map(drop));
    // Loads `models` on their own, then runs `place` on them; none of them stays behind.
    let staged = |models: &[Vec<u8>], place: String| {
        let load = |model: &Vec<u8>| {
            let data = base64::engine::general_purpose::STANDARD.encode(model);
            tool("load", json!({ "parent": STAGE, "data": data }))
        };
        let done = luau(MAKE_STAGE.into()).and_then(|()| models.iter().try_for_each(load)).and_then(|()| luau(place));
        let _ = luau(DROP_STAGE.into());
        done
    };
    let mut results = Vec::new();
    if let Some(found) = found {
        if !terrain && (!found.terrain.is_empty() || found.cleared) {
            results
                .push(Err("the new Studio showed before its Terrain could go back, so that stays as it opened".into()));
        } else if !found.terrain.is_empty() {
            results.push(staged(&found.terrain, TERRAIN.replace("COUNT", &found.terrain.len().to_string())));
        } else if found.cleared {
            results.push(luau("workspace.Terrain:Clear()".into()));
        }
        for model in &found.models {
            match unsaved::parts(model) {
                Ok(parts) => {
                    for (parent, model) in parts.models {
                        let placed = staged(&[model], MOVE.replace("NAMES", &names(&parent)));
                        results.push(placed.map_err(|error| format!("{parent}: {error}")));
                    }
                    results.extend(parts.changed.into_iter().map(|what| Err(format!("{what} was changed there"))));
                }
                Err(error) => results.push(Err(error)),
            }
        }
        // Once all of it is there to refer to.
        for Reference { from, property, to } in &found.references {
            let args = json!({ "path": from, "properties": { (property.as_str()): to } });
            // The Studio tools skip an empty name, which would end at its parent.
            let named = |path: &str| split(path).iter().all(|name| !name.is_empty());
            let set = match to.len() < SHOWN && named(from) && named(to) {
                true => tool("set", args),
                false => Err(String::new()),
            };
            results.push(set.map_err(|_| format!("{from}'s {property} no longer refers to {to}")));
        }
    }
    if let Some(camera) = camera {
        let _ = tool("set", json!({ "path": CAMERA, "properties": { "CFrame": camera } }));
    }
    if silent.get() {
        return Err(SILENT.into());
    }
    results.into_iter().collect()
}

/// The names in a path as the bridge writes it ("/" and "\" in a name escaped by "\", see `pathOf` in
/// Tools.luau).
fn split(path: &str) -> Vec<String> {
    let (mut names, mut escaped) = (vec![String::new()], false);
    for char in path.chars() {
        match char {
            '\\' if !escaped => escaped = true,
            '/' if !escaped => names.push(String::new()),
            _ => {
                escaped = false;
                names.last_mut().expect("starts with one").push(char);
            }
        }
    }
    names
}

/// The names in a path (see `split`) as Luau strings. Every byte is a number there, so no name can end
/// its string.
fn names(path: &str) -> String {
    let quoted = |name: &String| format!("\"{}\"", name.bytes().map(|byte| format!("\\{byte:03}")).collect::<String>());
    split(path).iter().map(quoted).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::{names, split};

    #[test]
    fn a_path_becomes_names_luau_cannot_misread() {
        assert_eq!(names("A/B"), r#""\065", "\066""#);
        assert_eq!(names(r"A\/B"), r#""\065\047\066""#, "one name with a slash");
        assert_eq!(names(r"\\"), r#""\092""#);
        assert_eq!(names("\"]"), r#""\034\093""#, "a quote does not end it");
        assert_eq!(split("Workspace/"), ["Workspace", ""], "an instance with no name");
    }
}

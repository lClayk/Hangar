//! What lived only in a lane's Studio, which no file holds, kept before Hangar closes that Studio
//! (see `Engine::close_studio`): each parent's Studio-only children as one model in
//! `<lane folder>/.hangar/unsaved/<time>/`, named after that parent, for the user to insert there
//! again in Studio, and a changed Terrain as TerrainRegions there, one per tile (see `terrain_files`),
//! which `PASTE` puts back where they were, unless the newest save there holds that Terrain already.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hangar_server::{Unsaved, UnsavedModel};
use hangar_sync::ImportRoot;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{UstrMap, WeakDom};

/// The longest file name a model takes from its parent's path, before ".rbxm".
const MAX_NAME: usize = 120;
/// The file a changed Terrain in one tile is saved to; several go to "Terrain 1.rbxm" and on. No
/// parent's model takes these: each path starts with a service.
const TERRAIN: &str = "Terrain.rbxm";
/// How a saved Terrain goes back once its files are inserted into Workspace: the bridge names each
/// TerrainRegion SavedTerrain and gives it the cell it was copied from as its Corner attribute (see
/// `terrainTiles` in HangarBridge.luau).
const PASTE: &str = "then run for _, r in workspace:GetChildren() do if r.Name == \"SavedTerrain\" then local c = \
                     r:GetAttribute(\"Corner\") workspace.Terrain:PasteRegion(r, Vector3int16.new(c.X, c.Y, c.Z), \
                     true) end end in the command bar to put it back where it was";
/// What a Terrain cleared of every cell takes to make again.
const CLEARED: &str = "Its Terrain was cleared, which no file holds: workspace.Terrain:Clear() clears it again.";

/// Save `roots`, a whole place as its Studio exported it, in `folder`'s `.hangar/unsaved/<time>/place`:
/// each container's children as a model named after it, and the services' own properties in
/// `properties.json`. Answers that folder.
pub fn save_place(folder: &Path, roots: &[ImportRoot], at: SystemTime) -> Result<PathBuf, String> {
    let saved = folder.join(".hangar").join("unsaved").join(hangar_sync::stamp(at)).join("place");
    let failed = |e: std::io::Error| format!("Could not save a copy of its place to {}: {e}", saved.display());
    std::fs::create_dir_all(&saved).map_err(failed)?;
    let paths: Vec<String> = roots.iter().map(|root| root.path.join("/")).collect();
    for (root, name) in roots.iter().zip(file_names(paths.iter().map(String::as_str))) {
        if !root.children.is_empty() {
            std::fs::write(saved.join(name), &root.children).map_err(failed)?;
        }
    }
    let properties: serde_json::Map<String, serde_json::Value> = paths
        .into_iter()
        .zip(roots)
        .filter(|(_, root)| !root.properties.is_empty())
        .map(|(path, root)| (path, root.properties.clone().into()))
        .collect();
    let properties = serde_json::to_vec_pretty(&properties).map_err(|e| failed(e.into()))?;
    std::fs::write(saved.join("properties.json"), properties).map_err(failed)?;
    ignore(folder);
    Ok(saved)
}

/// Keep what Hangar saves in `folder`'s `.hangar` out of the working copy's changes in Git.
fn ignore(folder: &Path) {
    let ignore = folder.join(".hangar").join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(ignore, "*\n");
    }
}

/// Save `unsaved` in `folder`'s `.hangar/unsaved/<time>`. Answers what it saved where, in a
/// sentence, how to clear Terrain again when it was cleared, and where its Terrain was saved before
/// when the newest save holds it as it is now; None when there was nothing to say.
pub fn save(folder: &Path, unsaved: &Unsaved, at: SystemTime) -> Result<Option<String>, String> {
    let models: Vec<&UnsavedModel> = unsaved.models.iter().filter(|model| !studios_own(model)).collect();
    let saves = folder.join(".hangar").join("unsaved");
    // A close that stayed open, tried again, would otherwise save the same Terrain each time.
    let before = saved_before(&saves, &unsaved.terrain)
        .map(|path| format!("Its changed Terrain is as it was saved in {}, not saved again.", path.display()));
    let tiles = if before.is_some() { Vec::new() } else { terrain_files(unsaved.terrain.len()) };
    if models.is_empty() && tiles.is_empty() {
        return Ok(before.or_else(|| unsaved.cleared.then(|| CLEARED.to_string())));
    }
    let saved = saves.join(hangar_sync::stamp(at));
    let failed = |e: std::io::Error| format!("Could not save what lives only in Studio to {}: {e}", saved.display());
    std::fs::create_dir_all(&saved).map_err(failed)?;
    for (model, name) in models.iter().zip(file_names(models.iter().map(|m| m.parent.as_str()))) {
        std::fs::write(saved.join(name), &model.model).map_err(failed)?;
    }
    for (tile, name) in unsaved.terrain.iter().zip(&tiles) {
        std::fs::write(saved.join(name), tile).map_err(failed)?;
    }
    ignore(folder);
    // Where its Terrain went, and how it goes back.
    let terrain = match tiles.as_slice() {
        [] => String::new(),
        [file] => format!("as a TerrainRegion in {file}: insert it into Workspace, {PASTE}"),
        [first, .., last] => {
            format!("as {} TerrainRegions in {first} to {last}: insert them all into Workspace, {PASTE}", tiles.len())
        }
    };
    if models.is_empty() {
        return Ok(Some(format!("Saved its changed Terrain in {}, {terrain}.", saved.display())));
    }
    let count: u64 = models.iter().map(|model| work(model)).sum();
    let said = format!(
        "Saved {count} instance(s) that lived only in its Studio, which no file holds, as models in {}: one per \
         parent, named after it.",
        saved.display()
    );
    Ok(Some(match (tiles.is_empty(), before, unsaved.cleared) {
        (false, _, _) => format!("{said} Its changed Terrain is there too, {terrain}."),
        (true, Some(before), _) => format!("{said} {before}"),
        (true, None, true) => format!("{said} {CLEARED}"),
        (true, None, false) => said,
    }))
}

/// What Studio makes in every place by itself, one of each. It can do so just after Hangar noted what
/// the place opened with, which then counts them as made there.
const STUDIOS_OWN: [&str; 8] = [
    "Camera",
    "Terrain",
    "StarterPlayerScripts",
    "StarterCharacterScripts",
    "ChatWindowConfiguration",
    "ChatInputBarConfiguration",
    "BubbleChatConfiguration",
    "ChannelTabsConfiguration",
];

fn is_studios_own(dom: &WeakDom, instance: Ref) -> bool {
    // A Camera of another name is someone's.
    dom.get_by_ref(instance).is_some_and(|i| STUDIOS_OWN.contains(&i.class.as_str()) && i.name == i.class.as_str())
}

/// How many of the instances in `model` are someone's work, not what Studio makes in every place by
/// itself. All of them when it cannot be read.
fn work(model: &UnsavedModel) -> u64 {
    let Ok(dom) = hangar_sync::read_binary(&model.model) else { return model.count.max(1) };
    let bare = |root: &Ref| {
        is_studios_own(&dom, *root) && dom.get_by_ref(*root).is_some_and(|instance| instance.children().is_empty())
    };
    dom.root().children().iter().filter(|root| !bare(root)).count() as u64
}

/// Whether `model` holds only what Studio makes in every place by itself, so nobody's work.
pub fn studios_own(model: &UnsavedModel) -> bool {
    work(model) == 0
}

/// `model` as what to load into which parent, where a Studio that opened anew has its own of what
/// Studio makes by itself: what someone put in one of those goes into the new one.
pub fn parts(model: &UnsavedModel) -> Result<Vec<(String, Vec<u8>)>, String> {
    let dom = hangar_sync::read_binary(&model.model).map_err(|e| format!("A model for {}: {e}", model.parent))?;
    let roots = dom.root().children();
    if !roots.iter().any(|root| is_studios_own(&dom, *root)) {
        return Ok(vec![(model.parent.clone(), model.model.clone())]);
    }
    let (mut parts, mut left) = (Vec::new(), vec![(model.parent.clone(), roots.to_vec())]);
    while let Some((parent, children)) = left.pop() {
        let (own, work): (Vec<Ref>, Vec<Ref>) = children.into_iter().partition(|child| is_studios_own(&dom, *child));
        if !work.is_empty() {
            let mut data = Vec::new();
            rbx_binary::to_writer(&mut data, &dom, &work).map_err(|e| format!("A model for {parent}: {e}"))?;
            parts.push((parent.clone(), data));
        }
        let inside = own.into_iter().filter_map(|own| dom.get_by_ref(own));
        left.extend(inside.map(|own| (format!("{parent}/{}", own.name), own.children().to_vec())));
    }
    Ok(parts)
}

/// The newest save in `saves` (`.hangar/unsaved`) that holds a Terrain, when that Terrain is `tiles`
/// (see `same_tile`); None when no save holds one, it differs, or `tiles` is empty.
fn saved_before(saves: &Path, tiles: &[Vec<u8>]) -> Option<PathBuf> {
    if tiles.is_empty() {
        return None;
    }
    let mut folders: Vec<PathBuf> =
        std::fs::read_dir(saves).ok()?.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    // Named by when they were saved (see `hangar_sync::stamp`), so the newest sorts last.
    folders.sort();
    let (folder, saved) = folders.into_iter().rev().find_map(|folder| {
        let saved: Vec<Vec<u8>> = match std::fs::read(folder.join(TERRAIN)) {
            Ok(tile) => vec![tile],
            Err(_) => (1..).map_while(|n| std::fs::read(folder.join(format!("Terrain {n}.rbxm"))).ok()).collect(),
        };
        (!saved.is_empty()).then_some((folder, saved))
    })?;
    let same = saved.len() == tiles.len() && saved.iter().zip(tiles).all(|(a, b)| same_tile(a, b));
    same.then_some(folder)
}

/// Whether two Terrain tiles, binary models, hold the same: the same bytes, or the same instances
/// apart from their UniqueIds, which Studio gives each copy anew. Data that does not read never is.
fn same_tile(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    let (Ok(a), Ok(b)) = (hangar_sync::read_binary(a), hangar_sync::read_binary(b)) else {
        return false;
    };
    fn same(a: &WeakDom, x: Ref, b: &WeakDom, y: Ref) -> bool {
        let (Some(x), Some(y)) = (a.get_by_ref(x), b.get_by_ref(y)) else {
            return false;
        };
        let identity = |value: &Variant| matches!(value, Variant::UniqueId(_));
        let kept = |properties: &UstrMap<Variant>| properties.values().filter(|&v| !identity(v)).count();
        x.class == y.class
            && x.name == y.name
            && kept(&x.properties) == kept(&y.properties)
            && x.properties.iter().all(|(key, value)| identity(value) || y.properties.get(key) == Some(value))
            && x.children().len() == y.children().len()
            && x.children().iter().zip(y.children()).all(|(&cx, &cy)| same(a, cx, b, cy))
    }
    same(&a, a.root_ref(), &b, b.root_ref())
}

/// The file names of a Terrain saved in `count` tiles: `TERRAIN` for one, numbered for several.
fn terrain_files(count: usize) -> Vec<String> {
    match count {
        1 => vec![TERRAIN.to_string()],
        _ => (1..=count).map(|n| format!("Terrain {n}.rbxm")).collect(),
    }
}

/// A file name for each parent path: "Workspace/Map" is "Workspace.Map.rbxm", with `_` for what
/// Windows refuses in a name, and a number after a name an earlier one took.
fn file_names<'a>(parents: impl Iterator<Item = &'a str>) -> Vec<String> {
    let refused = |c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c);
    let mut names: Vec<String> = Vec::new();
    for parent in parents {
        let joined = hangar_core::path_names(parent).join(".");
        let base: String = joined.chars().map(|c| if refused(c) { '_' } else { c }).take(MAX_NAME).collect();
        let base = if base.trim_matches(['.', ' ']).is_empty() { "place".to_string() } else { base };
        let (mut name, mut n) = (format!("{base}.rbxm"), 2);
        while names.iter().any(|taken| taken.eq_ignore_ascii_case(&name)) {
            name = format!("{base} {n}.rbxm");
            n += 1;
        }
        names.push(name);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_parent_gets_a_file_name_of_its_own() {
        let parents = ["Workspace", "Workspace/Map", r"StarterGui/HP\/MP", "workspace", "..", "Lighting/a:b"];
        let names = file_names(parents.into_iter());
        let expected = [
            "Workspace.rbxm",
            "Workspace.Map.rbxm",
            "StarterGui.HP_MP.rbxm",
            "workspace 2.rbxm",
            "place.rbxm",
            "Lighting.a_b.rbxm",
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn a_copy_of_a_place_holds_each_containers_children_and_properties() {
        let dir = tempfile::tempdir().unwrap();
        let root = |path: &[&str], children: &[u8], properties: serde_json::Value| ImportRoot {
            path: path.iter().map(|name| name.to_string()).collect(),
            class: path[path.len() - 1].to_string(),
            children: children.to_vec(),
            properties: properties.as_object().cloned().unwrap_or_default(),
        };
        let roots = [
            root(&["Lighting"], b"", serde_json::json!({ "ClockTime": 3 })),
            root(&["StarterPlayer", "StarterPlayerScripts"], b"scripts", serde_json::json!({})),
        ];
        let saved = save_place(dir.path(), &roots, SystemTime::UNIX_EPOCH).unwrap();
        assert!(saved.starts_with(dir.path().join(".hangar").join("unsaved")));
        assert_eq!(std::fs::read(saved.join("StarterPlayer.StarterPlayerScripts.rbxm")).unwrap(), b"scripts");
        assert!(!saved.join("Lighting.rbxm").exists(), "it has no children");
        let properties: serde_json::Value =
            serde_json::from_slice(&std::fs::read(saved.join("properties.json")).unwrap()).unwrap();
        assert_eq!(properties, serde_json::json!({ "Lighting": { "ClockTime": 3 } }));
    }

    #[test]
    fn a_changed_terrain_is_saved_on_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let at = SystemTime::UNIX_EPOCH;
        assert_eq!(save(dir.path(), &Unsaved::default(), at), Ok(None), "nothing to save, nothing made");
        assert!(!dir.path().join(".hangar").exists());
        let unsaved = Unsaved { terrain: vec![vec![1, 2, 3]], ..Unsaved::default() };
        let said = save(dir.path(), &unsaved, at).unwrap().unwrap();
        let folder = dir.path().join(".hangar").join("unsaved").join(hangar_sync::stamp(at));
        assert_eq!(std::fs::read(folder.join(TERRAIN)).unwrap(), [1, 2, 3]);
        let named = said.contains(&folder.display().to_string()) && said.contains(TERRAIN);
        assert!(named && said.contains("PasteRegion"), "{said}");
        // A Terrain too large for one post comes in tiles, a file each.
        let later = at + std::time::Duration::from_secs(1);
        let tiled = Unsaved { terrain: vec![vec![1], vec![2], vec![3]], ..Unsaved::default() };
        let said = save(dir.path(), &tiled, later).unwrap().unwrap();
        let folder = dir.path().join(".hangar").join("unsaved").join(hangar_sync::stamp(later));
        let tiles: Vec<_> = (1..=3).map(|n| std::fs::read(folder.join(format!("Terrain {n}.rbxm"))).unwrap()).collect();
        assert_eq!(tiles, [[1], [2], [3]]);
        assert!(said.contains("3 TerrainRegions in Terrain 1.rbxm to Terrain 3.rbxm"), "{said}");
        // A cleared Terrain has nothing to save, only how to clear it again.
        let cleared = Unsaved { cleared: true, ..Unsaved::default() };
        assert_eq!(save(dir.path(), &cleared, at).unwrap().as_deref(), Some(CLEARED));
        // The same Terrain again, as a close tried again saves it, is said, not saved a second time.
        let again = later + std::time::Duration::from_secs(1);
        let said = save(dir.path(), &tiled, again).unwrap().unwrap();
        assert!(said.contains(&folder.display().to_string()) && said.contains("not saved again"), "{said}");
        assert!(!dir.path().join(".hangar").join("unsaved").join(hangar_sync::stamp(again)).exists());
    }

    /// `classes` under `parent`, as [name, class, the name of a Folder inside].
    fn model(parent: &str, instances: &[(&str, &str, Option<&str>)]) -> UnsavedModel {
        use rbx_dom_weak::InstanceBuilder;
        let built = instances.iter().map(|(name, class, inside)| {
            let inside = inside.map(|name| InstanceBuilder::new("Folder").with_name(name));
            InstanceBuilder::new(*class).with_name(*name).with_children(inside)
        });
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children(built));
        let json = serde_json::json!({ "parent": parent, "count": instances.len() });
        let mut model: UnsavedModel = serde_json::from_value(json).unwrap();
        rbx_binary::to_writer(&mut model.model, &dom, dom.root().children()).unwrap();
        model
    }

    #[test]
    fn what_studio_makes_by_itself_is_nobodys_work() {
        let dir = tempfile::tempdir().unwrap();
        let bare = || {
            let workspace = model("Workspace", &[("Camera", "Camera", None), ("Terrain", "Terrain", None)]);
            vec![workspace, model("StarterPlayer", &[("StarterPlayerScripts", "StarterPlayerScripts", None)])]
        };
        let save =
            |models| save(dir.path(), &Unsaved { models, ..Unsaved::default() }, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(save(bare()), None);
        assert!(!dir.path().join(".hangar").exists());
        let mut models = bare();
        models.push(model("Lighting", &[("Mine", "Folder", None)]));
        models.push(model("Workspace", &[("Camera", "Camera", None), ("Map", "Folder", None)]));
        assert!(save(models).unwrap().starts_with("Saved 2 instance(s)"), "the Camera beside Map is not counted");
        assert!(!studios_own(&model("Workspace", &[("Cutscene", "Camera", None)])), "a camera someone named");
        assert!(!studios_own(&model(
            "StarterPlayer",
            &[("StarterPlayerScripts", "StarterPlayerScripts", Some("Hud"))]
        )));
    }

    #[test]
    fn work_goes_back_beside_what_the_new_studio_made_by_itself() {
        let names = |data: &[u8]| {
            let dom = hangar_sync::read_binary(data).unwrap();
            dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap().name.clone()).collect::<Vec<_>>()
        };
        let mixed = model("Workspace", &[("Camera", "Camera", None), ("Map", "Folder", Some("Door"))]);
        let back = parts(&mixed).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].0.as_str(), names(&back[0].1)), ("Workspace", vec!["Map".to_string()]));
        let inside = model("StarterPlayer", &[("StarterPlayerScripts", "StarterPlayerScripts", Some("Hud"))]);
        let back = parts(&inside).unwrap();
        assert_eq!(back[0].0, "StarterPlayer/StarterPlayerScripts");
        assert_eq!(names(&back[0].1), ["Hud"]);
        let only = model("Workspace", &[("Map", "Folder", None)]);
        assert_eq!(parts(&only).unwrap(), [("Workspace".to_string(), only.model.clone())], "as Studio sent it");
    }

    #[test]
    fn terrain_copies_differing_only_in_unique_ids_are_the_same() {
        use rbx_dom_weak::types::{BinaryString, UniqueId};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let tile = |id: u32, grid: &[u8]| {
            let region = InstanceBuilder::new("TerrainRegion")
                .with_name("SavedTerrain")
                .with_property("UniqueId", UniqueId::new(id, 0, 0))
                .with_property("SmoothGrid", BinaryString::from(grid.to_vec()));
            let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(region));
            let mut out = Vec::new();
            rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
            out
        };
        let (a, b) = (tile(1, &[1, 2, 3]), tile(2, &[1, 2, 3]));
        assert_ne!(a, b, "each copy has its own UniqueId");
        assert!(same_tile(&a, &b));
        assert!(!same_tile(&a, &tile(1, &[1, 2, 4])), "a repaint differs");
        assert!(!same_tile(&a, b"not a model"));
    }
}

//! What lived only in a lane's Studio, which no file holds, kept before Hangar closes that Studio
//! (see `Engine::close_studio`): each parent's Studio-only children as one model in
//! `<lane folder>/.hangar/unsaved/<time>/`, named after that parent, for the user to insert there
//! again in Studio, and a changed Terrain as TerrainRegions there, one per tile (see `terrain_files`),
//! which `PASTE` puts back where they were, unless the newest save there holds that Terrain already.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use hangar_server::{Unsaved, UnsavedModel};
use hangar_sync::ImportRoot;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{Instance, UstrMap, WeakDom};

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
/// each container's children as a model named after it, the services' own properties in
/// `properties.json`, and `services`, all Studio shows of each one itself, in `services.json`. Answers
/// that folder.
pub fn save_place(
    folder: &Path,
    roots: &[ImportRoot],
    services: &serde_json::Map<String, serde_json::Value>,
    rest: Option<&[u8]>,
    at: SystemTime,
) -> Result<PathBuf, String> {
    let saves = folder.join(".hangar").join("unsaved");
    let saved = new_save(&saves, at)?.join("place");
    let failed = |e: std::io::Error| format!("Could not save a copy of its place to {}: {e}", saved.display());
    std::fs::create_dir(&saved).map_err(failed)?;
    let paths: Vec<String> = roots.iter().map(|root| root.path.join("/")).collect();
    for (root, name) in roots.iter().zip(file_names(paths.iter().map(String::as_str))) {
        if !root.children.is_empty() {
            std::fs::write(saved.join(name), &root.children).map_err(failed)?;
        }
    }
    if let Some(rest) = rest {
        std::fs::write(saved.join("Terrain and Cameras.rbxm"), rest).map_err(failed)?;
    }
    let properties: serde_json::Map<String, serde_json::Value> = paths
        .into_iter()
        .zip(roots)
        .filter(|(_, root)| !root.properties.is_empty())
        .map(|(path, root)| (path, root.properties.clone().into()))
        .collect();
    let properties = serde_json::to_vec_pretty(&properties).map_err(|e| failed(e.into()))?;
    std::fs::write(saved.join("properties.json"), properties).map_err(failed)?;
    let services = serde_json::to_vec_pretty(services).map_err(|e| failed(e.into()))?;
    std::fs::write(saved.join("services.json"), services).map_err(failed)?;
    ignore(folder);
    Ok(saved)
}

/// A new folder in `saves` for what is saved `at`, named by then: lanes in one working copy that close
/// at once each get their own ("<time>-2").
fn new_save(saves: &Path, at: SystemTime) -> Result<PathBuf, String> {
    let failed = |e: std::io::Error| format!("Could not make a folder in {}: {e}", saves.display());
    std::fs::create_dir_all(saves).map_err(failed)?;
    let stamp = hangar_sync::stamp(at);
    for n in 1.. {
        let saved = saves.join(if n == 1 { stamp.clone() } else { format!("{stamp}-{n}") });
        match std::fs::create_dir(&saved) {
            Ok(()) => return Ok(saved),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(failed(e)),
        }
    }
    unreachable!("one of them is free")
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
    let saved = new_save(&saves, at)?;
    let failed = |e: std::io::Error| format!("Could not save what lives only in Studio to {}: {e}", saved.display());
    for (model, name) in models.iter().zip(file_names(models.iter().map(|m| m.parent.as_str()))) {
        std::fs::write(saved.join(name), &model.model).map_err(failed)?;
    }
    for (tile, name) in unsaved.terrain.iter().zip(&tiles) {
        std::fs::write(saved.join(name), tile).map_err(failed)?;
    }
    if !unsaved.references.is_empty() {
        let references = serde_json::to_vec_pretty(&unsaved.references).map_err(|e| failed(e.into()))?;
        std::fs::write(saved.join("references.json"), references).map_err(failed)?;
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
         parent, named after it.{}",
        saved.display(),
        match unsaved.references.is_empty() {
            true => "",
            false => " What they refer to outside themselves is in references.json there.",
        }
    );
    Ok(Some(match (tiles.is_empty(), before, unsaved.cleared) {
        (false, _, _) => format!("{said} Its changed Terrain is there too, {terrain}."),
        (true, Some(before), _) => format!("{said} {before}"),
        (true, None, true) => format!("{said} {CLEARED}"),
        (true, None, false) => said,
    }))
}

/// What Studio makes in every place by itself, one of each, as it makes them: saved from a place
/// nobody touched, by parent. Studio can make them just after Hangar noted what the place opened
/// with, which then counts them as made there.
const STUDIOS_OWN: [(&str, &[u8]); 3] = [
    ("Workspace", include_bytes!("studios_own/Workspace.rbxm")),
    ("StarterPlayer", include_bytes!("studios_own/StarterPlayer.rbxm")),
    ("TextChatService", include_bytes!("studios_own/TextChatService.rbxm")),
];

/// Where a Camera is. One that moved may be Studio's or someone's shot, so it is saved, but goes back
/// only as where the new Studio's camera is (see `putback`).
const MOVED: [&str; 2] = ["CFrame", "Focus"];

/// What may differ in them all the same: ids, and Terrain's voxels, which are saved on their own.
const DIFFERING: [&str; 7] = [
    "UniqueId",
    "HistoryId",
    "SmoothGrid",
    "PhysicsGrid",
    "AcquisitionMethod",
    "SmoothVoxelsUpgraded",
    "VoxelGridAssetContentMap",
];

/// What Studio makes of `class` under `parent` by itself.
fn made_by_studio(parent: &str, class: &str) -> Option<&'static Instance> {
    static MADE: OnceLock<Vec<(&str, WeakDom)>> = OnceLock::new();
    let made = MADE.get_or_init(|| {
        let read = |(parent, model): &(&'static str, &[u8])| Some((*parent, hangar_sync::read_binary(model).ok()?));
        STUDIOS_OWN.iter().filter_map(read).collect()
    });
    let (_, dom) = made.iter().find(|(at, _)| *at == parent)?;
    let roots = dom.root().children().iter().filter_map(|root| dom.get_by_ref(*root));
    roots.into_iter().find(|root| root.class.as_str() == class)
}

/// What a root of a model from `parent` is.
enum Root {
    /// Studio's own, as Studio makes it. What is inside may be someone's.
    Own,
    /// A Camera that only moved (see MOVED).
    Moved,
    /// Studio's own, with this property or attribute changed.
    Changed(String),
    /// Someone's.
    Work,
}

fn root_kind(dom: &WeakDom, model: &UnsavedModel, root: Ref) -> Root {
    let Some(instance) = dom.get_by_ref(root) else { return Root::Work };
    let own = made_by_studio(&model.parent, &instance.class).filter(|own| own.name == instance.name);
    let Some(own) = own else { return Root::Work };
    // Studio makes one, so which of two it made is unknown. Its Camera may be one Hangar noted as the
    // place opened, and this one someone's copy.
    if instance.class.as_str() == "Camera" && model.cameras > 1 {
        return Root::Work;
    }
    let alike = dom.root().children().iter().filter_map(|other| dom.get_by_ref(*other));
    if alike.filter(|other| other.class == own.class).count() > 1 {
        return Root::Work;
    }
    // A property a newer Studio added is in no copy here, so it says nothing.
    let changed = instance.properties.iter().filter(|(name, value)| {
        !DIFFERING.contains(&name.as_str()) && own.properties.get(name).is_some_and(|made| made != *value)
    });
    let changed: Vec<&str> = changed.map(|(name, _)| name.as_str()).collect();
    match changed.iter().filter(|name| !MOVED.contains(name)).min() {
        Some(name) => Root::Changed(name.to_string()),
        None if changed.is_empty() => Root::Own,
        None => Root::Moved,
    }
}

/// How many of the instances in `model` are someone's work, not what Studio makes in every place by
/// itself. All of them when it cannot be read.
fn work(model: &UnsavedModel) -> u64 {
    let Ok(dom) = hangar_sync::read_binary(&model.model) else { return model.count.max(1) };
    let bare = |root: &Ref| {
        matches!(root_kind(&dom, model, *root), Root::Own)
            && dom.get_by_ref(*root).is_some_and(|instance| instance.children().is_empty())
    };
    dom.root().children().iter().filter(|root| !bare(root)).count() as u64
}

/// Whether `model` holds only what Studio makes in every place by itself, so nobody's work.
pub fn studios_own(model: &UnsavedModel) -> bool {
    work(model) == 0
}

/// A model as what to load where in a Studio that opened anew.
#[derive(Debug, PartialEq)]
pub struct Parts {
    /// Each parent's path, and the model to load there.
    pub models: Vec<(String, Vec<u8>)>,
    /// What of Studio's own has a changed property, which loading cannot put back: the new Studio has
    /// its own of these, one each.
    pub changed: Vec<String>,
}

/// `model` as `Parts`: what someone put in one of Studio's own goes into the new Studio's.
pub fn parts(model: &UnsavedModel) -> Result<Parts, String> {
    let dom = hangar_sync::read_binary(&model.model).map_err(|e| format!("A model for {}: {e}", model.parent))?;
    let (mut work, mut parts) = (Vec::new(), Parts { models: Vec::new(), changed: Vec::new() });
    let write = |parent: &str, roots: &[Ref]| {
        let mut data = Vec::new();
        rbx_binary::to_writer(&mut data, &dom, roots).map_err(|e| format!("A model for {parent}: {e}"))?;
        Ok::<_, String>((parent.to_string(), data))
    };
    for root in dom.root().children() {
        let kind = root_kind(&dom, model, *root);
        let (Root::Own | Root::Moved | Root::Changed(_), Some(own)) = (&kind, dom.get_by_ref(*root)) else {
            work.push(*root);
            continue;
        };
        let path = format!("{}/{}", model.parent, own.name);
        if !own.children().is_empty() {
            parts.models.push(write(&path, own.children())?);
        }
        if let Root::Changed(property) = kind {
            parts.changed.push(format!("{path}'s {property}"));
        }
    }
    if work.len() == dom.root().children().len() {
        parts.models.push((model.parent.clone(), model.model.clone()));
    } else if !work.is_empty() {
        parts.models.push(write(&model.parent, &work)?);
    }
    Ok(parts)
}

/// Where a model lacks a reference: Studio writes one to an instance outside it as none, and one
/// between its parts that load on their own (see `Parts`) goes too. Only Studio can say which of them
/// it has (see `Engine::references`).
pub struct Outward {
    dom: WeakDom,
    /// The path all of it is under.
    pub parent: String,
    /// Each property that lacks one somewhere, with the class that has it when only one here does. Those
    /// lacking the fewest come first: a large GUI lacks some in every instance, hardly ever set.
    pub properties: Vec<(String, Option<String>)>,
    /// The path and property of each.
    lacks: HashSet<(String, String)>,
    /// The instances above each, and its own, by property.
    leads: HashSet<(Ref, String)>,
}

impl Outward {
    /// Of `model`; None when it cannot be read.
    pub fn of(model: &UnsavedModel) -> Option<Outward> {
        let dom = hangar_sync::read_binary(&model.model).ok()?;
        // Which part each instance loads in; one of Studio's own stays behind.
        let (mut parts, mut apart) = (HashMap::new(), false);
        for (index, root) in dom.root().children().iter().enumerate() {
            let own = !matches!(root_kind(&dom, model, *root), Root::Work);
            apart |= own;
            let inside = dom.descendants_of(*root).map(Instance::referent).filter(|of| !own || of != root);
            parts.extend(inside.map(|of| (of, if own { index + 1 } else { 0 })));
        }
        let (mut counted, mut lacks, mut leads) = (BTreeMap::new(), HashSet::new(), HashSet::new());
        let mut left: Vec<(Ref, String)> = dom.root().children().iter().map(|of| (*of, model.parent.clone())).collect();
        while let Some((of, above)) = left.pop() {
            let instance = dom.get_by_ref(of)?;
            let path = format!("{above}/{}", escaped(&instance.name));
            left.extend(instance.children().iter().map(|child| (*child, path.clone())));
            let Some(part) = parts.get(&of) else { continue };
            for (name, value) in &instance.properties {
                // A PrimaryPart is always inside its Model.
                let lost = match value {
                    Variant::Ref(_) if name.as_str() == "PrimaryPart" => false,
                    Variant::Ref(to) => dom.get_by_ref(*to).is_none() || apart && parts.get(to) != Some(part),
                    _ => false,
                };
                if !lost {
                    continue;
                }
                let (name, class) = (name.to_string(), instance.class.to_string());
                let (known, count) = counted.entry(name.clone()).or_insert_with(|| (Some(class.clone()), 0));
                *count += 1;
                if known.as_ref() != Some(&class) {
                    *known = None;
                }
                let mut at = of;
                while at != dom.root_ref() && leads.insert((at, name.clone())) {
                    at = dom.get_by_ref(at)?.parent();
                }
                lacks.insert((path.clone(), name));
            }
        }
        let mut counted: Vec<(String, (Option<String>, usize))> = counted.into_iter().collect();
        counted.sort_by_key(|(_, (_, count))| *count);
        let properties = counted.into_iter().map(|(name, (class, _))| (name, class)).collect();
        Some(Outward { dom, parent: model.parent.clone(), properties, lacks, leads })
    }

    /// Whether the model lacks the `property` of an instance at `path`.
    pub fn lacks(&self, path: &str, property: &str) -> bool {
        self.lacks.contains(&(path.to_string(), property.to_string()))
    }

    /// What is right inside the instance `at` whose path is `path` (None: right under `parent`) and
    /// lacks a `property` somewhere, each with its path. Same-named siblings are told apart by their
    /// order, but not right under `parent`, where others may be that the model does not hold.
    pub fn inside(&self, at: Option<Ref>, path: &str, property: &str) -> Vec<(Ref, String)> {
        let Some(instance) = self.dom.get_by_ref(at.unwrap_or(self.dom.root_ref())) else { return Vec::new() };
        let children: Vec<&Instance> = instance.children().iter().filter_map(|of| self.dom.get_by_ref(*of)).collect();
        let (mut named, mut counted) = (HashMap::new(), HashMap::new());
        for child in &children {
            *named.entry(child.name.as_str()).or_insert(0) += 1;
        }
        let mut found = Vec::new();
        for child in children {
            let nth = counted.entry(child.name.as_str()).and_modify(|n| *n += 1).or_insert(1);
            let mut path = format!("{path}/{}", escaped(&child.name));
            if at.is_some() && named[child.name.as_str()] > 1 {
                path = format!("{path}[{nth}]");
            }
            if self.leads.contains(&(child.referent(), property.to_string())) {
                found.push((child.referent(), path));
            }
        }
        found
    }
}

/// A name as a path of the Studio tools writes it (see `escaped` in Tools.luau).
fn escaped(name: &str) -> String {
    name.replace('\\', r"\\").replace('/', r"\/")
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
        let workspace = serde_json::json!({ "attributes": { "Round": 3 } });
        let services = serde_json::Map::from_iter([("Workspace".to_string(), workspace.clone())]);
        let saved = save_place(dir.path(), &roots, &services, Some(b"land"), SystemTime::UNIX_EPOCH).unwrap();
        assert!(saved.starts_with(dir.path().join(".hangar").join("unsaved")));
        assert_eq!(std::fs::read(saved.join("StarterPlayer.StarterPlayerScripts.rbxm")).unwrap(), b"scripts");
        assert!(!saved.join("Lighting.rbxm").exists(), "it has no children");
        let properties: serde_json::Value =
            serde_json::from_slice(&std::fs::read(saved.join("properties.json")).unwrap()).unwrap();
        assert_eq!(properties, serde_json::json!({ "Lighting": { "ClockTime": 3 } }));
        let services: serde_json::Value =
            serde_json::from_slice(&std::fs::read(saved.join("services.json")).unwrap()).unwrap();
        assert_eq!(services, serde_json::json!({ "Workspace": workspace }), "an attribute is in nothing else");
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
        // Another lane in the same folder that closes at the same moment keeps its own.
        let other = Unsaved { terrain: vec![vec![9]], ..Unsaved::default() };
        save(dir.path(), &other, at).unwrap().unwrap();
        assert_eq!(std::fs::read(folder.join(TERRAIN)).unwrap(), [1, 2, 3]);
        assert_eq!(
            std::fs::read(folder.with_file_name(format!("{}-2", hangar_sync::stamp(at))).join(TERRAIN)).unwrap(),
            [9]
        );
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
        assert!(!studios_own(&model("ReplicatedStorage/Cameras", &[("Camera", "Camera", None)])), "not Studio's place");
        let two = [("Camera", "Camera", None), ("Camera", "Camera", None)];
        assert!(!studios_own(&model("Workspace", &two)), "which one Studio made is unknown");
        let mut copied = model("Workspace", &[("Camera", "Camera", None)]);
        copied.cameras = 2;
        assert!(!studios_own(&copied), "Studio's own was there as the place opened");
        assert!(!studios_own(&model(
            "StarterPlayer",
            &[("StarterPlayerScripts", "StarterPlayerScripts", Some("Hud"))]
        )));
    }

    #[test]
    fn what_someone_changed_in_studios_own_is_kept() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        let of = |parent: &str, model: Vec<u8>| {
            let json = serde_json::json!({ "parent": parent, "count": 1 });
            let mut of: UnsavedModel = serde_json::from_value(json).unwrap();
            of.model = model;
            of
        };
        let untouched = STUDIOS_OWN.map(|(parent, model)| of(parent, model.to_vec()));
        for model in &untouched {
            assert!(studios_own(model), "{}", model.parent);
            assert_eq!(parts(model).unwrap(), Parts { models: Vec::new(), changed: Vec::new() }, "{}", model.parent);
        }
        let changed = |from: &UnsavedModel, class: &str, property: &str, value: Variant| {
            let mut dom = hangar_sync::read_binary(&from.model).unwrap();
            let root = *dom.root().children().iter().find(|r| dom.get_by_ref(**r).unwrap().class == class).unwrap();
            dom.get_by_ref_mut(root).unwrap().properties.insert(property.into(), value);
            let mut model = of(&from.parent, Vec::new());
            rbx_binary::to_writer(&mut model.model, &dom, dom.root().children()).unwrap();
            model
        };
        let at = Vector3::new(11., 22., 33.);
        let wide = changed(&untouched[0], "Camera", "FieldOfView", Variant::Float32(30.));
        assert!(!studios_own(&wide));
        assert_eq!(parts(&wide).unwrap().changed, ["Workspace/Camera's FieldOfView"]);
        let chat = changed(&untouched[2], "BubbleChatConfiguration", "MaxDistance", Variant::Float32(5.));
        assert!(!studios_own(&chat));
        let looking = changed(&untouched[0], "Camera", "CFrame", Variant::CFrame(CFrame::new(at, Matrix3::identity())));
        assert!(!studios_own(&looking), "it may be someone's shot, so it is saved");
        let parts = parts(&looking).unwrap();
        assert!(parts.models.is_empty() && parts.changed.is_empty(), "the new Studio has its own");
    }

    #[test]
    fn work_goes_back_beside_what_the_new_studio_made_by_itself() {
        let names = |data: &[u8]| {
            let dom = hangar_sync::read_binary(data).unwrap();
            dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap().name.clone()).collect::<Vec<_>>()
        };
        let mixed = model("Workspace", &[("Camera", "Camera", None), ("Map", "Folder", Some("Door"))]);
        let back = parts(&mixed).unwrap().models;
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].0.as_str(), names(&back[0].1)), ("Workspace", vec!["Map".to_string()]));
        let inside = model("StarterPlayer", &[("StarterPlayerScripts", "StarterPlayerScripts", Some("Hud"))]);
        let back = parts(&inside).unwrap().models;
        assert_eq!(back[0].0, "StarterPlayer/StarterPlayerScripts");
        assert_eq!(names(&back[0].1), ["Hud"]);
        let only = model("Workspace", &[("Map", "Folder", None)]);
        assert_eq!(parts(&only).unwrap().models, [("Workspace".to_string(), only.model.clone())], "as Studio sent it");
    }

    #[test]
    fn a_reference_out_of_what_loads_together_is_lost() {
        use rbx_dom_weak::InstanceBuilder;
        let look = |name: &str| {
            InstanceBuilder::new("ObjectValue").with_name(name).with_property("Value", Variant::Ref(Ref::none()))
        };
        let map = InstanceBuilder::new("Folder").with_name("HP/MP").with_children([look("Look"), look("Look")]);
        let inside = InstanceBuilder::new("ObjectValue").with_name("Inside").with_property("Value", map.referent());
        let held = InstanceBuilder::new("ObjectValue").with_name("Held").with_property("Value", map.referent());
        let camera = InstanceBuilder::new("Camera").with_name("Camera").with_child(inside);
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children([map.with_child(held), camera]));
        let mut model = model("Workspace", &[("Map", "Folder", None)]);
        model.model.clear();
        rbx_binary::to_writer(&mut model.model, &dom, dom.root().children()).unwrap();
        let outward = Outward::of(&model).unwrap();
        assert_eq!(outward.properties, [("Value".to_string(), Some("ObjectValue".to_string()))]);
        assert!(outward.lacks(r"Workspace/HP\/MP/Look", "Value"), "written as none");
        assert!(outward.lacks("Workspace/Camera/Inside", "Value"), "to what loads apart");
        assert!(!outward.lacks(r"Workspace/HP\/MP/Held", "Value"), "the model holds that");
        assert!(!outward.lacks("Workspace/Ground/Look", "Value"), "not in the model");
        let under = |at, path: &str| outward.inside(at, path, "Value");
        let roots = under(None, "Workspace");
        let map = roots.iter().find(|(_, path)| path == r"Workspace/HP\/MP").unwrap();
        let looks: Vec<String> = under(Some(map.0), &map.1).into_iter().map(|(_, path)| path).collect();
        assert_eq!(looks, [r"Workspace/HP\/MP/Look[1]", r"Workspace/HP\/MP/Look[2]"], "each, and not what has one");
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

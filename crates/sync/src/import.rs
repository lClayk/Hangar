//! Import place: a new Rojo project made from a place open in Studio. The project file declares
//! each container (a service, or StarterPlayerScripts and StarterCharacterScripts) with a `$path`
//! of its own under `src/`, then every child Studio sent is written there as a Studio addition
//! would be (`Tree::write_back`), so imported files follow the same ownership rules as two-way sync.
//! A service's own properties go the same way, as two-way sync writes Studio's edit of one: those
//! not at their default, in its folder's `init.meta.json`, or its node's `$properties` without one.

use std::path::{Path, PathBuf};

use rbx_dom_weak::types::Ref;
use serde_json::{Map, Value, json};

use crate::{Change, FileChange, Skipped, Tree, dom};

/// One container of the place, as the bridge sends it.
#[derive(Debug, Clone, Default)]
pub struct ImportRoot {
    /// Its names from below the DataModel: `["ReplicatedStorage"]`,
    /// `["StarterPlayer", "StarterPlayerScripts"]`.
    pub path: Vec<String>,
    pub class: String,
    /// An rbxm with one root per child Studio could serialize; empty for none.
    pub children: Vec<u8>,
    /// A service's own properties a plugin can set, as a project file writes them (bridge 25).
    pub properties: Map<String, Value>,
}

/// What `import` wrote, and what it could not.
#[derive(Debug, Default)]
pub struct Imported {
    pub project_file: PathBuf,
    pub files: Vec<FileChange>,
    pub skipped: Vec<Skipped>,
}

/// Write a project named `name` into `folder`, which must be missing or empty: its
/// `default.project.json`, then each container's children under `src/<container>`. Workspace keeps
/// Studio's own children (Terrain, Camera) by `$ignoreUnknownInstances`.
pub fn import(folder: &Path, name: &str, roots: &[ImportRoot]) -> Result<Imported, String> {
    if std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!("{} is not empty; import into an empty folder", folder.display()));
    }
    // Untrusted: the names become project file keys and folders under src/.
    if let Some(root) = roots.iter().find(|r| r.path.is_empty() || !r.path.iter().all(|name| plain(name))) {
        return Err(format!("Studio named a container Hangar does not import: {}", root.path.join("/")));
    }
    let mut doms = Vec::new();
    for root in roots.iter().filter(|r| !r.children.is_empty()) {
        let dom = crate::dom::read_binary(&root.children)
            .map_err(|e| format!("{}: Studio's model could not be read: {e}", root.path.join("/")))?;
        doms.push((root, dom));
    }
    let mut tree = Map::new();
    tree.insert("$className".into(), json!("DataModel"));
    for root in roots {
        let has_children = doms.iter().any(|(r, _)| std::ptr::eq(*r, root));
        // Names never start with `$`, so every node they reach is an object.
        let mut node = &mut tree;
        for name in &root.path {
            node = node
                .entry(name.clone())
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or("A container is not an object")?;
        }
        node.insert("$className".into(), json!(root.class));
        if has_children {
            node.insert("$path".into(), json!(source_dir(root)));
        }
        if root.class == "Workspace" {
            node.insert("$ignoreUnknownInstances".into(), json!(true));
        }
    }
    let project = json!({ "name": name, "tree": tree });
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let project_file = folder.join("default.project.json");
    let text = serde_json::to_string_pretty(&project).map_err(|e| e.to_string())?;
    std::fs::write(&project_file, text + "\n").map_err(|e| format!("Could not write default.project.json: {e}"))?;
    for (root, _) in &doms {
        let dir = folder.join(source_dir(root));
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    }

    let mut tree = Tree::open(&project_file)?;
    let mut changes = Vec::new();
    let mut skipped = Vec::new();
    for root in roots.iter().filter(|root| !root.properties.is_empty()) {
        if let Some(id) = tree.find(&root.path) {
            changes.push(Change::ServiceProperties { id, properties: root.properties.clone() });
        }
    }
    for (root, dom) in &doms {
        let Some(parent) = tree.find(&root.path) else {
            skipped.push(Skipped { instance: root.path.join("/"), reason: "it did not load from the project".into() });
            continue;
        };
        let children: Vec<Ref> = dom.root().children().to_vec();
        for child in children {
            match dom::write(dom, &[child]) {
                Ok(model) => changes.push(Change::Added { parent: parent.clone(), model, holds: false }),
                Err(error) => {
                    let name = dom.get_by_ref(child).map_or_else(String::new, |i| i.name.clone());
                    skipped.push(Skipped { instance: format!("{}/{name}", root.path.join("/")), reason: error });
                }
            }
        }
    }
    let done = tree.write_back(&changes, None, &|_| {});
    skipped.extend(done.skipped.into_iter().chain(done.declared));
    let mut files = vec![FileChange { path: project_file.clone(), action: crate::FileAction::Created }];
    files.extend(done.files);
    Ok(Imported { project_file, files, skipped })
}

/// Whether `name` can name a container: not empty, no slashes, not `.` or `..` (it names a folder
/// under src/), and not a `$` key of the project file.
fn plain(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.starts_with('$') && !name.contains(['/', '\\'])
}

/// Where a container's files go, relative to the project folder: `src/<its own name>`, so
/// StarterPlayer's own children and StarterPlayerScripts never share a folder.
fn source_dir(root: &ImportRoot) -> String {
    format!("src/{}", root.path.last().map_or("", String::as_str))
}

impl Tree {
    /// The id of the node at `path`, names from below the root.
    pub(crate) fn find(&self, path: &[String]) -> Option<String> {
        let mut id = crate::diff::ROOT_ID.to_string();
        for name in path {
            let node = self.node(&id)?;
            let ids = crate::diff::child_ids(&id, &node.children);
            id = node.children.iter().zip(ids).find(|(child, _)| &child.name == name).map(|(_, id)| id)?;
        }
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use super::*;

    /// An rbxm with one root per instance, as the bridge sends a container's children.
    fn children(instances: Vec<InstanceBuilder>) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let refs: Vec<Ref> = instances.into_iter().map(|i| dom.insert(root, i)).collect();
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, &refs).unwrap();
        out
    }

    fn script(class: &str, name: &str, source: &str) -> InstanceBuilder {
        InstanceBuilder::new(class).with_name(name).with_property("Source", Variant::String(source.into()))
    }

    #[test]
    fn a_studio_place_becomes_a_project_that_loads_back_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("MyGame");
        let shared =
            InstanceBuilder::new("Folder").with_name("Shared").with_child(script("ModuleScript", "Util", "return 1"));
        let roots = vec![
            ImportRoot {
                path: vec!["ReplicatedStorage".into()],
                class: "ReplicatedStorage".into(),
                children: children(vec![shared]),
                ..Default::default()
            },
            ImportRoot {
                path: vec!["ServerScriptService".into()],
                class: "ServerScriptService".into(),
                children: children(vec![script("Script", "Main", "print(1)")]),
                ..Default::default()
            },
            ImportRoot {
                path: vec!["StarterPlayer".into(), "StarterPlayerScripts".into()],
                class: "StarterPlayerScripts".into(),
                children: children(vec![script("LocalScript", "Input", "print(2)")]),
                ..Default::default()
            },
            ImportRoot {
                path: vec!["Workspace".into()],
                class: "Workspace".into(),
                children: children(vec![InstanceBuilder::new("Part").with_name("Door")]),
                ..Default::default()
            },
            ImportRoot { path: vec!["Lighting".into()], class: "Lighting".into(), ..Default::default() },
        ];
        let imported = import(&folder, "MyGame", &roots).unwrap();
        assert!(imported.skipped.is_empty(), "{:?}", imported.skipped);
        let read = |path: &str| std::fs::read_to_string(folder.join(path)).unwrap();
        assert_eq!(read("src/ReplicatedStorage/Shared/Util.luau"), "return 1");
        assert_eq!(read("src/ServerScriptService/Main.server.luau"), "print(1)");
        assert_eq!(read("src/StarterPlayerScripts/Input.client.luau"), "print(2)");
        assert!(folder.join("src/Workspace/Door.model.json").is_file());
        let project: serde_json::Value = serde_json::from_str(&read("default.project.json")).unwrap();
        assert_eq!(project["tree"]["Workspace"]["$ignoreUnknownInstances"], true);
        assert!(project["tree"]["Lighting"].get("$path").is_none(), "an empty service has no folder");

        // It loads back as the same place.
        let tree = Tree::open(&imported.project_file).unwrap();
        assert!(tree.errors().is_empty(), "{:?}", tree.errors());
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let util = tree.find(&path(&["ReplicatedStorage", "Shared", "Util"])).unwrap();
        assert_eq!(tree.source(&util), Some("return 1"));
        assert!(tree.find(&path(&["StarterPlayer", "StarterPlayerScripts", "Input"])).is_some());

        // A folder with anything in it is refused.
        assert!(import(&folder, "MyGame", &roots).unwrap_err().contains("not empty"));

        // Names that would escape src/ or clash with the project file's keys are refused.
        for bad in [vec!["Workspace", "$className"], vec![".."], vec!["Workspace", ""], vec![]] {
            let bad = ImportRoot { path: bad.into_iter().map(String::from).collect(), ..roots[0].clone() };
            let error = import(&dir.path().join("Other"), "Other", &[roots[3].clone(), bad]).unwrap_err();
            assert!(error.contains("does not import"), "{error}");
        }
    }

    #[test]
    fn a_services_own_properties_are_imported_where_two_way_sync_writes_them() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("MyGame");
        let properties = |value: serde_json::Value| value.as_object().unwrap().clone();
        let brightness = crate::writeback::default("Lighting", "Brightness").unwrap();
        let at_default = crate::writeback::json_value("Lighting", "Brightness", brightness).unwrap();
        let roots = vec![
            ImportRoot {
                path: vec!["Workspace".into()],
                class: "Workspace".into(),
                children: children(vec![InstanceBuilder::new("Part").with_name("Door")]),
                properties: properties(json!({ "Gravity": 150 })),
            },
            ImportRoot {
                path: vec!["Lighting".into()],
                class: "Lighting".into(),
                properties: properties(json!({ "Ambient": [0.5, 0.25, 0], "Brightness": at_default })),
                ..Default::default()
            },
        ];
        let imported = import(&folder, "MyGame", &roots).unwrap();
        assert!(imported.skipped.is_empty(), "{:?}", imported.skipped);
        let read = |path: &str| -> serde_json::Value {
            crate::project::parse_json(&std::fs::read_to_string(folder.join(path)).unwrap()).unwrap()
        };
        // A service with a folder keeps them in its init.meta.json, one without in its node.
        assert_eq!(
            read("src/Workspace/init.meta.json"),
            json!({ "className": "Workspace", "properties": { "Gravity": 150 } })
        );
        let lighting = &read("default.project.json")["tree"]["Lighting"];
        assert_eq!(lighting["$properties"], json!({ "Ambient": [0.5, 0.25, 0] }), "at its default, left out");

        let tree = Tree::open(&imported.project_file).unwrap();
        assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    }
}

//! Writing changes made in Studio back to files.

mod common;

use std::path::Path;

use hangar_sync::{Change, FileAction, Tree, WriteBack};
use rbx_dom_weak::types::{Attributes, Color3, Ref, Tags, UDim, UDim2, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde_json::{Value, json};

fn id(tree: &Tree, path: &str) -> String {
    let mut node = tree.hydrate();
    for name in path.split('/') {
        node = node["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {path}"))
            .clone();
    }
    node["id"].as_str().unwrap().to_string()
}

/// An rbxm of one instance (with its children), as the bridge sends it.
fn model(instance: InstanceBuilder) -> Vec<u8> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let r = dom.insert(root, instance);
    let mut out = Vec::new();
    rbx_binary::to_writer(&mut out, &dom, &[r]).unwrap();
    out
}

fn attributes(pairs: &[(&str, Variant)]) -> Attributes {
    let mut attributes = Attributes::new();
    for (key, value) in pairs {
        attributes.insert(key.to_string(), value.clone());
    }
    attributes
}

fn json(dir: &Path, file: &str) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(file)).unwrap()).unwrap()
}

fn text(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

/// Writes the changes `changes` makes from the tree back with a journal beside it, and returns the result.
fn write_back(dir: &Path, tree: &mut Tree, changes: impl FnOnce(&Tree) -> Vec<Change>) -> WriteBack {
    let changes = changes(tree);
    tree.write_back(&changes, Some(&dir.join("journal")), &|_| {})
}

fn open(dir: &Path) -> Tree {
    Tree::open(&dir.join("default.project.json")).unwrap()
}

fn journal_entries(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut entries: Vec<_> =
        std::fs::read_dir(dir.join("journal")).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    entries.sort();
    entries
}

const UTIL: &str = "ReplicatedStorage/Shared/Util";

#[test]
fn a_script_edit_rewrites_its_file_and_journals_the_old_one() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let util = id(&tree, UTIL);
    let done =
        write_back(dir.path(), &mut tree, |_| vec![Change::Source { id: util.clone(), source: "return 42\n".into() }]);
    assert_eq!(text(dir.path(), "src/shared/Util.luau"), "return 42\n");
    assert_eq!(done.files.len(), 1);
    assert_eq!(done.files[0].action, FileAction::Wrote);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let patch = done.patch.unwrap();
    assert_eq!(
        (patch.updated[0].id.as_str(), patch.updated[0].source.as_deref()),
        (util.as_str(), Some("return 42\n"))
    );

    let [entry] = &journal_entries(dir.path())[..] else { panic!("one journal entry") };
    assert_eq!(std::fs::read_to_string(entry.join("src/shared/Util.luau")).unwrap(), "local M = {}\nreturn M\n");
    assert_eq!(std::fs::read_to_string(entry.join("changes.txt")).unwrap(), "wrote src/shared/Util.luau\n");

    // The same source again changes nothing.
    let again = write_back(dir.path(), &mut tree, |_| vec![Change::Source { id: util, source: "return 42\n".into() }]);
    assert!(again.files.is_empty() && again.patch.is_none());
    assert_eq!(journal_entries(dir.path()).len(), 1);
}

#[test]
fn files_keep_their_line_endings() {
    let dir = common::scratch("place");
    let crlf = |file: &str| {
        let path = dir.path().join(file);
        let text = std::fs::read_to_string(&path).unwrap().replace('\n', "\r\n");
        std::fs::write(path, text).unwrap();
    };
    crlf("src/shared/Util.luau");
    crlf("src/shared/Util.meta.json");
    let mut tree = open(dir.path());
    let util = id(&tree, UTIL);
    let copy = InstanceBuilder::new("ModuleScript")
        .with_name("Util")
        .with_property("Attributes", attributes(&[("Version", Variant::Float64(5.0))]))
        .with_property("Tags", Tags::new());
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Source { id: util.clone(), source: "local M = {}\nreturn 7\n".into() },
            Change::Properties { id: util.clone(), model: Some(model(copy)) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/shared/Util.luau"), "local M = {}\r\nreturn 7\r\n");
    let meta = text(dir.path(), "src/shared/Util.meta.json");
    assert!(meta.contains("\r\n") && !meta.replace("\r\n", "").contains('\n'), "{meta:?}");
    // The same source again is no change, though Studio sends it with LF.
    let again = write_back(dir.path(), &mut tree, |_| {
        vec![Change::Source { id: util, source: "local M = {}\nreturn 7\n".into() }]
    });
    assert!(again.files.is_empty(), "{:?}", again.files);
}

#[test]
fn properties_go_to_the_meta_file_and_keep_its_other_keys() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    // Version 3 -> 4 and a new tag; markers (HangarId, other tools' `__` names) never reach a file.
    let marked = [("Version", Variant::Float64(4.0)), ("HangarId", "x".into()), ("__MCPTopologyMode", "x".into())];
    let copy = InstanceBuilder::new("ModuleScript")
        .with_name("Util")
        .with_property("Attributes", attributes(&marked))
        .with_property("Tags", Tags::from(vec!["Core".to_string(), "Shared".into(), "New".into()]));
    let done =
        write_back(dir.path(), &mut tree, |t| vec![Change::Properties { id: id(t, UTIL), model: Some(model(copy)) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    // Whole numbers stay whole, and short values stay on one line the way people write them.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/shared/Util.meta.json")).unwrap(),
        "{
  \"attributes\": { \"Version\": 4 },
  \"properties\": { \"Tags\": [\"Core\", \"Shared\", \"New\"] }
}
"
    );

    // A directory's init.meta.json keeps its className.
    let folder = InstanceBuilder::new("Configuration")
        .with_name("Folder")
        .with_property("Attributes", attributes(&[("Kind", "settings".into())]));
    let path = "ReplicatedStorage/Shared/Folder";
    write_back(dir.path(), &mut tree, |t| vec![Change::Properties { id: id(t, path), model: Some(model(folder)) }]);
    assert_eq!(
        json(dir.path(), "src/shared/Folder/init.meta.json"),
        json!({ "className": "Configuration", "attributes": { "Kind": "settings" } })
    );

    // A project node with a `$path` keeps its properties in that folder's init.meta.json.
    let shared = InstanceBuilder::new("Folder")
        .with_name("Shared")
        .with_property("Attributes", attributes(&[("Theme", "dark".into())]));
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::Properties { id: id(t, "ReplicatedStorage/Shared"), model: Some(model(shared)) }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(json(dir.path(), "src/shared/init.meta.json"), json!({ "attributes": { "Theme": "dark" } }));

    // Back to the default: the key goes.
    let cleared = InstanceBuilder::new("ModuleScript")
        .with_name("Util")
        .with_property("Attributes", attributes(&[("Version", Variant::Float64(4.0))]))
        .with_property("Tags", Tags::new());
    write_back(dir.path(), &mut tree, |t| vec![Change::Properties { id: id(t, UTIL), model: Some(model(cleared)) }]);
    assert_eq!(json(dir.path(), "src/shared/Util.meta.json"), json!({ "attributes": { "Version": 4 } }));
}

#[test]
fn edits_inside_a_model_json_rewrite_it_in_place() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let root = InstanceBuilder::new("Part")
        .with_name("Root")
        .with_property("Anchored", true)
        .with_property("Color", Color3::new(1.0, 0.0, 0.0));
    let light = InstanceBuilder::new("PointLight")
        .with_name("Light")
        .with_property("Attributes", attributes(&[("Flicker", true.into())]));
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Properties { id: id(t, "ReplicatedStorage/Shared/Thing/Root"), model: Some(model(root)) },
            Change::Properties { id: id(t, "ReplicatedStorage/Shared/Thing/Light"), model: Some(model(light)) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let file = json(dir.path(), "src/shared/Thing.model.json");
    let root = &file["children"][0];
    assert_eq!(root["properties"], json!({ "Anchored": true, "Size": [2, 2, 2], "Color": [1, 0, 0] }));
    assert_eq!(
        (root["id"].as_str(), &root["tags"]),
        (Some("thing-root"), &json!(["Spawn"])),
        "keys Hangar does not read stay"
    );
    assert_eq!(file["children"][1]["attributes"], json!({ "Flicker": true }));
    assert_eq!(file["attributes"], json!({ "Rojo_Target_PrimaryPart": "thing-root" }));

    let light = id(&tree, "ReplicatedStorage/Shared/Thing/Light");
    write_back(dir.path(), &mut tree, |_| vec![Change::Removed { id: light }]);
    let file = json(dir.path(), "src/shared/Thing.model.json");
    assert_eq!(file["children"].as_array().unwrap().len(), 1);
}

#[test]
fn new_instances_become_files() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let shared = id(&tree, "ReplicatedStorage/Shared");
    let module = InstanceBuilder::new("ModuleScript").with_name("Signal").with_property("Source", "return 1\n");
    let ui = InstanceBuilder::new("Folder")
        .with_name("Ui")
        .with_child(InstanceBuilder::new("LocalScript").with_name("Hud").with_property("Source", "print('hud')"))
        .with_child(
            InstanceBuilder::new("Frame")
                .with_name("Panel")
                .with_property("Size", UDim2::new(UDim::new(0.5, 0), UDim::new(0.0, 40))),
        );
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Added { parent: shared.clone(), model: model(module) },
            Change::Added { parent: shared.clone(), model: model(ui) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/shared/Signal.luau"), "return 1\n");
    assert_eq!(text(dir.path(), "src/shared/Ui/Hud.client.luau"), "print('hud')");
    assert_eq!(
        json(dir.path(), "src/shared/Ui/Panel.model.json"),
        json!({ "className": "Frame", "properties": { "Size": { "UDim2": [[0.5, 0], [0.0, 40]] } } })
    );
    assert_eq!(done.patch.unwrap().added.len(), 2, "the other Studios get both subtrees");
    let ids = |path: &str| Some(id(&tree, &format!("ReplicatedStorage/Shared/{path}")));
    assert_eq!(done.adopted, vec![(0, vec![ids("Signal")]), (1, vec![ids("Ui"), ids("Ui/Hud"), ids("Ui/Panel")])]);

    // Instances that refer to each other (a weld) need a binary model.
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let car = dom.insert(root, InstanceBuilder::new("Model").with_name("Car"));
    let a = dom.insert(car, InstanceBuilder::new("Part").with_name("A"));
    let b = dom.insert(car, InstanceBuilder::new("Part").with_name("B"));
    dom.insert(car, InstanceBuilder::new("WeldConstraint").with_property("Part0", a).with_property("Part1", b));
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[car]).unwrap();
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Added { parent: shared, model: bytes }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let written =
        rbx_binary::from_reader(std::fs::File::open(dir.path().join("src/shared/Car.rbxm")).unwrap()).unwrap();
    let weld = written.descendants().find(|i| i.class == "WeldConstraint").unwrap();
    assert!(matches!(weld.properties.get(&"Part0".into()), Some(Variant::Ref(r)) if *r != Ref::none()));
}

#[test]
fn a_child_added_to_a_script_file_turns_it_into_a_folder() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let child = InstanceBuilder::new("ModuleScript").with_name("Inner").with_property("Source", "return 2");
    let done = write_back(dir.path(), &mut tree, |t| vec![Change::Added { parent: id(t, UTIL), model: model(child) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/shared/Util/init.luau"), "local M = {}\nreturn M\n");
    assert!(dir.path().join("src/shared/Util/init.meta.json").is_file());
    assert_eq!(text(dir.path(), "src/shared/Util/Inner.luau"), "return 2");
    assert!(!dir.path().join("src/shared/Util.luau").exists());
    assert_eq!(done.adopted, vec![(0, vec![Some(id(&tree, &format!("{UTIL}/Inner")))])]);
}

#[test]
fn removals_delete_what_owned_the_instance() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::Removed { id: id(t, UTIL) }, Change::Removed { id: id(t, "ReplicatedStorage/Shared/Module") }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    for gone in ["src/shared/Util.luau", "src/shared/Util.meta.json", "src/shared/Module"] {
        assert!(!dir.path().join(gone).exists(), "{gone}");
    }
    let [entry] = &journal_entries(dir.path())[..] else { panic!("one journal entry") };
    assert!(entry.join("src/shared/Module/Child.luau").is_file(), "a deleted folder is kept whole");
    assert_eq!(done.patch.unwrap().removed.len(), 2);
}

#[test]
fn renames_and_moves_move_files_and_remap_ids() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let (util, module, child) = (
        id(&tree, UTIL),
        id(&tree, "ReplicatedStorage/Shared/Module"),
        id(&tree, "ReplicatedStorage/Shared/Module/Child"),
    );
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Name { id: util.clone(), name: "Tools".into() },
            Change::Name { id: module.clone(), name: "Mod".into() },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert!(
        dir.path().join("src/shared/Tools.luau").is_file() && dir.path().join("src/shared/Tools.meta.json").is_file()
    );
    assert!(dir.path().join("src/shared/Mod/Child.luau").is_file());
    let tools = id(&tree, "ReplicatedStorage/Shared/Tools");
    assert!(done.remap.contains(&(util, tools.clone())));
    assert!(done.remap.contains(&(module, id(&tree, "ReplicatedStorage/Shared/Mod"))));
    assert!(done.remap.contains(&(child, id(&tree, "ReplicatedStorage/Shared/Mod/Child"))), "{:?}", done.remap);

    // Into another directory: the file and its meta move.
    let folder = id(&tree, "ReplicatedStorage/Shared/Folder");
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![Change::Moved { id: tools.clone(), parent: folder, model: Vec::new() }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert!(dir.path().join("src/shared/Folder/Tools.luau").is_file());
    assert!(dir.path().join("src/shared/Folder/Tools.meta.json").is_file());
    assert_eq!(done.remap, vec![(tools, id(&tree, "ReplicatedStorage/Shared/Folder/Tools"))]);

    // A folder removed while what is in it moves out, as undoing "make a folder and move into it"
    // does: the moves happen before the folder goes.
    let folder = id(&tree, "ReplicatedStorage/Shared/Folder");
    let inside = id(&tree, "ReplicatedStorage/Shared/Folder/Inside");
    let shared = id(&tree, "ReplicatedStorage/Shared");
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![Change::Removed { id: folder }, Change::Moved { id: inside, parent: shared, model: Vec::new() }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/shared/Inside.luau"), "return true\n");
    assert!(!dir.path().join("src/shared/Folder").exists());
}

#[test]
fn declared_and_generated_instances_are_not_written() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let project = text(dir.path(), "default.project.json");
    let part = InstanceBuilder::new("Part").with_name("Baseplate").with_property("Anchored", false);
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Properties { id: id(t, "Workspace/Baseplate"), model: Some(model(part)) },
            // Workspace is the project's and Studio owns what is added there.
            Change::Added { parent: id(t, "Workspace"), model: model(InstanceBuilder::new("Part").with_name("Wall")) },
            // Data.json makes a ModuleScript; its source is not a script file's.
            Change::Source { id: id(t, "ReplicatedStorage/Shared/Data"), source: "return 1".into() },
        ]
    });
    assert_eq!(text(dir.path(), "default.project.json"), project);
    assert!(done.files.is_empty() && done.patch.is_none());
    let skipped: Vec<(&str, &str)> = done.skipped.iter().map(|s| (s.instance.as_str(), s.reason.as_str())).collect();
    assert_eq!(skipped.len(), 3, "{skipped:?}");
    assert_eq!(skipped[0].0, "Workspace/Baseplate");
    assert!(skipped[0].1.contains("default.project.json"));
    assert_eq!(skipped[1].0, "Workspace/Wall");
    assert!(skipped[2].1.contains("Data.json"), "{}", skipped[2].1);
}

#[test]
fn reference_changes_are_reported_as_not_written() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::from_json(&json!({ "kind": "refs", "id": id(t, UTIL), "names": ["Value"] })).unwrap()]
    });
    assert!(done.files.is_empty() && done.patch.is_none());
    let skipped: Vec<String> = done.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(skipped.len(), 1);
    assert!(skipped[0].starts_with(&format!("{UTIL}: Value is a reference")), "{skipped:?}");
}

#[test]
fn a_service_folder_meta_file_names_its_class() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    // ServerScriptService comes from src/server; Rojo reads its init.meta.json as a Folder's
    // unless the file names the class.
    let service = InstanceBuilder::new("ServerScriptService")
        .with_name("ServerScriptService")
        .with_property("LoadStringEnabled", true);
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::Properties { id: id(t, "ServerScriptService"), model: Some(model(service)) }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(
        json(dir.path(), "src/server/init.meta.json"),
        json!({ "className": "ServerScriptService", "properties": { "LoadStringEnabled": true } })
    );
    assert!(open(dir.path()).errors().is_empty(), "{:?}", open(dir.path()).errors());
}

#[test]
fn a_missing_path_folder_is_named_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "StarterGui": {"$path": "src/gui"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    let mut tree = open(dir.path());
    let gui = InstanceBuilder::new("ScreenGui").with_name("ShopGui");
    let done =
        write_back(dir.path(), &mut tree, |t| vec![Change::Added { parent: id(t, "StarterGui"), model: model(gui) }]);
    let skipped: Vec<String> = done.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(
        skipped,
        [
            "StarterGui/ShopGui: the folder src/gui does not exist; create it (default.project.json maps StarterGui there)"
        ]
    );
}

#[test]
fn a_service_studio_cannot_copy_says_where_its_properties_go() {
    let dir = common::scratch("place");
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Properties { id: id(t, "ReplicatedStorage"), model: None },
            Change::Properties { id: id(t, "ServerScriptService"), model: None },
        ]
    });
    let skipped: Vec<String> = done.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(
        skipped,
        [
            "ReplicatedStorage: it is declared in default.project.json; change it there",
            "ServerScriptService: Studio cannot copy a service's properties; set them in src/server/init.meta.json",
        ]
    );
}

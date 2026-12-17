//! Writing changes made in Studio back to files.

mod common;

use std::path::Path;

use common::{UTIL, id, open, open_fixture, read};
use hangar_sync::{Change, Dialect, FileAction, Format, ID_ATTRIBUTE, PIVOT_ATTRIBUTE, RefTarget, Tree, WriteBack};
use rbx_dom_weak::types::{
    AssetContentMap, Attributes, BinaryString, CFrame, Color3, Enum, Matrix3, Ref, Tags, UDim, UDim2, Variant, Vector3,
};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde_json::{Value, json};

/// An rbxm of one instance (with its children), as the bridge sends it.
fn model(instance: InstanceBuilder) -> Vec<u8> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let r = dom.insert(root, instance);
    let mut out = Vec::new();
    rbx_binary::to_writer(&mut out, &dom, &[r]).unwrap();
    out
}

/// A new subtree under `parent`, as the bridge sends one.
fn added(parent: String, model: Vec<u8>) -> Change {
    Change::Added { parent, model, holds: false }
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

fn journal_entries(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut entries: Vec<_> =
        std::fs::read_dir(dir.join("journal")).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    entries.sort();
    entries
}

#[cfg(windows)]
#[test]
fn a_file_that_allows_writes_but_denies_reads_is_left_alone() {
    use std::os::windows::fs::OpenOptionsExt;
    let (dir, mut tree) = open_fixture("place");
    let path = dir.path().join("src/shared/Util.luau");
    let original = std::fs::read(&path).unwrap();
    // Let another writer in while refusing the read needed to back up the original.
    let lock = std::fs::OpenOptions::new().write(true).share_mode(2).open(&path).unwrap();
    let done = write_back(dir.path(), &mut tree, |tree| {
        vec![Change::Source { id: id(tree, UTIL), source: "return 42".into() }]
    });
    drop(lock);
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert_eq!(done.unwritten, [0]);
    assert!(done.files.is_empty());
}

#[test]
fn a_save_still_in_the_watch_queue_wins_over_stale_studio_source() {
    let (dir, mut tree) = open_fixture("place");
    let util = id(&tree, UTIL);
    let path = dir.path().join("src/shared/Util.luau");
    let saved = "return 99\r\n";
    std::fs::write(&path, saved).unwrap();
    let edit = Change::Source { id: util.clone(), source: "return 'stale'".into() };
    let done = tree.write_back(&[edit], None, &|_| panic!("must not suppress the pending save"));
    assert_eq!(done.unwritten, [0]);
    assert!(done.studio_only.is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    tree.refresh(&[path]).unwrap();
    assert_eq!(tree.source(&util), Some("return 99\n"));
}

#[test]
fn a_script_edit_rewrites_its_file_and_journals_the_old_one() {
    let (dir, mut tree) = open_fixture("place");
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
    let (dir, mut tree) = open_fixture("place");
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
fn properties_go_to_the_meta_file_the_tree_read() {
    // An Argon InstanceData file holds the instance's properties, so they are edited there rather
    // than in a new Door.meta.json, which it would hide.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    let rules = r#"[{ "type": "InstanceData", "pattern": "*.data.json" }]"#;
    let project = format!(r#"{{ "name": "MyGame", "syncRules": {rules}, "tree": {{ "$path": "src" }} }}"#);
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::write(dir.path().join("src/Door.luau"), "return 1").unwrap();
    let data = r#"{ "tags": ["Old"], "attributes": { "Open": false } }"#;
    std::fs::write(dir.path().join("src/Door.data.json"), data).unwrap();
    let mut tree = open(dir.path());
    let copy = InstanceBuilder::new("ModuleScript")
        .with_name("Door")
        .with_property("Attributes", attributes(&[("Open", Variant::Bool(true))]))
        .with_property("Tags", Tags::from(vec!["New".to_string()]));
    let done =
        write_back(dir.path(), &mut tree, |t| vec![Change::Properties { id: id(t, "Door"), model: Some(model(copy)) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let expected = json!({ "attributes": { "Open": true }, "properties": { "Tags": ["New"] } });
    assert_eq!(json(dir.path(), "src/Door.data.json"), expected);
    assert!(!dir.path().join("src/Door.meta.json").exists());
    // A rename keeps its ending.
    let done = write_back(dir.path(), &mut tree, |t| vec![Change::Name { id: id(t, "Door"), name: "Gate".into() }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert!(dir.path().join("src/Gate.luau").is_file() && dir.path().join("src/Gate.data.json").is_file());
}

#[test]
fn edits_inside_a_model_json_rewrite_it_in_place() {
    let (dir, mut tree) = open_fixture("place");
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
    let (dir, mut tree) = open_fixture("place");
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
        vec![added(shared.clone(), model(module)), added(shared.clone(), model(ui))]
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
    let done = write_back(dir.path(), &mut tree, |_| vec![added(shared, bytes)]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let written =
        rbx_binary::from_reader(std::fs::File::open(dir.path().join("src/shared/Car.rbxm")).unwrap()).unwrap();
    let weld = written.descendants().find(|i| i.class == "WeldConstraint").unwrap();
    assert!(matches!(weld.properties.get(&"Part0".into()), Some(Variant::Ref(r)) if *r != Ref::none()));
}

#[test]
fn a_child_added_to_a_script_file_turns_it_into_a_folder() {
    let (dir, mut tree) = open_fixture("place");
    let child = InstanceBuilder::new("ModuleScript").with_name("Inner").with_property("Source", "return 2");
    let done = write_back(dir.path(), &mut tree, |t| vec![added(id(t, UTIL), model(child))]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/shared/Util/init.luau"), "local M = {}\nreturn M\n");
    assert!(dir.path().join("src/shared/Util/init.meta.json").is_file());
    assert_eq!(text(dir.path(), "src/shared/Util/Inner.luau"), "return 2");
    assert!(!dir.path().join("src/shared/Util.luau").exists());
    assert_eq!(done.adopted, vec![(0, vec![Some(id(&tree, &format!("{UTIL}/Inner")))])]);
}

#[test]
fn removals_delete_what_owned_the_instance() {
    let (dir, mut tree) = open_fixture("place");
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
fn an_instance_added_back_takes_the_form_its_deleted_files_had() {
    // An undo or a cut and paste removes an instance and adds it back: its files come back as they were.
    let dir = common::scratch("place");
    std::fs::write(dir.path().join("src/shared/Old.lua"), "return 3").unwrap();
    let mut tree = open(dir.path());
    let shared = id(&tree, "ReplicatedStorage/Shared");
    let done = write_back(dir.path(), &mut tree, |t| {
        let gone = |name: &str| Change::Removed { id: id(t, &format!("ReplicatedStorage/Shared/{name}")) };
        vec![gone("Old"), gone("Module")]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let script = |name: &str| InstanceBuilder::new("ModuleScript").with_name(name).with_property("Source", "return 4");
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![added(shared.clone(), model(script("Old"))), added(shared, model(script("Module")))]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/shared/Old.lua"), "return 4", ".lua stays .lua");
    assert_eq!(text(dir.path(), "src/shared/Module/init.luau"), "return 4", "a directory stays one");
}

#[test]
fn renames_and_moves_move_files_and_remap_ids() {
    let (dir, mut tree) = open_fixture("place");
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
    let (dir, mut tree) = open_fixture("place");
    let project = text(dir.path(), "default.project.json");
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            // Its name is the project file's key.
            Change::Name { id: id(t, "Workspace/Baseplate"), name: "Floor".into() },
            // Workspace is the project's and Studio owns what is added there.
            added(id(t, "Workspace"), model(InstanceBuilder::new("Part").with_name("Wall"))),
            // Data.json makes a ModuleScript; its source is not a script file's.
            Change::Source { id: id(t, "ReplicatedStorage/Shared/Data"), source: "return 1".into() },
            Change::Source { id: id(t, UTIL), source: "return 42\n".into() },
        ]
    });
    assert_eq!(text(dir.path(), "default.project.json"), project);
    assert_eq!(done.files.len(), 1, "only Util is written: {:?}", done.files);
    // Studio keeps the edits not written until the files write those instances.
    assert_eq!(done.unwritten, [0, 1, 2]);
    assert_eq!(done.studio_only, [0, 1, 2]);
    let skipped: Vec<(&str, &str)> = done.skipped.iter().map(|s| (s.instance.as_str(), s.reason.as_str())).collect();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    assert_eq!(skipped[0].0, "Workspace/Wall");
    assert!(skipped[1].1.contains("Data.json"), "{}", skipped[1].1);
    // A refusal the project file holds is apart, so the host lists it once a session.
    let [declared] = &done.declared[..] else { panic!("{:?}", done.declared) };
    assert_eq!(declared.instance, "Workspace/Baseplate");
    assert!(declared.reason.contains("default.project.json"), "{}", declared.reason);
}

#[test]
fn a_project_node_without_path_takes_property_edits_in_place() {
    let (dir, mut tree) = open_fixture("place");
    let before = text(dir.path(), "default.project.json");
    // Size changes, Material goes back to its default, Transparency is new.
    let part = InstanceBuilder::new("Part")
        .with_name("Baseplate")
        .with_property("Size", Vector3::new(64.0, 2.0, 64.0))
        .with_property("Anchored", true)
        .with_property("Color", Color3::new(0.2, 0.4, 0.6))
        .with_property("Material", Enum::from_u32(256))
        .with_property("CFrame", CFrame::new(Vector3::new(0.0, -0.5, 0.0), Matrix3::identity()))
        .with_property("Transparency", 0.5f32);
    // Speed changes, Label goes, Mode is new; Enabled and Offset stay.
    let config = InstanceBuilder::new("Configuration").with_name("Config").with_property(
        "Attributes",
        attributes(&[
            ("Speed", Variant::Float64(20.0)),
            ("Enabled", Variant::Bool(true)),
            ("Offset", Variant::Vector3(Vector3::new(1.0, 2.0, 3.0))),
            ("Mode", "hard".into()),
        ]),
    );
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Properties { id: id(t, "Workspace/Baseplate"), model: Some(model(part)) },
            Change::Properties { id: id(t, "ReplicatedStorage/Config"), model: Some(model(config)) },
        ]
    });
    assert!(done.skipped.is_empty() && done.declared.is_empty(), "{:?} {:?}", done.skipped, done.declared);
    assert!(done.unwritten.is_empty() && done.patch.is_some());
    // Only the changed values differ: the comment, the key order and the trailing commas stay.
    let after = text(dir.path(), "default.project.json");
    let expected = before
        .replace(
            r#"{ "Speed": 16, "Label": "fast", "Enabled": true, "Offset": { "Vector3": [1, 2, 3] } }"#,
            "{\n          \"Speed\": 20,\n          \"Enabled\": true,\n          \"Offset\": { \"Vector3\": [1, 2, 3] },\n          \"Mode\": \"hard\"\n        }",
        )
        .replace("\"Size\": [64, 1, 64],", "\"Size\": [64, 2, 64],")
        .replace("          \"Material\": \"Grass\",\n", "")
        .replace(
            "\"CFrame\": [0, -0.5, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1],\n",
            "\"CFrame\": [0, -0.5, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1],\n          \"Transparency\": 0.5,\n",
        );
    assert_eq!(after, expected);
    // The old file is in the journal.
    let [entry] = &journal_entries(dir.path())[..] else { panic!("one journal entry") };
    assert_eq!(std::fs::read_to_string(entry.join("default.project.json")).unwrap(), before);
    // The files read back as Studio has them.
    let dom = read(&open(dir.path()).build(Format::Rbxl).unwrap());
    let baseplate = dom.descendants().find(|i| i.name == "Baseplate").unwrap();
    assert_eq!(baseplate.properties.get(&"Size".into()), Some(&Variant::Vector3(Vector3::new(64.0, 2.0, 64.0))));
    assert_eq!(baseplate.properties.get(&"Transparency".into()), Some(&Variant::Float32(0.5)));
    // Its name is still the project file's.
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::Name { id: id(t, "Workspace/Baseplate"), name: "F".into() }]
    });
    assert_eq!(done.declared.len(), 1, "{:?}", done.declared);
    assert_eq!(text(dir.path(), "default.project.json"), after);
}

#[test]
fn a_nested_projects_node_is_edited_in_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let outer = r#"{"name": "MyGame", "tree": {"$className": "DataModel",
        "ReplicatedStorage": {"Pack": {"$path": "pack"}}}}"#;
    std::fs::write(dir.path().join("default.project.json"), outer).unwrap();
    std::fs::create_dir(dir.path().join("pack")).unwrap();
    let inner = r#"{"name": "Pack", "tree": {"$className": "Folder",
        "Settings": {"$className": "Configuration", "$attributes": {"Level": 1}}}}"#;
    std::fs::write(dir.path().join("pack/default.project.json"), inner).unwrap();
    let mut tree = open(dir.path());
    let level = |level: f64| attributes(&[("Level", Variant::Float64(level))]);
    let settings = InstanceBuilder::new("Configuration").with_name("Settings").with_property("Attributes", level(2.0));
    let pack = InstanceBuilder::new("Folder").with_name("Pack").with_property("Attributes", level(3.0));
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Properties { id: id(t, "ReplicatedStorage/Pack/Settings"), model: Some(model(settings)) },
            // The mounted project's root is the outer node's, which has a `$path`.
            Change::Properties { id: id(t, "ReplicatedStorage/Pack"), model: Some(model(pack)) },
        ]
    });
    assert_eq!(done.unwritten, [1], "{:?}", done.declared);
    assert_eq!(text(dir.path(), "default.project.json"), outer);
    assert_eq!(json(dir.path(), "pack/default.project.json")["tree"]["Settings"]["$attributes"], json!({ "Level": 2 }));
}

#[test]
fn a_project_override_does_not_block_another_property_in_the_same_copy() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name":"MyGame","tree":{"$className":"DataModel","Workspace":{
        "Block":{"$path":"Block.model.json","$properties":{"Anchored":true}}}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::write(dir.path().join("Block.model.json"), r#"{"className":"Part"}"#).unwrap();
    let mut tree = open(dir.path());
    let copy = InstanceBuilder::new("Part")
        .with_name("Block")
        .with_property("Anchored", false)
        .with_property("Transparency", 0.5f32);
    let done = write_back(dir.path(), &mut tree, |tree| {
        vec![Change::Properties { id: id(tree, "Workspace/Block"), model: Some(model(copy)) }]
    });
    assert_eq!(done.studio_only, [0]);
    assert_eq!(done.unwritten, [0]);
    assert_eq!(text(dir.path(), "default.project.json"), project);
    assert_eq!(json(dir.path(), "Block.model.json")["properties"], json!({"Transparency": 0.5}));
}

#[test]
fn a_failed_file_write_keeps_the_whole_batch_retryable() {
    let (dir, mut tree) = open_fixture("place");
    let before = text(dir.path(), "src/shared/Util.luau");
    std::fs::write(dir.path().join("journal"), "not a directory").unwrap();
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Source { id: id(t, "ReplicatedStorage/Shared/Data"), source: "return 1".into() },
            Change::Source { id: id(t, UTIL), source: "return 2".into() },
        ]
    });
    assert_eq!(done.unwritten, [0, 1]);
    assert!(done.studio_only.is_empty());
    assert_eq!(text(dir.path(), "src/shared/Util.luau"), before);
}

#[test]
fn refs_outside_a_binary_model_go_as_rojo_attributes_naming_a_rojo_id() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "ReplicatedStorage": {"$path": "src"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir_all(dir.path().join("src/Gate")).unwrap();
    std::fs::write(dir.path().join("src/Gate/Lock.luau"), "return true\n").unwrap();
    let door = json!({
        "className": "Model",
        "attributes": { "Rojo_Target_PrimaryPart": "door-frame" },
        "children": [{ "name": "Frame", "className": "Part", "attributes": { "Rojo_Id": "door-frame" } }]
    });
    std::fs::write(dir.path().join("src/Door.model.json"), door.to_string()).unwrap();
    let value = |name: &str| json!({ "name": name, "className": "ObjectValue" });
    let keys = json!({ "className": "Folder", "children": [value("Key"), value("Spare")] });
    std::fs::write(dir.path().join("src/Keys.model.json"), keys.to_string()).unwrap();
    let mut tree = open(dir.path());
    let at = |path: &str| id(&tree, &format!("ReplicatedStorage/{path}"));
    let (gate, frame, door, key, spare) = (at("Gate"), at("Door/Frame"), at("Door"), at("Keys/Key"), at("Keys/Spare"));
    let opened = InstanceBuilder::new("Folder")
        .with_name("Gate")
        .with_property("Attributes", attributes(&[("Open", true.into())]));

    // The Gate gets a new Rojo_Id, in the meta file this batch also writes its own edit to, and
    // both references name it.
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Properties { id: gate.clone(), model: Some(model(opened)) },
            Change::Refs { id: key.clone(), refs: vec![("Value".into(), RefTarget::Synced(gate.clone()))] },
            Change::Refs { id: spare.clone(), refs: vec![("Value".into(), RefTarget::Synced(gate.clone()))] },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let meta = json(dir.path(), "src/Gate/init.meta.json");
    let rojo_id = meta["attributes"]["Rojo_Id"].as_str().unwrap().to_string();
    assert_eq!(meta["attributes"], json!({ "Open": true, "Rojo_Id": rojo_id }));
    let keys = json(dir.path(), "src/Keys.model.json");
    let named = json!({ "Rojo_Target_Value": rojo_id });
    assert_eq!((&keys["children"][0]["attributes"], &keys["children"][1]["attributes"]), (&named, &named));
    // The files now resolve them as Studio has them.
    let refs = tree.use_files_refs(&[key.clone(), spare.clone()], &[]);
    let refs: Vec<_> = refs.into_iter().map(|r| (r.id, r.property, r.target)).collect();
    assert_eq!(refs.len(), 2, "{refs:?}");
    assert!(refs.contains(&(key.clone(), "Value".into(), Some(gate.clone()))), "{refs:?}");
    assert!(refs.contains(&(spare.clone(), "Value".into(), Some(gate))), "{refs:?}");

    // An instance's own id is named as it is, and a reference set to nil takes its attribute away.
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Refs { id: key, refs: vec![("Value".into(), RefTarget::Nil)] },
            Change::Refs { id: spare, refs: vec![("Value".into(), RefTarget::Synced(frame))] },
            Change::Refs { id: door, refs: vec![("PrimaryPart".into(), RefTarget::Nil)] },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let keys = json(dir.path(), "src/Keys.model.json");
    assert_eq!(keys["children"][0].get("attributes"), None);
    assert_eq!(keys["children"][1]["attributes"], json!({ "Rojo_Target_Value": "door-frame" }));
    assert_eq!(json(dir.path(), "src/Door.model.json").get("attributes"), None);
}

#[test]
fn reserved_names_and_moves_into_oneself_are_refused_with_a_reason() {
    let (dir, mut tree) = open_fixture("place");
    let module = |t: &Tree| id(t, "ReplicatedStorage/Shared/Module");
    let done = write_back(dir.path(), &mut tree, |t| {
        let mut changes: Vec<Change> = ["CONIN$", "CONOUT$", "COM¹", "lpt³"]
            .map(|name| Change::Name { id: id(t, UTIL), name: name.into() })
            .into();
        let shell = model(InstanceBuilder::new("ModuleScript").with_name("Module"));
        let inside = id(t, "ReplicatedStorage/Shared/Module/Child");
        changes.push(Change::Moved { id: module(t), parent: module(t), model: shell.clone() });
        changes.push(Change::Moved { id: module(t), parent: inside, model: shell });
        changes.push(Change::Removed { id: t.root_id().to_string() });
        changes
    });
    assert!(done.files.is_empty(), "{:?}", done.files);
    let lines: Vec<String> =
        done.skipped.iter().chain(&done.declared).map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(lines.len(), 7, "{lines:?}");
    assert!(lines[..4].iter().all(|line| line.ends_with("cannot be a file name")), "{lines:?}");
    let into = "ReplicatedStorage/Shared/Module: it cannot move into itself or anything inside it".to_string();
    assert_eq!(lines[4..6], [into.clone(), into], "not the OS's error, nor a deleted folder");
    assert!(lines[6].starts_with("MyGame: it is declared in default.project.json"), "{lines:?}");
    assert!(dir.path().join("src/shared/Module/Child.luau").is_file());
}

#[test]
fn roblox_ts_output_is_never_written() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel",
        "ReplicatedStorage": {"TS": {"$path": "out/shared"}}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    let tsconfig = r#"{"compilerOptions": {"outDir": "out", "rootDir": "src"}}"#;
    std::fs::write(dir.path().join("tsconfig.json"), tsconfig).unwrap();
    std::fs::write(dir.path().join("package.json"), r#"{"devDependencies": {"roblox-ts": "^3.0.0"}}"#).unwrap();
    std::fs::create_dir_all(dir.path().join("out/shared")).unwrap();
    std::fs::write(dir.path().join("out/shared/util.luau"), "return nil\n").unwrap();
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        let util = id(t, "ReplicatedStorage/TS/util");
        vec![
            Change::Source { id: util.clone(), source: "return 1".into() },
            Change::Removed { id: util },
            added(id(t, "ReplicatedStorage/TS"), model(InstanceBuilder::new("ModuleScript").with_name("Old"))),
        ]
    });
    assert_eq!(text(dir.path(), "out/shared/util.luau"), "return nil\n");
    assert!(done.files.is_empty() && done.skipped.is_empty(), "{:?}", done.skipped);
    // Refused with every edit there, so the host tells an agent each time: named as the folder.
    let lines: Vec<String> = done.declared.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(done.studio_only, [0, 1, 2]);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().all(|line| line.starts_with("out: roblox-ts compiles this folder")), "{lines:?}");
}

#[test]
fn unsynced_refs_and_instances_leaving_sync_are_reported_as_not_written() {
    let (dir, mut tree) = open_fixture("place");
    let done = write_back(dir.path(), &mut tree, |t| {
        let refs = json!({ "kind": "refs", "id": id(t, UTIL), "refs": [{ "name": "Value", "unsynced": true }] });
        let left = json!({ "kind": "left", "id": id(t, "ReplicatedStorage/Shared/Module") });
        vec![Change::from_json(&refs).unwrap(), Change::from_json(&left).unwrap()]
    });
    assert!(done.files.is_empty() && done.patch.is_none());
    assert_eq!(done.studio_only, [0, 1]);
    let skipped: Vec<String> = done.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    assert!(skipped[0].starts_with(&format!("{UTIL}: Value points at an instance that is not synced")), "{skipped:?}");
    assert!(skipped[1].contains("stays in Studio only, as in Rojo, and its files stay"), "{skipped:?}");
    assert!(dir.path().join("src/shared/Module").is_dir());
}

/// The children of the instance at `path` as (name, id), in order.
fn children(tree: &Tree, path: &str) -> Vec<(String, String)> {
    let mut node = tree.hydrate();
    for name in path.split('/') {
        node = node["children"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
    }
    let list = node["children"].as_array().unwrap();
    list.iter().map(|c| (c["name"].as_str().unwrap().to_string(), c["id"].as_str().unwrap().to_string())).collect()
}

#[test]
fn pasting_same_named_siblings_assigns_each_its_own_id_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name":"Game","tree":{"$className":"DataModel","Workspace":{"$path":"src"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let map = json!({"className":"Model","children":[{"name":"Block","className":"Folder"}]});
    std::fs::write(dir.path().join("src/Map.model.json"), map.to_string()).unwrap();
    let mut tree = open(dir.path());
    let parent = id(&tree, "Workspace/Map");
    let block = model(InstanceBuilder::new("Folder").with_name("Block"));
    let done = write_back(dir.path(), &mut tree, |_| vec![added(parent.clone(), block.clone()), added(parent, block)]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let now = children(&tree, "Workspace/Map");
    assert_eq!(now.len(), 3);
    assert_eq!(done.adopted, [(0, vec![Some(now[1].1.clone())]), (1, vec![Some(now[2].1.clone())])]);
}

#[test]
fn renaming_or_removing_one_of_same_named_siblings_renumbers_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "StarterGui": {"$path": "gui"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir(dir.path().join("gui")).unwrap();
    let label = |text: &str| json!({ "name": "Label", "className": "TextLabel", "properties": { "Text": text } });
    let shop = json!({ "className": "ScreenGui", "children": [label("a"), label("b"), label("c")] });
    std::fs::write(dir.path().join("gui/Shop.model.json"), shop.to_string()).unwrap();
    let mut tree = open(dir.path());
    let ids: Vec<String> = children(&tree, "StarterGui/Shop").into_iter().map(|(_, id)| id).collect();
    let [a, b, c] = <[String; 3]>::try_from(ids).unwrap();

    // Renaming the first: the other two move down a place, and Studio hears their new ids.
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Name { id: a.clone(), name: "Title".into() }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let now = children(&tree, "StarterGui/Shop");
    assert_eq!(now.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Title", "Label", "Label"]);
    assert_eq!((now[1].1.as_str(), now[2].1.as_str()), (a.as_str(), b.as_str()), "ids count same-named siblings");
    let mut remap = done.remap.clone();
    remap.sort();
    let mut expected = vec![(a.clone(), now[0].1.clone()), (b.clone(), a.clone()), (c, b.clone())];
    expected.sort();
    assert_eq!(remap, expected);
    assert_eq!(json(dir.path(), "gui/Shop.model.json")["children"][1]["properties"]["Text"], "b");

    // Removing the label now named `a`: the last one takes its id.
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Removed { id: a.clone() }]);
    assert_eq!(done.remap, vec![(b, a)]);
    assert_eq!(json(dir.path(), "gui/Shop.model.json")["children"][1]["properties"]["Text"], "c");
}

#[test]
fn keeping_studios_migrated_model_defaults_preserves_the_file_and_real_edits_still_write() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let project = r#"{"name":"MyGame","tree":{"$className":"DataModel","ServerStorage":{"$path":"assets"}}}"#;
    std::fs::write(dir.join("default.project.json"), project).unwrap();
    std::fs::create_dir(dir.join("assets")).unwrap();
    let part =
        |token| InstanceBuilder::new("Part").with_name("Body").with_property("FormFactor", Enum::from_u32(token));
    let stroke = |position, mode| {
        InstanceBuilder::new("UIStroke")
            .with_name("Outline")
            .with_property("BorderStrokePosition", Enum::from_u32(position))
            .with_property("StrokeSizingMode", Enum::from_u32(mode))
    };
    let bytes = model(
        InstanceBuilder::new("Folder").with_name("Display").with_child(part(0)).with_child(stroke(u32::MAX, u32::MAX)),
    );
    let path = dir.join("assets/Display.rbxm");
    std::fs::write(&path, &bytes).unwrap();
    let mut tree = open(dir);
    let hydrate = tree.hydrate();
    let children = &hydrate["children"][0]["children"][0]["children"];
    let body = &children[0];
    let outline = &children[1];
    let hash = hangar_sync::source_hash;
    assert_eq!(
        tree.difference(outline["id"].as_str().unwrap(), "StrokeSizingMode", Some("e1")).as_deref(),
        Some("StrokeSizingMode (file -1, Studio 1)")
    );
    assert_eq!(body["also"], json!({ "FormFactor": hash("pFormFactor=e1") }));
    assert_eq!(
        outline["also"],
        json!({
            "BorderStrokePosition": hash("pBorderStrokePosition=e0"),
            "StrokeSizingMode": hash("pStrokeSizingMode=e0")
        })
    );
    let change = |node: &Value, instance| Change::Properties {
        id: node["id"].as_str().unwrap().into(),
        model: Some(model(instance)),
    };
    let copy = stroke(0, 0).with_property("SerializedOverrides", Variant::BinaryString(Vec::new().into()));
    let done = write_back(dir, &mut tree, |_| vec![change(body, part(1)), change(outline, copy)]);
    assert!(done.skipped.is_empty() && done.files.is_empty() && done.patch.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(journal_entries(dir).is_empty());

    let done = write_back(dir, &mut tree, |_| vec![change(body, part(2)), change(outline, stroke(0, 1))]);
    assert!(done.skipped.is_empty() && done.patch.is_some());
    let written = rbx_binary::from_reader(std::fs::File::open(path).unwrap()).unwrap();
    let token = |name: &str, key: &str| {
        let instance = written.descendants().find(|i| i.name == name).unwrap();
        let Variant::Enum(e) = &instance.properties[&key.into()] else { panic!("expected an enum") };
        e.to_u32()
    };
    assert_eq!(token("Body", "FormFactor"), 2);
    assert_eq!(token("Outline", "StrokeSizingMode"), 1);
    assert_eq!(token("Outline", "BorderStrokePosition"), u32::MAX);
}

#[test]
fn a_binary_model_is_rewritten_as_it_was_and_keeps_refs_between_its_instances() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "ServerStorage": {"$path": "assets"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    let pivot = CFrame::new(Vector3::new(0.0, 5.0, 0.0), Matrix3::identity());
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let car = InstanceBuilder::new("Model").with_name("Car");
    let car = dom.insert(root, car.with_property("WorldPivotData", Variant::OptionalCFrame(Some(pivot))));
    let body = dom.insert(car, InstanceBuilder::new("Folder").with_name("Body"));
    let a = dom.insert(body, InstanceBuilder::new("Part").with_name("A"));
    dom.insert(body, InstanceBuilder::new("Part").with_name("B"));
    dom.insert(car, InstanceBuilder::new("WeldConstraint").with_name("Weld").with_property("Part0", a));
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[car]).unwrap();
    std::fs::write(dir.path().join("assets/Car.rbxm"), bytes).unwrap();
    let mut tree = open(dir.path());
    let at = |path: &str| id(&tree, &format!("ServerStorage/Car{path}"));
    let (car_id, weld, part_a, part_b) = (at(""), at("/Weld"), at("/Body/A"), at("/Body/B"));
    let anchored = model(InstanceBuilder::new("Part").with_name("B").with_property("Anchored", true));
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            // The weld's Part1 now points at B, and A moves out of Body: the weld keeps it.
            Change::Refs { id: weld, refs: vec![("Part1".into(), RefTarget::Synced(part_b.clone()))] },
            Change::Moved { id: part_a.clone(), parent: car_id, model: Vec::new() },
            Change::Properties { id: part_b, model: Some(anchored) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert!(done.remap.iter().any(|(old, _)| *old == part_a), "{:?}", done.remap);
    let written = rbx_binary::from_reader(std::fs::File::open(dir.path().join("assets/Car.rbxm")).unwrap()).unwrap();
    let find = |name: &str| written.descendants().find(|i| i.name == name).unwrap();
    let (car, a, b, weld) = (find("Car"), find("A"), find("B"), find("Weld"));
    // As the file had it, with nothing Hangar adds for Studio.
    assert_eq!(car.properties.get(&"WorldPivotData".into()), Some(&Variant::OptionalCFrame(Some(pivot))));
    let stamped = |i: &rbx_dom_weak::Instance| match i.properties.get(&"Attributes".into()) {
        Some(Variant::Attributes(attributes)) => attributes.get(PIVOT_ATTRIBUTE).is_some(),
        _ => false,
    };
    assert!(!stamped(car), "no saved pivot is stamped into the file");
    assert_eq!(a.parent(), car.referent());
    assert_eq!(weld.properties.get(&"Part0".into()), Some(&Variant::Ref(a.referent())));
    assert_eq!(weld.properties.get(&"Part1".into()), Some(&Variant::Ref(b.referent())));
    assert_eq!(b.properties.get(&"Anchored".into()), Some(&Variant::Bool(true)));
}

#[test]
fn a_binary_model_keeps_an_asset_content_map_through_a_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "ServerStorage": {"$path": "assets"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    let mut voxels = AssetContentMap::new();
    voxels.insert("chunk".into(), BinaryString::from(vec![0u8, 1, 2, 255]));
    voxels.set_bundle_asset_id(Some(123456));
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let island = dom.insert(root, InstanceBuilder::new("Model").with_name("Island"));
    let terrain = InstanceBuilder::new("Terrain").with_name("Terrain");
    dom.insert(island, terrain.with_property("VoxelGridAssetContentMap", voxels.clone()));
    dom.insert(island, InstanceBuilder::new("Part").with_name("Rock"));
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[island]).unwrap();
    std::fs::write(dir.path().join("assets/Island.rbxm"), bytes).unwrap();
    let mut tree = open(dir.path());
    // Read: the build carries the map as the file holds it.
    let built = read(&tree.build(Format::Rbxl).unwrap());
    let kept = |dom: &WeakDom| {
        let terrain = dom.descendants().find(|i| i.class == "Terrain").unwrap();
        terrain.properties.get(&"VoxelGridAssetContentMap".into()).cloned()
    };
    assert_eq!(kept(&built), Some(Variant::AssetContentMap(voxels.clone())));
    // Write: an edit elsewhere in the model rewrites it with the map untouched.
    let rock = id(&tree, "ServerStorage/Island/Rock");
    let anchored = model(InstanceBuilder::new("Part").with_name("Rock").with_property("Anchored", true));
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Properties { id: rock, model: Some(anchored) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let written = read(&std::fs::read(dir.path().join("assets/Island.rbxm")).unwrap());
    assert_eq!(kept(&written), Some(Variant::AssetContentMap(voxels)));
}

#[test]
fn a_new_instance_is_written_whole_or_not_at_all() {
    let (dir, mut tree) = open_fixture("place");
    let shared = id(&tree, "ReplicatedStorage/Shared");
    let tree_model = || InstanceBuilder::new("Model").with_name("Tree");
    let trees = InstanceBuilder::new("Folder").with_name("Trees").with_child(tree_model()).with_child(tree_model());
    // One child's name cannot be a file: nothing of the folder is written.
    let half = InstanceBuilder::new("Folder")
        .with_name("Half")
        .with_child(InstanceBuilder::new("ModuleScript").with_name("Fine"))
        .with_child(InstanceBuilder::new("ModuleScript").with_name("Bad:Name"));
    // A copy (Ctrl+D) named as its original.
    let copy = InstanceBuilder::new("ModuleScript").with_name("Util");
    let changes =
        vec![added(shared.clone(), model(trees)), added(shared.clone(), model(half)), added(shared, model(copy))];
    let done = write_back(dir.path(), &mut tree, |_| changes);
    // Children that would share a file keep their folder in one model file, as Rojo's syncback does.
    let trees = json(dir.path(), "src/shared/Trees.model.json");
    assert_eq!((&trees["className"], trees["children"].as_array().unwrap().len()), (&json!("Folder"), 2));
    assert!(!dir.path().join("src/shared/Half").exists(), "nothing of a failed addition is written");
    let skipped: Vec<&str> = done.skipped.iter().map(|s| s.instance.as_str()).collect();
    assert_eq!(skipped, ["ReplicatedStorage/Shared/Half", "ReplicatedStorage/Shared/Util"]);
    assert!(done.skipped[1].reason.contains("rename one to write it"), "{:?}", done.skipped);
    assert_eq!(done.adopted.len(), 1);
}

#[test]
fn a_failed_addition_frees_the_files_it_would_have_taken() {
    let (dir, mut tree) = open_fixture("place");
    let shared = id(&tree, "ReplicatedStorage/Shared");
    let half = |bad: bool| {
        let folder = InstanceBuilder::new("Folder")
            .with_name("Half")
            .with_child(InstanceBuilder::new("ModuleScript").with_name("Fine"));
        match bad {
            true => folder.with_child(InstanceBuilder::new("ModuleScript").with_name("Bad:Name")),
            false => folder,
        }
    };
    let changes = vec![added(shared.clone(), model(half(true))), added(shared, model(half(false)))];
    let done = write_back(dir.path(), &mut tree, |_| changes);
    assert_eq!(done.skipped.len(), 1, "{:?}", done.skipped);
    assert!(dir.path().join("src/shared/Half/Fine.luau").is_file());
}

#[test]
fn a_new_container_of_scripts_becomes_a_directory_its_scripts_are_files_in() {
    let (dir, mut tree) = open_fixture("place");
    let shared = id(&tree, "ReplicatedStorage/Shared");
    let sword = InstanceBuilder::new("Tool")
        .with_name("Sword")
        .with_child(InstanceBuilder::new("Script").with_name("Swing").with_property("Source", "print('swing')"))
        .with_child(InstanceBuilder::new("Part").with_name("Handle"));
    // Grouped in Studio (Ctrl+G): what moves into it moves on its own once it has an id.
    let group = model(InstanceBuilder::new("Model").with_name("Group"));
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![added(shared.clone(), model(sword)), Change::Added { parent: shared, model: group, holds: true }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(json(dir.path(), "src/shared/Sword/init.meta.json"), json!({ "className": "Tool" }));
    assert_eq!(text(dir.path(), "src/shared/Sword/Swing.server.luau"), "print('swing')");
    assert!(dir.path().join("src/shared/Sword/Handle.model.json").is_file());
    assert_eq!(json(dir.path(), "src/shared/Group/init.meta.json"), json!({ "className": "Model" }));
    let ids = |path: &str| Some(id(&tree, &format!("ReplicatedStorage/Shared/{path}")));
    assert_eq!(done.adopted[0], (0, vec![ids("Sword"), ids("Sword/Swing"), ids("Sword/Handle")]));
}

#[test]
fn a_rename_that_would_read_back_as_another_class_is_not_written() {
    let (dir, mut tree) = open_fixture("place");
    let util = id(&tree, UTIL);
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Name { id: util, name: "Main.server".into() }]);
    assert!(done.files.is_empty(), "{:?}", done.files);
    assert!(done.skipped[0].reason.contains("would not read back"), "{:?}", done.skipped);
}

#[test]
fn a_service_folder_meta_file_names_its_class() {
    let (dir, mut tree) = open_fixture("place");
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
    let done = write_back(dir.path(), &mut tree, |t| vec![added(id(t, "StarterGui"), model(gui))]);
    let skipped: Vec<String> = done.skipped.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(
        skipped,
        [
            "StarterGui/ShopGui: the folder src/gui does not exist; create it (default.project.json maps StarterGui there)"
        ]
    );
}

#[test]
fn a_service_without_its_values_says_where_its_properties_go() {
    let (dir, mut tree) = open_fixture("place");
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Properties { id: id(t, "ReplicatedStorage"), model: None },
            Change::Properties { id: id(t, "ServerScriptService"), model: None },
        ]
    });
    let lines = |list: &[hangar_sync::Skipped]| list.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    let skipped: Vec<String> = lines(&done.skipped);
    assert_eq!(
        skipped,
        ["ServerScriptService: Studio did not send this service's properties (Hangar bridge 25 sends those it can); \
             set them in src/server/init.meta.json"]
    );
    // A project file's refusal comes back with every edit there, so the host shows it once a session.
    let declared: Vec<String> = lines(&done.declared);
    assert_eq!(declared, ["ReplicatedStorage: it is declared in default.project.json; change it there"]);
}

/// A service's own properties as the bridge sends them (bridge 25).
fn service(id: String, values: Value) -> Change {
    Change::ServiceProperties { id, properties: values.as_object().unwrap().clone() }
}

/// A project of `tree` (the DataModel's children, as JSON text) and `extra` top-level keys, with
/// `src/lighting` made.
fn services_project(tree: &str, extra: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let project = format!(
        "{{\n  \"name\": \"MyGame\",{extra}\n  \"tree\": {{\n    \"$className\": \"DataModel\",{tree}\n  }}\n}}\n"
    );
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir_all(dir.path().join("src/lighting")).unwrap();
    dir
}

#[test]
fn a_services_own_properties_go_to_its_folders_meta_file_or_its_project_node() {
    let tree = r#"
    "Lighting": { "$path": "src/lighting" },
    // Studio's gravity is written beside this comment.
    "Workspace": { "$properties": { "Gravity": 100, "FallenPartsDestroyHeight": -50 } }"#;
    let dir = services_project(tree, "");
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            service(id(t, "Lighting"), json!({ "Ambient": [0.5, 0.25, 0], "Brightness": 3 })),
            service(id(t, "Workspace"), json!({ "Gravity": 150 })),
        ]
    });
    assert!(done.skipped.is_empty() && done.declared.is_empty(), "{:?} {:?}", done.skipped, done.declared);
    assert!(done.unwritten.is_empty());
    // A $path folder's meta file names the class, or Rojo would read a Folder.
    assert_eq!(
        json(dir.path(), "src/lighting/init.meta.json"),
        json!({ "className": "Lighting", "properties": { "Ambient": [0.5, 0.25, 0], "Brightness": 3 } })
    );
    let project = text(dir.path(), "default.project.json");
    assert!(project.contains("// Studio's gravity is written beside this comment."), "{project}");
    assert!(project.contains(r#""$properties": { "Gravity": 150, "FallenPartsDestroyHeight": -50 }"#), "{project}");
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    assert!(done.patch.is_some(), "the tree took the new values");

    // Back at its default, the key goes.
    let done = write_back(dir.path(), &mut tree, |t| vec![service(id(t, "Workspace"), json!({ "Gravity": 196.2 }))]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let project = text(dir.path(), "default.project.json");
    assert!(project.contains(r#""$properties": { "FallenPartsDestroyHeight": -50 }"#), "{project}");
}

#[test]
fn a_services_properties_the_syncback_rules_leave_to_studio_stay_there() {
    let rules = r#"
  "syncbackRules": { "ignoreProperties": { "Lighting": ["Brightness"] } },"#;
    let dir = services_project(r#""Lighting": { "$properties": { "Ambient": [0, 0, 0] } }"#, rules);
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![service(id(t, "Lighting"), json!({ "Ambient": [1, 0, 0], "Brightness": 3, "ClockTime": "noon" }))]
    });
    let reasons: Vec<String> =
        done.skipped.iter().chain(&done.declared).map(|s| format!("{}: {}", s.instance, s.reason)).collect();
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert!(reasons.iter().any(|r| r.starts_with("Lighting: Lighting.ClockTime expects")), "{reasons:?}");
    assert!(reasons.contains(&"Lighting: the project's ignoreProperties leaves Brightness to Studio".into()));
    assert_eq!(done.unwritten, [0], "the change was not written whole");
    let project = text(dir.path(), "default.project.json");
    assert!(project.contains(r#""$properties": { "Ambient": [1, 0, 0] }"#), "the rest is written: {project}");
}

/// A project mapping ServerScriptService to `src`, with `files` (path, content) in it.
fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "ServerScriptService": {"$path": "src"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    for (path, content) in files {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    dir
}

#[test]
fn moving_same_named_instances_into_one_folder_never_overwrites_one() {
    let dir = project(&[
        ("A/Script.server.luau", "print('a')"),
        ("B/Script.server.luau", "print('b')"),
        ("C/Keep.luau", "return 1"),
    ]);
    let mut tree = open(dir.path());
    let at = |path: &str| id(&tree, &format!("ServerScriptService/{path}"));
    let (a, b, c) = (at("A/Script"), at("B/Script"), at("C"));
    let script = model(InstanceBuilder::new("Script").with_name("Script"));
    // Both dragged into C, and a new Script added there in the same batch.
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Moved { id: a, parent: c.clone(), model: script.clone() },
            Change::Moved { id: b, parent: c.clone(), model: script.clone() },
            added(c, model(InstanceBuilder::new("Script").with_name("Script").with_property("Source", "print('c')"))),
        ]
    });
    assert_eq!(text(dir.path(), "src/C/Script.server.luau"), "print('a')");
    assert_eq!(text(dir.path(), "src/B/Script.server.luau"), "print('b')", "the second move is refused");
    assert_eq!(done.unwritten, [1, 2], "{:?}", done.skipped);
    assert!(done.studio_only.is_empty(), "a duplicate name can be fixed");
    assert!(done.skipped.iter().all(|s| s.reason.contains("already exists")), "{:?}", done.skipped);
}

#[test]
fn an_xml_model_keeps_properties_newer_than_the_reflection_database() {
    let crate_xml = r#"<roblox version="4">
  <Item class="Model" referent="RBX0">
    <Properties>
      <string name="Name">Crate</string>
      <string name="FutureProperty">keep me</string>
    </Properties>
    <Item class="Part" referent="RBX1">
      <Properties>
        <string name="Name">Lid</string>
        <bool name="Anchored">false</bool>
      </Properties>
    </Item>
  </Item>
</roblox>"#;
    let dir = project(&[("Crate.rbxmx", crate_xml)]);
    let mut tree = open(dir.path());
    let lid = id(&tree, "ServerScriptService/Crate/Lid");
    let anchored = model(InstanceBuilder::new("Part").with_name("Lid").with_property("Anchored", true));
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Properties { id: lid, model: Some(anchored) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let written = text(dir.path(), "src/Crate.rbxmx");
    assert!(written.contains("FutureProperty") && written.contains("keep me"), "{written}");
}

#[test]
fn an_xml_model_a_project_sets_properties_of_keeps_its_own_values() {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "Workspace": {
        "Crate": {"$path": "Crate.rbxmx", "$properties": {"FutureProperty": {"String": "project"}}}}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    let crate_xml = r#"<roblox version="4">
  <Item class="Model" referent="RBX0">
    <Properties>
      <string name="Name">Crate</string>
      <string name="FutureProperty">file</string>
    </Properties>
    <Item class="Part" referent="RBX1">
      <Properties>
        <string name="Name">Lid</string>
        <bool name="Anchored">false</bool>
      </Properties>
    </Item>
  </Item>
</roblox>"#;
    std::fs::write(dir.path().join("Crate.rbxmx"), crate_xml).unwrap();
    let mut tree = open(dir.path());
    let lid = id(&tree, "Workspace/Crate/Lid");
    let anchored = model(InstanceBuilder::new("Part").with_name("Lid").with_property("Anchored", true));
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Properties { id: lid, model: Some(anchored) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let written = text(dir.path(), "Crate.rbxmx");
    assert!(written.contains(">file<") && !written.contains(">project<"), "{written}");
}

#[test]
fn a_property_the_files_set_by_another_name_is_written_back_as_it_reads() {
    // `Enabled` is saved as `Disabled`, a GuiObject's `Transparency` as `BackgroundTransparency`.
    let frame = json!({ "className": "Frame", "properties": { "Transparency": 0.5 } });
    let dir = project(&[
        ("Main.server.luau", "print('main')"),
        ("Main.meta.json", r#"{ "properties": { "Enabled": false } }"#),
        ("Panel.model.json", &frame.to_string()),
    ]);
    let mut tree = open(dir.path());
    let (main, panel) = (id(&tree, "ServerScriptService/Main"), id(&tree, "ServerScriptService/Panel"));
    let enabled = model(InstanceBuilder::new("Script").with_name("Main").with_property("Disabled", false));
    let clear = model(InstanceBuilder::new("Frame").with_name("Panel").with_property("BackgroundTransparency", 1.0f32));
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Properties { id: main.clone(), model: Some(enabled) },
            Change::Properties { id: panel.clone(), model: Some(clear) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    // What the files read back as is what Studio has.
    let reread = open(dir.path());
    assert!(matches!(property(&reread, &main, "Disabled"), None | Some(Variant::Bool(false))));
    assert!(!dir.path().join("src/Main.meta.json").exists(), "nothing is left in it");
    assert_eq!(property(&reread, &panel, "BackgroundTransparency"), Some(Variant::Float32(1.0)));
}

#[test]
fn an_attribute_removed_in_studio_stays_removed_where_the_files_keep_attributes_as_a_property() {
    // Argon writes attributes inside "properties", in meta and model files alike.
    let kept = r#"{ "Attributes": { "Open": true, "Speed": 5 } }"#;
    let dir = project(&[
        ("Door.server.luau", "print('door')"),
        ("Door.meta.json", &format!(r#"{{ "properties": {kept}, "attributes": {{ "Rojo_Id": "door" }} }}"#)),
        ("Gate.model.json", &format!(r#"{{ "className": "Part", "properties": {kept} }}"#)),
    ]);
    let mut tree = open(dir.path());
    let (door, gate) = (id(&tree, "ServerScriptService/Door"), id(&tree, "ServerScriptService/Gate"));
    let open_only = || attributes(&[("Open", Variant::Bool(true))]);
    let door_copy = model(InstanceBuilder::new("Script").with_name("Door").with_property("Attributes", open_only()));
    let gate_copy = model(InstanceBuilder::new("Part").with_name("Gate").with_property("Attributes", open_only()));
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Properties { id: door.clone(), model: Some(door_copy) },
            Change::Properties { id: gate.clone(), model: Some(gate_copy) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let reread = open(dir.path());
    let names = |id: &str| -> Vec<String> {
        match property(&reread, id, "Attributes") {
            Some(Variant::Attributes(a)) => a.iter().map(|(k, _)| k.clone()).filter(|k| k != ID_ATTRIBUTE).collect(),
            other => panic!("attributes: {other:?}"),
        }
    };
    assert_eq!(names(&door), ["Open", "Rojo_Id"], "a reference attribute stays");
    assert_eq!(names(&gate), ["Open"]);
}

/// A property of the instance `id` as the files give it to Studio.
fn property(tree: &Tree, id: &str, key: &str) -> Option<Variant> {
    let [added] = &tree.subtree(id)[..] else { panic!("one subtree") };
    let hangar_sync::Addition::Model(bytes) = &added.addition else { panic!("a model") };
    let dom = common::read(bytes);
    let instance = dom.get_by_ref(dom.root().children()[0]).unwrap();
    instance.properties.get(&key.into()).cloned()
}

#[test]
fn a_meta_file_a_batch_writes_follows_its_script_renamed_or_moved_in_that_batch() {
    let dir = project(&[
        ("Input.luau", "return 1"),
        ("A/Tool.luau", "return 2"),
        ("B/Keep.luau", "return 3"),
        ("Util.luau", "return 4"),
        ("Util.meta.json", r#"{ "attributes": { "Version": 3 } }"#),
        ("Door.luau", "return 5"),
    ]);
    let mut tree = open(dir.path());
    let at = |path: &str| id(&tree, &format!("ServerScriptService/{path}"));
    let (input, tool, b, util, door) = (at("Input"), at("A/Tool"), at("B"), at("Util"), at("Door"));
    let speed = |name: &str| {
        let attributes = attributes(&[("Speed", Variant::Float64(5.0))]);
        model(InstanceBuilder::new("ModuleScript").with_name(name).with_property("Attributes", attributes))
    };
    let plain =
        model(InstanceBuilder::new("ModuleScript").with_name("Tools").with_property("Attributes", Attributes::new()));
    // As the bridge sends them: moves first, then each instance's name, then its properties.
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Moved { id: tool.clone(), parent: b, model: speed("Tool") },
            Change::Name { id: input.clone(), name: "Controls".into() },
            Change::Properties { id: input, model: Some(speed("Controls")) },
            Change::Properties { id: tool, model: Some(speed("Tool")) },
            // Its only attribute removed: the meta file goes, and the rename does not fail on it.
            Change::Name { id: util.clone(), name: "Tools".into() },
            Change::Properties { id: util, model: Some(plain) },
            // A child turns the script into a directory: the meta file becomes its init.meta.json.
            added(door.clone(), model(InstanceBuilder::new("ModuleScript").with_name("Hinge"))),
            Change::Properties { id: door, model: Some(speed("Door")) },
        ]
    });
    assert!(done.skipped.is_empty() && done.unwritten.is_empty(), "{:?}", done.skipped);
    let speed = json!({ "attributes": { "Speed": 5 } });
    assert_eq!(json(dir.path(), "src/Controls.meta.json"), speed);
    assert_eq!(json(dir.path(), "src/B/Tool.meta.json"), speed);
    assert_eq!(json(dir.path(), "src/Door/init.meta.json"), speed);
    assert!(dir.path().join("src/Tools.luau").is_file());
    let left = ["Input.meta.json", "A/Tool.meta.json", "Util.meta.json", "Tools.meta.json", "Door.meta.json"];
    for gone in left.map(|file| format!("src/{file}")) {
        assert!(!dir.path().join(&gone).exists(), "{gone}");
    }
}

/// Only a case-sensitive disk holds both `Util.luau` and `util.luau`.
#[cfg(target_os = "linux")]
#[test]
fn a_rename_in_case_alone_never_overwrites_a_sibling_on_a_case_sensitive_disk() {
    let dir = project(&[("Util.luau", "return 'Util'"), ("util.luau", "return 'util'")]);
    let mut tree = open(dir.path());
    let util = id(&tree, "ServerScriptService/Util");
    let done = write_back(dir.path(), &mut tree, |_| vec![Change::Name { id: util, name: "util".into() }]);
    assert_eq!(text(dir.path(), "src/util.luau"), "return 'util'");
    assert_eq!(text(dir.path(), "src/Util.luau"), "return 'Util'");
    assert_eq!(done.unwritten, [0]);
    assert!(done.skipped[0].reason.contains("already exists"), "{:?}", done.skipped);
}

#[test]
fn a_text_file_holds_studios_value_as_it_is() {
    // A .txt StringValue's Value is the file's text, line endings and all.
    let dir = project(&[("Notes.txt", "one\r\ntwo")]);
    let mut tree = open(dir.path());
    let notes = id(&tree, "ServerScriptService/Notes");
    let value = model(InstanceBuilder::new("StringValue").with_name("Notes").with_property("Value", "one\ntwo\nthree"));
    let done =
        write_back(dir.path(), &mut tree, |_| vec![Change::Properties { id: notes.clone(), model: Some(value) }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/Notes.txt"), "one\ntwo\nthree");
    assert_eq!(property(&open(dir.path()), &notes, "Value"), Some(Variant::String("one\ntwo\nthree".into())));
}

#[test]
fn an_instance_moved_inside_a_model_file_keeps_the_edits_of_its_batch() {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let car = dom.insert(root, InstanceBuilder::new("Model").with_name("Car"));
    let body = dom.insert(car, InstanceBuilder::new("Folder").with_name("Body"));
    dom.insert(body, InstanceBuilder::new("Part").with_name("Door").with_child(InstanceBuilder::new("Decal")));
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[car]).unwrap();
    let door = json!({ "name": "Door", "className": "Part", "children": [{ "name": "Decal", "className": "Decal" }] });
    let van =
        json!({ "className": "Model", "children": [{ "name": "Body", "className": "Folder", "children": [door] }] });
    let dir = project(&[("Van.model.json", &van.to_string())]);
    std::fs::write(dir.path().join("src/Car.rbxm"), bytes).unwrap();
    let mut tree = open(dir.path());
    let mut changes = Vec::new();
    for vehicle in ["Car", "Van"] {
        let at = |path: &str| id(&tree, &format!("ServerScriptService/{vehicle}{path}"));
        let (top, door, decal) = (at(""), at("/Body/Door"), at("/Body/Door/Decal"));
        let anchored = model(InstanceBuilder::new("Part").with_name("Door").with_property("Anchored", true));
        let shiny = model(InstanceBuilder::new("Decal").with_name("Decal").with_property("Transparency", 0.5f32));
        // As the bridge sends them: the move first, then each instance's edits by the ids it had.
        changes.extend([
            Change::Moved { id: door.clone(), parent: top, model: Vec::new() },
            Change::Name { id: door.clone(), name: "Hatch".into() },
            Change::Properties { id: door, model: Some(anchored) },
            Change::Properties { id: decal, model: Some(shiny) },
        ]);
    }
    let done = write_back(dir.path(), &mut tree, |_| changes);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let written = common::read(&std::fs::read(dir.path().join("src/Car.rbxm")).unwrap());
    let hatch = written.descendants().find(|i| i.name == "Hatch").expect("renamed");
    assert_eq!(hatch.properties.get(&"Anchored".into()), Some(&Variant::Bool(true)));
    let decal = written.get_by_ref(hatch.children()[0]).unwrap();
    assert_eq!(decal.properties.get(&"Transparency".into()), Some(&Variant::Float32(0.5)));
    let van = json(dir.path(), "src/Van.model.json");
    let hatch = &van["children"][1];
    assert_eq!((&hatch["name"], &hatch["properties"]), (&json!("Hatch"), &json!({ "Anchored": true })));
    assert_eq!(hatch["children"][0]["properties"], json!({ "Transparency": 0.5 }));
}

#[test]
fn an_instance_moved_and_renamed_in_one_batch_gets_its_new_id() {
    let dir = project(&[("A/Tool.luau", "return 1"), ("B/Keep.luau", "return 2")]);
    let mut tree = open(dir.path());
    let (tool, b) = (id(&tree, "ServerScriptService/A/Tool"), id(&tree, "ServerScriptService/B"));
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            Change::Moved { id: tool.clone(), parent: b, model: Vec::new() },
            Change::Name { id: tool.clone(), name: "Hammer".into() },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/B/Hammer.luau"), "return 1");
    assert_eq!(done.remap, [(tool, id(&tree, "ServerScriptService/B/Hammer"))]);
}

#[test]
fn an_instance_written_new_where_it_moved_takes_the_rest_of_its_batch_from_studio() {
    let dir = project(&[("Util.luau", "return 1"), ("Helper.luau", "return 2")]);
    let mut tree = open(dir.path());
    let (util, helper) = (id(&tree, "ServerScriptService/Util"), id(&tree, "ServerScriptService/Helper"));
    // Studio's copy as it is now: renamed, with an attribute.
    let attributes = attributes(&[("Speed", Variant::Float64(5.0))]);
    let copy = InstanceBuilder::new("ModuleScript").with_name("Aid").with_property("Source", "return 2");
    let copy = model(copy.with_property("Attributes", attributes));
    let done = write_back(dir.path(), &mut tree, |_| {
        vec![
            // Into a script: its files cannot simply move, so it is written new from Studio's copy.
            Change::Moved { id: helper.clone(), parent: util, model: copy.clone() },
            Change::Name { id: helper.clone(), name: "Aid".into() },
            Change::Properties { id: helper.clone(), model: Some(copy) },
            // Its copy keeps no references to other instances: set again once it has its new id.
            Change::Refs { id: helper, refs: vec![("Value".into(), RefTarget::Nil)] },
        ]
    });
    assert_eq!(done.unwritten, [3], "{:?}", done.skipped);
    assert!(done.skipped[0].reason.contains("set them again"), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/Util/Aid.luau"), "return 2");
    assert_eq!(json(dir.path(), "src/Util/Aid.meta.json"), json!({ "attributes": { "Speed": 5 } }));
    for gone in ["src/Helper.luau", "src/Helper.meta.json", "src/Aid.luau", "src/Aid.meta.json"] {
        assert!(!dir.path().join(gone).exists(), "{gone}");
    }
}

#[test]
fn a_script_added_in_a_nested_project_is_named_by_that_projects_emit_legacy_scripts() {
    // The game turns legacy scripts off; the package leaves the key out, so it keeps Rojo's default.
    let dir = tempfile::tempdir().unwrap();
    let game = r#"{"name": "MyGame", "emitLegacyScripts": false, "tree": {"$className": "DataModel",
        "ReplicatedStorage": {"$path": "src", "Package": {"$path": "package"}}}}"#;
    std::fs::write(dir.path().join("default.project.json"), game).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("package/lib")).unwrap();
    std::fs::write(dir.path().join("package/default.project.json"), r#"{"name": "Package", "tree": {"$path": "lib"}}"#)
        .unwrap();
    std::fs::write(dir.path().join("package/lib/Util.luau"), "return {}").unwrap();
    let mut tree = open(dir.path());
    let client = |name: &str| {
        model(
            InstanceBuilder::new("Script")
                .with_name(name)
                .with_property("Source", "print(1)")
                .with_property("RunContext", Enum::from_u32(2)),
        )
    };
    let result = write_back(dir.path(), &mut tree, |tree| {
        vec![
            added(id(tree, "ReplicatedStorage"), client("Own")),
            added(id(tree, "ReplicatedStorage/Package"), client("Input")),
        ]
    });
    assert!(result.skipped.is_empty(), "{:?}", result.skipped);
    assert!(dir.path().join("src/Own.client.luau").exists());
    // Read back in the package, a .client.luau would be a LocalScript.
    assert!(dir.path().join("package/lib/Input.server.luau").exists());
    assert_eq!(json(dir.path(), "package/lib/Input.meta.json")["properties"]["RunContext"], "Client");
    // Moved from the game into the package, it is written new there as what it is.
    let mut tree = open(dir.path());
    let result = write_back(dir.path(), &mut tree, |tree| {
        vec![Change::Moved {
            id: id(tree, "ReplicatedStorage/Own"),
            parent: id(tree, "ReplicatedStorage/Package"),
            model: client("Own"),
        }]
    });
    assert!(result.skipped.is_empty(), "{:?}", result.skipped);
    assert!(!dir.path().join("src/Own.client.luau").exists());
    assert!(dir.path().join("package/lib/Own.server.luau").exists());
    // A folder holding such a file is left where it is, rather than written new without the files
    // that do not sync; one without moves as it is, those files with it.
    for (folder, script) in [("Feature", "Main.client.luau"), ("Tools", "Helper.legacy.luau")] {
        std::fs::create_dir_all(dir.path().join("src").join(folder)).unwrap();
        std::fs::write(dir.path().join("src").join(folder).join(script), "print(1)").unwrap();
        std::fs::write(dir.path().join("src").join(folder).join("README.md"), "notes").unwrap();
    }
    let mut tree = open(dir.path());
    let result = write_back(dir.path(), &mut tree, |tree| {
        ["Feature", "Tools"]
            .map(|folder| Change::Moved {
                id: id(tree, &format!("ReplicatedStorage/{folder}")),
                parent: id(tree, "ReplicatedStorage/Package"),
                model: Vec::new(),
            })
            .into()
    });
    assert_eq!(result.skipped.len(), 1, "{:?}", result.skipped);
    assert!(dir.path().join("src/Feature/Main.client.luau").exists());
    assert!(dir.path().join("src/Feature/README.md").exists());
    assert!(dir.path().join("package/lib/Tools/Helper.legacy.luau").exists());
    assert!(dir.path().join("package/lib/Tools/README.md").exists());
    let tree = open(dir.path());
    for path in ["ReplicatedStorage/Package/Own", "ReplicatedStorage/Package/Input", "ReplicatedStorage/Feature/Main"] {
        let mut node = tree.hydrate();
        for name in path.split('/') {
            node = node["children"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
        }
        assert_eq!(node["className"], "Script", "{path}");
    }
}

/// The class and RunContext (0 for Legacy or none) of the instance named `name` in a built tree.
fn script_class(dom: &WeakDom, name: &str) -> (String, u32) {
    let instance = dom.descendants().find(|i| i.name == name).unwrap();
    let context = match instance.properties.get(&"RunContext".into()) {
        Some(Variant::Enum(context)) => context.to_u32(),
        _ => 0,
    };
    (instance.class.to_string(), context)
}

#[test]
fn new_files_are_named_by_the_rules_the_place_reads_them_with() {
    let module =
        || model(InstanceBuilder::new("ModuleScript").with_name("Lamp.local").with_property("Source", "return 1"));
    let plugin = || {
        model(
            InstanceBuilder::new("Script")
                .with_name("Tool")
                .with_property("Source", "print(1)")
                .with_property("RunContext", Enum::from_u32(3)),
        )
    };
    let add = |tree: &Tree| {
        let at = id(tree, "ServerScriptService");
        vec![added(at.clone(), module()), added(at, plugin())]
    };
    // Rojo reads Lamp.local.luau as a LocalScript named Lamp, and has a plugin script file.
    let dir = project(&[]);
    let done = write_back(dir.path(), &mut open(dir.path()), add);
    assert!(done.skipped.len() == 1 && done.skipped[0].reason.contains("would not read back"), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/Tool.plugin.luau"), "print(1)");
    // Argon reads it as this ModuleScript, and has no plugin file, so the meta file holds the RunContext.
    let dir = project(&[]);
    let file = dir.path().join("default.project.json");
    let done = write_back(dir.path(), &mut Tree::open_as(&file, Dialect::Argon).unwrap(), add);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/Lamp.local.luau"), "return 1");
    assert_eq!(text(dir.path(), "src/Tool.server.luau"), "print(1)");
    assert_eq!(json(dir.path(), "src/Tool.meta.json"), json!({ "properties": { "RunContext": "Plugin" } }));
    let dom = read(&Tree::open_as(&file, Dialect::Argon).unwrap().build(Format::Rbxl).unwrap());
    assert_eq!(script_class(&dom, "Lamp.local"), ("ModuleScript".into(), 0));
    assert_eq!(script_class(&dom, "Tool"), ("Script".into(), 3));
}

#[test]
fn an_argon_model_json_loses_its_tags_and_pascal_attributes_keys_once_studio_writes_them() {
    let crate_json = r#"{ "className": "Part", "tags": ["Loot"], "Attributes": { "Weight": 3, "Rojo_Id": "crate" } }"#;
    let dir = project(&[("Crate.model.json", crate_json)]);
    let file = dir.path().join("default.project.json");
    let mut tree = Tree::open_as(&file, Dialect::Argon).unwrap();
    let copy = InstanceBuilder::new("Part")
        .with_name("Crate")
        .with_property("Tags", Tags::new())
        .with_property("Attributes", attributes(&[("Weight", Variant::Float64(4.0))]));
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::Properties { id: id(t, "ServerScriptService/Crate"), model: Some(model(copy)) }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    // Left there, the old tags would read back; Rojo's reference attributes stay.
    let expected = json!({ "className": "Part", "attributes": { "Weight": 4, "Rojo_Id": "crate" } });
    assert_eq!(json(dir.path(), "src/Crate.model.json"), expected);
}

#[test]
fn names_a_file_cant_hold_are_written_clean_with_their_original_name_under_argon() {
    let dir = project(&[]);
    let file = dir.path().join("default.project.json");
    let mut tree = Tree::open_as(&file, Dialect::Argon).unwrap();
    let what = || model(InstanceBuilder::new("ModuleScript").with_name("What?").with_property("Source", "return 1"));
    let folder = InstanceBuilder::new("Folder")
        .with_name("A:B")
        .with_child(InstanceBuilder::new("Script").with_name("C").with_property("Source", "print(1)"));
    let part = InstanceBuilder::new("Part").with_name("CON").with_property("Anchored", true);
    let done = write_back(dir.path(), &mut tree, |t| {
        let at = id(t, "ServerScriptService");
        vec![added(at.clone(), what()), added(at.clone(), model(folder)), added(at, model(part))]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/What.luau"), "return 1");
    assert_eq!(json(dir.path(), "src/What.meta.json"), json!({ "originalName": "What?" }));
    assert_eq!(json(dir.path(), "src/AB/init.meta.json"), json!({ "originalName": "A:B" }));
    assert_eq!(text(dir.path(), "src/AB/C.server.luau"), "print(1)");
    // Not a Folder and no model file to keep the name: a directory naming its class.
    let con = json!({ "className": "Part", "originalName": "CON", "properties": { "Anchored": true } });
    assert_eq!(json(dir.path(), "src/CON_/init.meta.json"), con);
    for path in ["What?", "A:B/C", "CON"] {
        assert!(common::has(&tree, &format!("ServerScriptService/{path}")), "{path}: {}", tree.hydrate());
    }

    // Later edits find its files.
    let copy = InstanceBuilder::new("ModuleScript")
        .with_name("What?")
        .with_property("Attributes", attributes(&[("Level", Variant::Float64(2.0))]));
    let done = write_back(dir.path(), &mut tree, |t| {
        let what = id(t, "ServerScriptService/What?");
        vec![
            Change::Source { id: what.clone(), source: "return 2".into() },
            Change::Properties { id: what, model: Some(model(copy)) },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/What.luau"), "return 2");
    let meta = json!({ "originalName": "What?", "attributes": { "Level": 2 } });
    assert_eq!(json(dir.path(), "src/What.meta.json"), meta);
    // A rename to another such name keeps the meta file beside it; to a plain one, it loses originalName.
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![Change::Name { id: id(t, "ServerScriptService/What?"), name: "Why?".into() }]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert!(!dir.path().join("src/What.luau").exists() && !dir.path().join("src/What.meta.json").exists());
    let meta = json!({ "originalName": "Why?", "attributes": { "Level": 2 } });
    assert_eq!(json(dir.path(), "src/Why.meta.json"), meta);
    let done = write_back(dir.path(), &mut tree, |t| {
        vec![
            Change::Name { id: id(t, "ServerScriptService/Why?"), name: "Fine".into() },
            Change::Name { id: id(t, "ServerScriptService/A:B"), name: "Kit".into() },
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/Fine.luau"), "return 2");
    assert_eq!(json(dir.path(), "src/Fine.meta.json"), json!({ "attributes": { "Level": 2 } }));
    assert!(dir.path().join("src/Kit/C.server.luau").is_file() && !dir.path().join("src/Kit/init.meta.json").exists());
    let done = write_back(dir.path(), &mut tree, |t| vec![Change::Removed { id: id(t, "ServerScriptService/CON") }]);
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert!(!dir.path().join("src/CON_").exists());

    // Rojo reads no originalName, so under its rules the name is refused, as before.
    let dir = project(&[]);
    let done = write_back(dir.path(), &mut open(dir.path()), |t| vec![added(id(t, "ServerScriptService"), what())]);
    assert!(done.skipped.len() == 1 && done.skipped[0].reason.contains("cannot be a file name"), "{:?}", done.skipped);
}

#[test]
fn what_glob_ignore_paths_leave_out_is_not_written_and_stays_in_studio() {
    let dir = project_with(r#""globIgnorePaths": ["**/*.spec.luau"]"#, &[("Util.luau", "return 1")]);
    let mut tree = open(dir.path());
    let module = |name: &str| InstanceBuilder::new("ModuleScript").with_name(name).with_property("Source", "return 2");
    let kit = InstanceBuilder::new("Folder").with_name("Kit").with_child(module("Kit.spec"));
    let done = write_back(dir.path(), &mut tree, |t| {
        let at = id(t, "ServerScriptService");
        vec![
            added(at.clone(), model(module("Door.spec"))),
            // A new instance is written whole or not at all.
            added(at.clone(), model(kit)),
            added(at, model(module("Door"))),
            Change::Name { id: id(t, "ServerScriptService/Util"), name: "Util.spec".into() },
        ]
    });
    assert_eq!(done.studio_only, [0, 1, 3]);
    let reasons: Vec<&str> = done.skipped.iter().map(|s| s.reason.as_str()).collect();
    assert!(reasons.len() == 3 && reasons.iter().all(|r| r.contains("globIgnorePaths")), "{reasons:?}");
    assert!(reasons[0].starts_with("src/Door.spec.luau would match"), "{reasons:?}");
    assert!(!dir.path().join("src/Door.spec.luau").exists() && !dir.path().join("src/Kit").exists());
    assert_eq!(text(dir.path(), "src/Door.luau"), "return 2");
    assert_eq!(text(dir.path(), "src/Util.luau"), "return 1");
}

#[test]
fn new_scripts_are_lua_where_the_scripts_beside_them_are() {
    let module = |name: &str| InstanceBuilder::new("ModuleScript").with_name(name).with_property("Source", "return 2");
    let kit = InstanceBuilder::new("Folder")
        .with_name("Kit")
        .with_child(InstanceBuilder::new("Script").with_name("Main").with_property("Source", "print(1)"));
    let dir = project(&[("Old.lua", "return 1"), ("Mixed/A.lua", "return 1"), ("Mixed/B.luau", "return 1")]);
    let mut tree = open(dir.path());
    let done = write_back(dir.path(), &mut tree, |t| {
        let at = id(t, "ServerScriptService");
        vec![
            added(at.clone(), model(module("New"))),
            // A new folder has no scripts yet: the folder above it has.
            added(at, model(kit)),
            added(id(t, "ServerScriptService/Mixed"), model(module("C"))),
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    assert_eq!(text(dir.path(), "src/New.lua"), "return 2");
    assert_eq!(text(dir.path(), "src/Kit/Main.server.lua"), "print(1)");
    assert_eq!(text(dir.path(), "src/Mixed/C.luau"), "return 2");
}

#[test]
fn where_legacy_scripts_are_off_new_scripts_are_written_as_rojo_reads_them_back() {
    let dir = tempfile::tempdir().unwrap();
    let game = r#"{"name": "MyGame", "emitLegacyScripts": false,
        "tree": {"$className": "DataModel", "ServerScriptService": {"$path": "src"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), game).unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let hud = InstanceBuilder::new("LocalScript").with_name("Hud").with_property("Source", "print('hud')");
    let old = InstanceBuilder::new("Script")
        .with_name("Old")
        .with_property("Source", "print('old')")
        .with_property("RunContext", Enum::from_u32(0));
    let done = write_back(dir.path(), &mut open(dir.path()), |tree| {
        let at = id(tree, "ServerScriptService");
        vec![added(at.clone(), model(hud)), added(at, model(old))]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    // Rojo reads a .client.luau there as a Client Script and has no LocalScript file, so a model holds it.
    assert_eq!(
        json(dir.path(), "src/Hud.model.json"),
        json!({ "className": "LocalScript", "properties": { "Source": "print('hud')" } })
    );
    // A .server.luau is a Server Script there, so the meta file keeps the Legacy RunContext.
    assert_eq!(text(dir.path(), "src/Old.server.luau"), "print('old')");
    assert_eq!(json(dir.path(), "src/Old.meta.json"), json!({ "properties": { "RunContext": "Legacy" } }));
    let dom = read(&open(dir.path()).build(Format::Rbxl).unwrap());
    assert_eq!(script_class(&dom, "Hud"), ("LocalScript".into(), 0));
    assert_eq!(script_class(&dom, "Old"), ("Script".into(), 0));
}

/// A place project with `settings` beside its tree, ServerScriptService made from `src`.
fn project_with(settings: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = project(files);
    let project = format!(
        r#"{{"name": "MyGame", {settings}, "tree": {{"$className": "DataModel", "ServerScriptService": {{"$path": "src"}}}}}}"#
    );
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    dir
}

fn reasons(done: &WriteBack) -> Vec<String> {
    done.declared.iter().map(|s| format!("{}: {}", s.instance, s.reason)).collect()
}

#[test]
fn what_rojos_syncback_rules_leave_to_studio_is_not_written() {
    let rules = r#""syncbackRules": {"ignoreTrees": ["ServerScriptService/Secrets"],
        "ignorePaths": ["src/Generated/**", "!src/Generated/Keep.luau"], "ignoreProperties": {"BasePart": ["Color"]}}"#;
    let lamp = r#"{"className": "Part", "properties": {"Anchored": false, "Color": [1, 1, 1]}}"#;
    let files = [
        ("Secrets/Key.luau", "return 1"),
        ("Generated/Out.luau", "return 1"),
        ("Generated/Keep.luau", "return 1"),
        ("Lamp.model.json", lamp),
    ];
    let dir = project_with(rules, &files);
    let mut tree = open(dir.path());
    let lamp = InstanceBuilder::new("Part")
        .with_name("Lamp")
        .with_property("Anchored", true)
        .with_property("Color", Color3::new(1.0, 0.0, 0.0));
    let car = InstanceBuilder::new("Model")
        .with_name("Car")
        .with_child(InstanceBuilder::new("Part").with_name("Body").with_property("Color", Color3::new(1.0, 0.0, 0.0)));
    let module = || model(InstanceBuilder::new("ModuleScript").with_name("New").with_property("Source", "return 2"));
    let done = write_back(dir.path(), &mut tree, |t| {
        let at = |path: &str| id(t, &format!("ServerScriptService/{path}"));
        vec![
            Change::Source { id: at("Secrets/Key"), source: "return 2".into() },
            Change::Removed { id: at("Secrets/Key") },
            Change::Source { id: at("Generated/Out"), source: "return 2".into() },
            Change::Source { id: at("Generated/Keep"), source: "return 2".into() },
            Change::Properties { id: at("Lamp"), model: Some(model(lamp)) },
            added(at("Generated"), module()),
            added(id(t, "ServerScriptService"), model(car)),
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let reasons = reasons(&done);
    let refused = |what: &str, key: &str| reasons.iter().any(|r| r.starts_with(what) && r.contains(key));
    assert!(refused("ServerScriptService/Secrets/Key", "ignoreTrees"), "{reasons:?}");
    assert!(refused("ServerScriptService/Generated/Out", "ignorePaths"), "{reasons:?}");
    assert!(refused("ServerScriptService/Generated/New", "ignorePaths"), "{reasons:?}");
    assert!(refused("ServerScriptService/Lamp", "ignoreProperties leaves Color"), "{reasons:?}");
    assert_eq!(done.unwritten, [0, 1, 2, 4, 5]);
    assert_eq!(text(dir.path(), "src/Secrets/Key.luau"), "return 1");
    assert_eq!(text(dir.path(), "src/Generated/Out.luau"), "return 1");
    assert_eq!(text(dir.path(), "src/Generated/Keep.luau"), "return 2");
    assert!(!dir.path().join("src/Generated/New.luau").exists());
    // The other properties of the same copy, and of a new instance, are written without the ones left.
    assert_eq!(json(dir.path(), "src/Lamp.model.json")["properties"], json!({ "Anchored": true, "Color": [1, 1, 1] }));
    assert_eq!(json(dir.path(), "src/Car.model.json")["children"][0].get("properties"), None);
}

#[test]
fn what_argons_syncback_settings_leave_to_studio_is_not_written() {
    let settings = r#""syncback": {"excludeGlobs": ["src/Vendor/**"], "ignoreNames": ["Scratch"],
        "ignoreClasses": ["Part"], "ignoreProperties": ["Anchored"]}"#;
    let dir = project_with(settings, &[("Util.luau", "return 1"), ("Vendor/Lib.luau", "return 1")]);
    let mut tree = open(dir.path());
    let car = InstanceBuilder::new("Model")
        .with_name("Car")
        .with_child(InstanceBuilder::new("Part").with_name("Body"))
        .with_child(InstanceBuilder::new("Folder").with_name("Scratch"))
        .with_child(InstanceBuilder::new("WedgePart").with_name("Wheel").with_property("Anchored", true));
    let done = write_back(dir.path(), &mut tree, |t| {
        let at = |path: &str| id(t, &format!("ServerScriptService/{path}"));
        vec![
            Change::Name { id: at("Util"), name: "Scratch".into() },
            Change::Source { id: at("Vendor/Lib"), source: "return 2".into() },
            added(id(t, "ServerScriptService"), model(InstanceBuilder::new("Part").with_name("Crate"))),
            added(id(t, "ServerScriptService"), model(car)),
        ]
    });
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let reasons = reasons(&done);
    let refused = |what: &str, key: &str| reasons.iter().any(|r| r.starts_with(what) && r.contains(key));
    assert!(refused("ServerScriptService/Util", "ignoreNames"), "{reasons:?}");
    assert!(refused("ServerScriptService/Vendor/Lib", "ignoreGlobs"), "{reasons:?}");
    assert!(refused("ServerScriptService/Crate", "ignoreClasses"), "{reasons:?}");
    assert_eq!(done.unwritten, [0, 1, 2]);
    assert!(dir.path().join("src/Util.luau").exists() && !dir.path().join("src/Crate.model.json").exists());
    assert_eq!(text(dir.path(), "src/Vendor/Lib.luau"), "return 1");
    // Inside a new instance, what they leave is left out, and Studio learns it is not synced.
    assert_eq!(
        json(dir.path(), "src/Car.model.json"),
        json!({ "className": "Model", "children": [{ "name": "Wheel", "className": "WedgePart" }] })
    );
    let car = id(&tree, "ServerScriptService/Car");
    let wheel = id(&tree, "ServerScriptService/Car/Wheel");
    assert_eq!(done.adopted, vec![(3, vec![Some(car), None, None, Some(wheel)])]);
}

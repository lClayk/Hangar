//! Loading projects and turning file changes into patches.

mod common;

use std::path::{Path, PathBuf};

use common::{UTIL, has, id, open, open_fixture};
use hangar_sync::{Addition, Dialect, Format, ID_ATTRIBUTE, Patch, SetRef, Tree};
use rbx_dom_weak::WeakDom;
use rbx_dom_weak::types::Variant;
use serde_json::Value;

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn attribute(dom: &WeakDom, r: rbx_dom_weak::types::Ref, key: &str) -> Option<Variant> {
    // String attributes read back from a binary file as BinaryStrings.
    match dom.get_by_ref(r)?.properties.get(&"Attributes".into())? {
        Variant::Attributes(a) => a.get(key).cloned().map(|v| match v {
            Variant::BinaryString(b) => Variant::String(String::from_utf8(b.into_vec()).unwrap()),
            other => other,
        }),
        _ => None,
    }
}

#[test]
fn wide_name_lookups_reject_duplicates_and_follow_layout_changes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Map.model.json");
    write(
        &dir.path().join("default.project.json"),
        r#"{"name":"Game","tree":{"Map":{"$path":"Map.model.json"},"$className":"Folder"}}"#,
    );
    let save = |extra: &str| {
        let mut children: Vec<_> =
            (0..256).map(|i| serde_json::json!({"name":format!("Part{i}"),"className":"Part"})).collect();
        children.push(serde_json::json!({"name":extra,"className":"Folder"}));
        write(&file, &serde_json::json!({"className":"Model","children":children}).to_string());
    };
    save("Part255");
    let mut tree = open(dir.path());
    let path = |name: &str| ["Map".to_string(), name.to_string()];
    assert_eq!(tree.owner_of_names(&path("Part255")), None);
    assert_eq!(tree.owner_of_names(&path("Part10")), Some(file.as_path()));
    save("Other");
    tree.refresh(std::slice::from_ref(&file)).unwrap();
    assert_eq!(tree.owner_of_names(&path("Part255")), Some(file.as_path()));
    assert_eq!(tree.owner_of_names(&path("Other")), Some(file.as_path()));
}

#[test]
fn editing_a_script_sends_its_source() {
    let (dir, mut tree) = open_fixture("place");
    let util = dir.path().join("src/shared/Util.luau");
    let layout = tree.layout_revision();
    let [before] = &tree.made_from(&util)[..] else { panic!("one script") };
    assert!(tree.source(before).is_some());
    write(&util, "return 42\n");
    let patch = tree.refresh(std::slice::from_ref(&util)).unwrap();
    assert_eq!(patch.revision, 1);
    assert_eq!(tree.revision(), 1);
    assert_eq!(tree.layout_revision(), layout);
    assert_eq!(tree.source(before), Some("return 42\n"));
    assert!(patch.removed.is_empty() && patch.added.is_empty());
    assert_eq!(patch.updated.len(), 1);
    let update = &patch.updated[0];
    assert_eq!(update.id, id(&tree, UTIL));
    assert_eq!((update.name.as_deref(), update.source.as_deref()), (None, Some("return 42\n")));
    assert!(update.model.is_none());
}

#[test]
fn a_new_file_arrives_as_a_stamped_subtree() {
    let (dir, mut tree) = open_fixture("place");
    let shared = id(&tree, "ReplicatedStorage/Shared");
    std::fs::create_dir(dir.path().join("src/shared/Tools")).unwrap();
    write(&dir.path().join("src/shared/Tools/Hammer.luau"), "return 'hammer'\n");
    let patch = tree.refresh(&[dir.path().join("src/shared/Tools")]).unwrap();
    assert_eq!(patch.added.len(), 1);
    assert_eq!(patch.added[0].parent, shared);
    let Addition::Model(model) = &patch.added[0].addition else { panic!("a model") };
    let dom = common::read(model);
    let [folder] = dom.root().children() else { panic!("one root") };
    let hammer = dom.get_by_ref(*folder).unwrap().children()[0];
    assert_eq!(dom.get_by_ref(hammer).unwrap().name, "Hammer");
    assert_eq!(
        attribute(&dom, *folder, ID_ATTRIBUTE),
        Some(Variant::String(id(&tree, "ReplicatedStorage/Shared/Tools")))
    );
    assert_eq!(
        attribute(&dom, hammer, ID_ATTRIBUTE),
        Some(Variant::String(id(&tree, "ReplicatedStorage/Shared/Tools/Hammer")))
    );
}

#[test]
fn ids_are_stable_across_runs_and_a_rename_is_a_new_instance() {
    let (dir, mut tree) = open_fixture("place");
    let before = id(&tree, "ReplicatedStorage/Shared/Greeting");
    assert_eq!(id(&open(dir.path()), "ReplicatedStorage/Shared/Greeting"), before);
    let (old, new) = (dir.path().join("src/shared/Greeting.txt"), dir.path().join("src/shared/Welcome.txt"));
    std::fs::rename(&old, &new).unwrap();
    let patch = tree.refresh(&[old, new]).unwrap();
    assert_eq!(patch.removed, vec![before.clone()]);
    assert_eq!(patch.added.len(), 1);
    assert_ne!(id(&tree, "ReplicatedStorage/Shared/Welcome"), before);
}

#[test]
fn deleting_a_directory_removes_only_its_root() {
    let (dir, mut tree) = open_fixture("place");
    let module = id(&tree, "ReplicatedStorage/Shared/Module");
    let child = id(&tree, "ReplicatedStorage/Shared/Module/Child");
    std::fs::remove_dir_all(dir.path().join("src/shared/Module")).unwrap();
    let patch = tree.refresh(&[dir.path().join("src/shared/Module")]).unwrap();
    assert_eq!(patch.removed, vec![module]);
    assert!(tree.owner(&child).is_none());
}

#[test]
fn editing_a_meta_file_sends_the_instance_model() {
    let (dir, mut tree) = open_fixture("place");
    let meta = dir.path().join("src/shared/Util.meta.json");
    write(&meta, r#"{ "attributes": { "Version": 4 }, "properties": { "Tags": ["Core"] } }"#);
    let patch = tree.refresh(&[meta]).unwrap();
    let update = &patch.updated[0];
    assert_eq!((update.id.as_str(), update.source.as_deref()), (id(&tree, UTIL).as_str(), None));
    let dom = common::read(update.model.as_ref().unwrap());
    let util = dom.root().children()[0];
    assert!(dom.get_by_ref(util).unwrap().children().is_empty());
    assert_eq!(attribute(&dom, util, "Version"), Some(Variant::Float64(4.0)));
    assert_eq!(attribute(&dom, util, ID_ATTRIBUTE), None);
}

#[test]
fn a_directory_an_edit_leaves_alone_keeps_its_errors_and_follows_the_project() {
    // An edit rebuilds only the directories that hold it; the others keep their subtree, which
    // must still report its errors and take a project file's new rules.
    let dir = common::scratch("place");
    write(&dir.path().join("src/shared/Module/init.meta.json"), r#"{ "className": "Model" }"#);
    let mut tree = open(dir.path());
    let child = id(&tree, "ReplicatedStorage/Shared/Module/Child");
    let reported = |tree: &Tree| tree.errors().iter().any(|e| e.message.contains("className only applies"));
    assert!(reported(&tree), "{:?}", tree.errors());
    let util = dir.path().join("src/shared/Util.luau");
    write(&util, "return 42\n");
    assert_eq!(tree.refresh(std::slice::from_ref(&util)).unwrap().updated.len(), 1);
    assert!(reported(&tree), "{:?}", tree.errors());
    let project = dir.path().join("default.project.json");
    let text = std::fs::read_to_string(&project).unwrap();
    write(&project, &text.replace(r#"["**/*.spec.luau"]"#, r#"["**/*.spec.luau", "**/Child.luau"]"#));
    assert_eq!(tree.refresh(&[project]).unwrap().removed, vec![child]);
}

#[test]
fn editing_the_project_file_reloads_it() {
    let (dir, mut tree) = open_fixture("place");
    let project = dir.path().join("default.project.json");
    let text = std::fs::read_to_string(&project).unwrap();
    let text = text
        .replace(r#""Gravity": 100"#, r#""Gravity": 50"#)
        .replace(r#""Technology": "Future""#, r#""Technology": "Voxel""#)
        .replace(r#""Lib": { "$path": "lib" },"#, r#""Lib": { "$path": "lib" }, "Extra": { "$className": "Folder" },"#);
    write(&project, &text);
    let patch = tree.refresh(&[project]).unwrap();
    assert_eq!(patch.added.len(), 1);
    assert_eq!(patch.added[0].parent, id(&tree, "ReplicatedStorage"));
    // Studio cannot load a service from a model, so its properties go as JSON.
    let workspace = patch.updated.iter().find(|u| u.id == id(&tree, "Workspace")).unwrap();
    assert!(workspace.model.is_none());
    assert_eq!(workspace.properties, Some(serde_json::json!({ "Gravity": 50 })));
    assert_eq!(patch.to_json()["updated"][0]["properties"]["Gravity"], 50);
    // One Luau cannot set is an error of the target's, not a warning in Studio's Output.
    assert!(patch.updated.iter().all(|u| u.id != id(&tree, "Lighting")), "{:?}", patch.updated);
    let errors = tree.errors();
    let unsettable = "Lighting.Technology cannot be set in an open Studio";
    assert!(errors.iter().any(|e| e.message.contains(unsettable)), "{errors:?}");
}

#[test]
fn a_service_new_to_the_project_is_taken_and_its_children_added() {
    let (dir, mut tree) = open_fixture("place");
    let project = dir.path().join("default.project.json");
    let text = std::fs::read_to_string(&project).unwrap().replace(
        r#""ServerScriptService": { "$path": "src/server" },"#,
        r#""ServerScriptService": { "$path": "src/server" },
        "SoundService": { "$properties": { "RespectFilteringEnabled": true }, "Music": { "$className": "Folder" } },"#,
    );
    write(&project, &text);
    let patch = tree.refresh(&[project]).unwrap();
    // Studio cannot load a service from a model: the bridge takes it, then adds its children.
    let [service, music] = &patch.added[..] else { panic!("{:?}", patch.added) };
    let Addition::Service { id: taken, class, properties, .. } = &service.addition else { panic!("{service:?}") };
    let sound = id(&tree, "SoundService");
    assert_eq!((service.parent.as_str(), taken, class.as_str()), (tree.root_id(), &sound, "SoundService"));
    assert_eq!(properties, &Some(serde_json::json!({ "RespectFilteringEnabled": true })));
    assert_eq!(music.parent, sound);
    assert!(matches!(music.addition, Addition::Model(_)));
    assert_eq!(patch.to_json()["added"][0]["service"], "SoundService");
}

#[test]
fn a_services_attributes_and_tags_travel_on_a_folder() {
    let (dir, mut tree) = open_fixture("place");
    let project = dir.path().join("default.project.json");
    let text = std::fs::read_to_string(&project).unwrap().replace(
        r#""Shared": { "$path": "src/shared" },"#,
        r#""$properties": { "Attributes": { "Round": 3 }, "Tags": ["Shared"] }, "$attributes": { "Mode": "duel" },
        "Shared": { "$path": "src/shared" },"#,
    );
    write(&project, &text);
    let patch = tree.refresh(&[project]).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let storage = patch.updated.iter().find(|u| u.id == id(&tree, "ReplicatedStorage")).unwrap();
    assert!(storage.model.is_none() && storage.properties.is_none());
    let dom = common::read(storage.attributes.as_ref().unwrap());
    let folder = dom.root().children()[0];
    assert_eq!(dom.get_by_ref(folder).unwrap().class, "Folder");
    assert_eq!(attribute(&dom, folder, "Round"), Some(Variant::Float64(3.0)));
    assert_eq!(attribute(&dom, folder, "Mode"), Some(Variant::String("duel".into())));
    let tags = dom.get_by_ref(folder).unwrap().properties.get(&"Tags".into());
    assert_eq!(tags, Some(&Variant::Tags(vec!["Shared".to_string()].into())));
}

#[test]
fn a_shared_container_takes_only_what_the_files_set() {
    // A node with $ignoreUnknownInstances shares its instance with the place, as a service does:
    // Studio keeps it, takes the properties the files changed and keeps the rest, attributes and
    // tags included while the files set neither.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let with = |properties: &str| {
        let text = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "StarterGui": {
            "Hud": {"$className": "ScreenGui", "$ignoreUnknownInstances": true, "$properties": {SET}}}}}"#;
        write(&project, &text.replace("SET", properties));
    };
    with(r#""ResetOnSpawn": false, "DisplayOrder": 2"#);
    let mut tree = Tree::open(&project).unwrap();
    let hud = id(&tree, "StarterGui/Hud");

    // DisplayOrder, no longer set, stays as Studio has it, as Rojo leaves it.
    with(r#""ResetOnSpawn": true"#);
    let patch = tree.refresh(std::slice::from_ref(&project)).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let [update] = &patch.updated[..] else { panic!("{:?}", patch.updated) };
    assert_eq!(update.id, hud);
    assert_eq!(update.keys, Some(vec!["ResetOnSpawn".to_string()]));
    assert!(update.model.is_some() && update.attributes.is_none() && !update.replace);
    assert_eq!(patch.to_json()["updated"][0]["keys"], serde_json::json!(["ResetOnSpawn"]));

    // Its attributes and tags travel once the files set either, the whole set as for a service.
    with(r#""ResetOnSpawn": true, "Tags": ["Hud"]"#);
    let patch = tree.refresh(std::slice::from_ref(&project)).unwrap();
    let [update] = &patch.updated[..] else { panic!("{:?}", patch.updated) };
    assert!(update.model.is_none() && update.attributes.is_some());

    // Use files sends what the files set too, never the whole instance.
    let update = tree.file_update(&hud).unwrap();
    assert_eq!(update["keys"], serde_json::json!(["ResetOnSpawn"]));
    assert!(update["model"].is_string() && update["attributes"].is_string(), "{update}");

    // Once the files set nothing, Use files still sends its id, so the bridge clears the
    // references (and their Rojo_Target_ attributes) the files no longer name.
    with("");
    assert!(tree.refresh(std::slice::from_ref(&project)).is_none(), "nothing for Studio to take");
    assert_eq!(tree.file_update(&hud), Some(serde_json::json!({ "id": hud })));
}

#[test]
fn a_shared_models_pivot_travels_on_its_model_without_keys() {
    // The bridge sets a saved pivot from the model's marker. Luau cannot write WorldPivotData, so
    // it is never a key: the bridge fails a patch with a key Studio does not take.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let with = |y: u32| {
        let text = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "Workspace": {
            "Map": {"$className": "Model", "$properties": {"WorldPivot": {"CFrame":
                {"position": [0, {Y}, 0], "orientation": [[1, 0, 0], [0, 1, 0], [0, 0, 1]]}}}}}}}"#;
        write(&project, &text.replace("{Y}", &y.to_string()));
    };
    with(0);
    let mut tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    with(5);
    let patch = tree.refresh(std::slice::from_ref(&project)).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let [update] = &patch.updated[..] else { panic!("{:?}", patch.updated) };
    assert_eq!(update.id, id(&tree, "Workspace/Map"));
    assert_eq!(update.keys, Some(Vec::new()));
    assert!(update.model.is_some());
}

#[test]
fn a_nested_project_reloads_with_its_own_rules() {
    let (dir, mut tree) = open_fixture("place");
    let helper = id(&tree, "ReplicatedStorage/Lib/Helper");
    let nested = dir.path().join("lib/default.project.json");
    write(&nested, r#"{ "name": "Lib", "globIgnorePaths": ["src/Helper.luau"], "tree": { "$path": "src" } }"#);
    let patch = tree.refresh(std::slice::from_ref(&nested)).unwrap();
    assert_eq!(patch.removed, vec![helper]);

    // Argon's name for them, ignoreGlobs, ignores files too.
    write(&nested, r#"{ "name": "Lib", "tree": { "$path": "src" } }"#);
    tree.refresh(std::slice::from_ref(&nested)).unwrap();
    let helper = id(&tree, "ReplicatedStorage/Lib/Helper");
    write(&nested, r#"{ "name": "Lib", "ignoreGlobs": ["src/Helper.luau"], "tree": { "$path": "src" } }"#);
    assert_eq!(tree.refresh(&[nested]).unwrap().removed, vec![helper]);
}

#[test]
fn a_nested_project_without_emit_legacy_scripts_takes_rojos_default_not_its_parents() {
    // Rojo starts each project at its own `emitLegacyScripts`, else true: a package's
    // `.client.luau` stays a LocalScript under a game that turns legacy scripts off.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(
        &project,
        r#"{"name": "Game", "emitLegacyScripts": false, "tree": {"$className": "Folder",
            "Own": {"$path": "own"}, "Package": {"$path": "package"}}}"#,
    );
    for folder in ["own", "package/src"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        write(&dir.path().join(folder).join("Input.client.luau"), "print(1)");
    }
    write(&dir.path().join("package/default.project.json"), r#"{"name": "Package", "tree": {"$path": "src"}}"#);
    let tree = Tree::open(&project).unwrap();
    let class = |path: &str| {
        let mut node = tree.hydrate();
        for name in path.split('/') {
            node = node["children"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
        }
        node["className"].clone()
    };
    assert_eq!(class("Own/Input"), "Script");
    assert_eq!(class("Package/Input"), "LocalScript");
}

#[test]
fn custom_script_suffixes_and_exclusions_survive_a_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    write(
        &dir.path().join("default.project.json"),
        r#"{"name":"Game","tree":{"$path":"src"},"syncRules":[
            {"pattern":"*.server.luau","use":"moduleScript","suffix":".luau","exclude":"src/Main.server.luau"}
        ]}"#,
    );
    let module = src.join("Lib.server.luau");
    let script = src.join("Main.server.luau");
    write(&module, "return 1");
    write(&src.join("Lib.server.meta.json"), r#"{"originalName":"Library"}"#);
    write(&script, "print(1)");
    let mut tree = open(dir.path());
    let root = tree.hydrate();
    let children = root["children"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    assert!(children.iter().any(|c| c["name"] == "Library" && c["className"] == "ModuleScript"));
    assert!(children.iter().any(|c| c["name"] == "Main" && c["className"] == "Script"));

    write(&module, "return 2");
    write(&script, "print(2)");
    let patch = tree.refresh(&[module, script]).unwrap();
    assert_eq!(patch.updated.len(), 2);
    assert!(patch.added.is_empty() && patch.removed.is_empty());
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
}

#[test]
fn rojos_script_uses_make_their_class_and_run_context_whatever_emit_legacy_scripts_says() {
    let uses = [
        ("Door", "legacyServerScript", ("Script", 0)),
        ("Hud", "legacyClientScript", ("LocalScript", 0)),
        ("Gate", "runContextServerScript", ("Script", 1)),
        ("Lamp", "runContextClientScript", ("Script", 2)),
    ];
    let rules: Vec<String> = uses
        .iter()
        .map(|(name, used, _)| format!(r#"{{"pattern": "*.{name}.luau", "use": "{used}", "suffix": ".{name}.luau"}}"#))
        .collect();
    for legacy in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let project = format!(
            r#"{{"name": "MyGame", "emitLegacyScripts": {legacy}, "syncRules": [{}],
                "tree": {{"$className": "DataModel", "ServerScriptService": {{"$path": "src"}}}}}}"#,
            rules.join(",")
        );
        write(&dir.path().join("default.project.json"), &project);
        for (name, ..) in uses {
            write(&dir.path().join(format!("src/{name}.{name}.luau")), "print(1)");
        }
        let tree = open(dir.path());
        assert!(tree.errors().is_empty(), "{:?}", tree.errors());
        let dom = common::read(&tree.build(Format::Rbxl).unwrap());
        for (name, used, (class, context)) in uses {
            let instance = dom.descendants().find(|i| i.name == name).unwrap();
            let read = match instance.properties.get(&"RunContext".into()) {
                Some(Variant::Enum(context)) => context.to_u32(),
                _ => 0,
            };
            assert_eq!((instance.class.as_str(), read), (class, context), "{used}, emitLegacyScripts {legacy}");
        }
    }
}

#[test]
fn a_nested_project_does_not_take_its_parents_sync_rules() {
    // As in Rojo: a project's syncRules apply to its own files, not to a nested project's.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(
        &project,
        r#"{"name": "Game", "syncRules": [{"pattern": "*.story.luau", "use": "ignore"}],
            "tree": {"$className": "Folder", "Own": {"$path": "own"}, "Package": {"$path": "package"}}}"#,
    );
    for folder in ["own", "package/src"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        write(&dir.path().join(folder).join("Button.story.luau"), "return {}");
    }
    write(&dir.path().join("package/default.project.json"), r#"{"name": "Package", "tree": {"$path": "src"}}"#);
    let tree = Tree::open(&project).unwrap();
    assert!(!has(&tree, "Own/Button.story"));
    assert!(has(&tree, "Package/Button.story"));
}

#[test]
fn a_missing_optional_path_leaves_out_only_a_node_with_no_class_of_its_own() {
    // As Rojo: the node stays when its class comes from $className or its name (a service).
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(
        &project,
        r#"{"name": "Game", "tree": {"$className": "DataModel",
            "ServerStorage": {"$path": {"optional": "storage"}, "Config": {"$className": "Configuration"}},
            "ReplicatedStorage": {"Assets": {"$className": "Folder", "$path": {"optional": "assets"}},
                "Generated": {"$path": {"optional": "generated"}}}}}"#,
    );
    let mut tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    assert!(has(&tree, "ServerStorage/Config"));
    assert!(has(&tree, "ReplicatedStorage/Assets"));
    assert!(!has(&tree, "ReplicatedStorage/Generated"));

    // Made later, it fills the node in.
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    write(&dir.path().join("assets/Icon.txt"), "icon");
    let patch = tree.refresh(&[dir.path().join("assets")]).unwrap();
    assert_eq!(patch.added.len(), 1);
    assert!(has(&tree, "ReplicatedStorage/Assets/Icon"));
}

#[test]
fn a_bad_file_keeps_its_last_good_content() {
    let (dir, mut tree) = open_fixture("place");
    let data = dir.path().join("src/shared/Data.json");
    let good = std::fs::read_to_string(&data).unwrap();
    write(&data, "{ not json");
    assert_eq!(tree.refresh(std::slice::from_ref(&data)), None);
    assert!(has(&tree, "ReplicatedStorage/Shared/Data"));
    let errors = tree.errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].path, std::path::absolute(&data).unwrap());

    write(&data, &good.replace("Sword", "Axe"));
    let patch = tree.refresh(std::slice::from_ref(&data)).unwrap();
    assert!(patch.updated[0].source.as_deref().unwrap().contains("\"Axe\""));
    assert!(tree.errors().is_empty());

    // A model cut short mid-save, which rbx_binary panics on: its header, then a compressed chunk
    // that ends after one byte.
    let model = dir.path().join("src/shared/Map.rbxm");
    let mut cut = b"<roblox!\x89\xff\r\n\x1a\n\0\0\x01\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0".to_vec();
    cut.extend(b"INST\x28\0\0\0\x0a\0\0\0\0\0\0\0\x28");
    std::fs::write(&model, cut).unwrap();
    assert_eq!(tree.refresh(std::slice::from_ref(&model)), None);
    assert_eq!(tree.errors()[0].message, "it is damaged or incomplete");

    // A header alone claiming 2^31 types and instances: rbx_binary allocated for them up front,
    // and the failed allocation aborted the whole process.
    let huge = b"<roblox!\x89\xff\r\n\x1a\n\0\0\xff\xff\xff\x7f\xff\xff\xff\x7f\0\0\0\0\0\0\0\0";
    std::fs::write(&model, huge).unwrap();
    assert_eq!(tree.refresh(std::slice::from_ref(&model)), None);
    assert_eq!(tree.errors()[0].message, "it is damaged or incomplete");
}

/// A link to the folder `target` at `at`: a junction on Windows, which needs no privilege, else a
/// symlink.
fn link(target: &Path, at: &Path) {
    #[cfg(windows)]
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(target).output();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, at);
    assert!(made.is_ok() && at.is_dir(), "could not link {}", at.display());
}

#[test]
fn links_are_followed_but_never_back_into_a_folder_that_holds_them() {
    let dir = tempfile::tempdir().unwrap();
    let (src, outside) = (dir.path().join("src"), dir.path().join("outside"));
    let shared = src.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let project = r#"{"name": "Game", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Shared": {"$path": "src/shared"}}}}"#;
    write(&dir.path().join("default.project.json"), project);
    write(&shared.join("A.luau"), "return 1");
    write(&outside.join("Out.luau"), "return 2");
    link(&outside, &shared.join("Linked"));
    // Followed, it would hold src, which holds it again, until paths grew too long.
    link(&src, &shared.join("Up"));
    let tree = open(dir.path());
    assert!(has(&tree, "ReplicatedStorage/Shared/Linked/Out"), "a link elsewhere is followed, as Rojo does");
    assert!(has(&tree, "ReplicatedStorage/Shared/A") && !has(&tree, "ReplicatedStorage/Shared/Up"));
    let errors = tree.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].path.ends_with("Up") && errors[0].message.contains("not followed"), "{errors:?}");
}

#[test]
fn a_broken_project_file_keeps_the_tree() {
    let (dir, mut tree) = open_fixture("place");
    let project = dir.path().join("default.project.json");
    write(&project, "{");
    assert_eq!(tree.refresh(std::slice::from_ref(&project)), None);
    assert!(has(&tree, UTIL));
    assert_eq!(tree.errors().len(), 1);
}

#[test]
fn a_project_file_gone_and_back_takes_every_change_made_meanwhile() {
    let (dir, mut tree) = open_fixture("place");
    let project = dir.path().join("default.project.json");
    let text = std::fs::read_to_string(&project).unwrap();
    std::fs::remove_file(&project).unwrap();
    assert_eq!(tree.refresh(std::slice::from_ref(&project)), None);
    assert!(has(&tree, UTIL), "the last tree stays");
    let errors = tree.errors();
    assert_eq!(errors.len(), 1, "it says why: {errors:?}");
    assert_eq!(errors[0].path, std::path::absolute(&project).unwrap());

    // Changes while it is gone, each in its own batch, as the watcher sends them.
    let (util, new) = (dir.path().join("src/shared/Util.luau"), dir.path().join("src/shared/WhileGone.luau"));
    write(&util, "return 'edited while gone'\n");
    assert_eq!(tree.refresh(std::slice::from_ref(&util)), None);
    write(&new, "return 1\n");
    assert_eq!(tree.refresh(std::slice::from_ref(&new)), None);

    write(&project, &text);
    assert!(tree.refresh(std::slice::from_ref(&project)).is_some(), "the changes made while it was gone");
    assert_eq!(tree.source(&id(&tree, UTIL)), Some("return 'edited while gone'\n"));
    assert!(has(&tree, "ReplicatedStorage/Shared/WhileGone"));
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let after = dir.path().join("src/shared/After.luau");
    write(&after, "return 2\n");
    assert!(tree.refresh(&[after]).is_some());
}

#[test]
fn unrelated_changes_are_skipped() {
    let (dir, mut tree) = open_fixture("place");
    let elsewhere = dir.path().join("notes.md");
    write(&elsewhere, "hi");
    assert_eq!(tree.refresh(&[elsewhere]), None);
    let same = dir.path().join("src/shared/Util.luau");
    assert_eq!(tree.refresh(&[same]), None, "rewriting a file with the same content changes nothing");
    assert_eq!(tree.revision(), 0);
}

#[test]
fn patches_serialize_to_the_bridge_shape() {
    let patch = Patch {
        revision: 7,
        removed: vec!["3".into()],
        added: vec![hangar_sync::Added {
            parent: "1".into(),
            addition: Addition::Model(vec![1, 2, 3]),
            owned: vec!["2".into()],
        }],
        updated: vec![hangar_sync::Updated {
            id: "4".into(),
            name: None,
            source: Some("print(1)".into()),
            model: None,
            keys: None,
            properties: None,
            attributes: None,
            material_colors: None,
            replace: true,
        }],
        refs: vec![SetRef { id: "5".into(), property: "Part0".into(), target: None }],
    };
    assert_eq!(
        patch.to_json(),
        serde_json::json!({
            "revision": 7,
            "removed": ["3"],
            "added": [{ "parent": "1", "model": "AQID", "owned": ["2"] }],
            "updated": [{ "id": "4", "source": "print(1)", "replace": true }],
            "refs": [{ "id": "5", "property": "Part0", "target": null }],
        })
    );
}

#[test]
fn owners_point_at_the_file_behind_each_node() {
    let dir = common::fixture("place");
    let tree = open(&dir);
    let owner = |path: &str| tree.owner(&id(&tree, path)).map(Path::to_path_buf);
    let absolute = |rel: &str| std::path::absolute(dir.join(rel)).unwrap();
    assert_eq!(owner(UTIL), Some(absolute("src/shared/Util.luau")));
    assert_eq!(owner("ReplicatedStorage/Lib"), Some(absolute("lib/src/init.luau")));
    assert_eq!(owner("ReplicatedStorage/Shared/Thing/Root"), Some(absolute("src/shared/Thing.model.json")));
    assert_eq!(owner("ReplicatedStorage/Config"), Some(absolute("default.project.json")));
    assert_eq!(owner("ReplicatedStorage/Shared"), Some(absolute("src/shared")));
    // As Studio's Output names them.
    let named = |full_name: &str| tree.owner_of_full_name(full_name).map(Path::to_path_buf);
    assert_eq!(named("ReplicatedStorage.Shared.Util"), Some(absolute("src/shared/Util.luau")));
    assert_eq!(named("ReplicatedStorage.Lib"), Some(absolute("lib/src/init.luau")));
    assert_eq!(named("ReplicatedStorage.Shared.Missing"), None);
    // By names, as the Studio tools name instances in a place Rojo syncs.
    let names = |path: &str| path.split('/').map(String::from).collect::<Vec<_>>();
    let by_names = |path: &str| tree.owner_of_names(&names(path)).map(Path::to_path_buf);
    assert_eq!(by_names(UTIL), Some(absolute("src/shared/Util.luau")));
    assert_eq!(by_names("ReplicatedStorage/Shared/Missing"), None);
    assert!(tree.ignores_unknown(&id(&tree, "ReplicatedStorage/Config")));
    assert!(!tree.ignores_unknown(&id(&tree, "ReplicatedStorage/Shared")));
}

#[test]
fn script_sync_names_and_negated_ignores() {
    let tree = open(&common::fixture("scripts"));
    let class = |path: &str| {
        let mut node = tree.hydrate();
        for name in path.split('/') {
            node = node["children"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
        }
        node["className"].as_str().unwrap().to_string()
    };
    assert_eq!(class("ReplicatedStorage/Input"), "LocalScript");
    assert_eq!(class("ReplicatedStorage/Old"), "Script");
    assert_eq!(class("ReplicatedStorage/Run"), "LocalScript", "emitLegacyScripts defaults to true, as in Rojo");
    assert!(has(&tree, "ReplicatedStorage/skip/keep"));
    assert!(!has(&tree, "ReplicatedStorage/skip/drop"));
    // Broken.json never parsed: left out and reported.
    assert!(!has(&tree, "ReplicatedStorage/Broken"));
    assert_eq!(tree.errors().len(), 1);
    assert!(tree.errors()[0].path.ends_with("Broken.json"));
}

#[test]
fn the_sourcemap_lists_scripts_with_their_files() {
    let tree = open(&common::fixture("place"));
    let map = tree.sourcemap(false);
    assert_eq!(map["className"], "DataModel");
    assert_eq!(map["filePaths"], serde_json::json!(["default.project.json"]));
    let find = |node: &Value, name: &str| -> Value {
        node["children"].as_array().unwrap().iter().find(|c| c["name"] == name).cloned().unwrap_or(Value::Null)
    };
    let shared = find(&find(&map, "ReplicatedStorage"), "Shared");
    assert_eq!(
        find(&shared, "Util")["filePaths"],
        serde_json::json!(["src/shared/Util.luau", "src/shared/Util.meta.json"])
    );
    assert_eq!(find(&shared, "Greeting"), Value::Null, "non-scripts without scripts inside are left out");
    let lib = find(&find(&map, "ReplicatedStorage"), "Lib");
    assert_eq!(lib["filePaths"], serde_json::json!(["lib/src/init.luau", "lib/default.project.json"]), "Rojo's order");
    assert_eq!(find(&find(&map, "ReplicatedStorage"), "Config"), Value::Null);
    let all = tree.sourcemap(true);
    assert_ne!(find(&find(&find(&all, "ReplicatedStorage"), "Shared"), "Greeting"), Value::Null);
}

#[test]
fn place_files_carry_ids_and_server_storage_attributes() {
    let tree = open(&common::fixture("place"));
    let place = tree.place_file(&[("HangarToken", "abc"), ("HangarPort", "34881")]).unwrap();
    let dom = common::read(&place);
    let storage =
        dom.root().children().iter().copied().find(|r| dom.get_by_ref(*r).unwrap().class == "ServerStorage").unwrap();
    assert_eq!(attribute(&dom, storage, "HangarToken"), Some(Variant::String("abc".into())));
    assert_eq!(attribute(&dom, storage, "HangarPort"), Some(Variant::String("34881".into())));
    let workspace = dom.root().children().iter().copied().find(|r| dom.get_by_ref(*r).unwrap().name == "Workspace");
    assert_eq!(attribute(&dom, workspace.unwrap(), ID_ATTRIBUTE), Some(Variant::String(id(&tree, "Workspace"))));
    assert!(tree.model_file().is_err());

    // A build is what Rojo writes: the same instances, no ids, binary or XML by extension.
    let built = common::read(&tree.build(Format::of(Path::new("out.RBXL")).unwrap()).unwrap());
    assert_eq!(built.descendants().count(), dom.descendants().count() - 1, "all but the token's storage");
    assert!(built.descendants().all(|i| attribute(&built, i.referent(), ID_ATTRIBUTE).is_none()));
    let xml = tree.build(Format::Rbxlx).unwrap();
    assert!(xml.starts_with(b"<roblox"), "{}", String::from_utf8_lossy(&xml[..40]));
    assert!(tree.build(Format::Rbxm).is_err());
}

#[test]
fn fresh_studios_default_to_voxel_without_overriding_project_lighting() {
    use rbx_dom_weak::types::Enum;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    for (lighting, expected) in [
        (None, 1),
        (Some(serde_json::json!({"Brightness": 3})), 1),
        (Some(serde_json::json!({"Technology": "Future"})), 4),
    ] {
        let mut tree = serde_json::json!({"$className":"DataModel"});
        if let Some(properties) = &lighting {
            tree["Lighting"] = serde_json::json!({"$className":"Lighting", "$properties":properties});
        }
        write(&project, &serde_json::json!({"name":"MyGame","tree":tree}).to_string());
        let tree = open(dir.path());
        let dom = common::read(&tree.place_file(&[]).unwrap());
        let mut services = dom.descendants().filter(|i| i.class == "Lighting");
        let service = services.next().unwrap();
        assert!(services.next().is_none());
        assert_eq!(service.properties.get(&"Technology".into()), Some(&Variant::Enum(Enum::from_u32(expected))));
        if lighting.is_none() {
            let exported = common::read(&tree.build(Format::Rbxl).unwrap());
            assert!(!exported.descendants().any(|i| i.class == "Lighting"));
        }
    }
}

#[test]
fn place_files_build_over_a_base_place_as_rojo_serves() {
    use rbx_dom_weak::InstanceBuilder;
    use rbx_dom_weak::types::{Attributes, Ref, Tags};
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/shared")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/server")).unwrap();
    write(&dir.path().join("src/shared/Util.luau"), "return 1");
    write(&dir.path().join("src/server/Main.server.luau"), "print(1)");
    write(&dir.path().join("src/Hud.luau"), "return 2");
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel",
        "ReplicatedStorage": {"$className": "ReplicatedStorage", "Shared": {"$path": "src/shared"}},
        "ServerScriptService": {"$className": "ServerScriptService", "$path": "src/server"},
        "StarterGui": {"$className": "StarterGui", "HUD": {"$className": "ScreenGui",
            "$ignoreUnknownInstances": true, "$properties": {"DisplayOrder": 5}, "Main": {"$path": "src/Hud.luau"}}},
        "Workspace": {"$className": "Workspace", "$properties": {"Gravity": 100}}}}"#;
    write(&dir.path().join("default.project.json"), project);
    let tree = open(dir.path());

    // The published place: a map, Studio-made UI, an old copy of the files with references into
    // it, a stale id and token.
    let marked = |key: &str, value: &str| {
        let mut attributes = Attributes::new();
        attributes.insert(key.into(), Variant::String(value.into()));
        attributes
    };
    let mut base = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = base.root_ref();
    let folder = |name: &str| InstanceBuilder::new("Folder").with_name(name);
    let workspace = InstanceBuilder::new("Workspace").with_name("Workspace").with_property("Gravity", 196.2f32);
    let workspace = base.insert(root, workspace.with_property("Attributes", marked(ID_ATTRIBUTE, "stale")));
    let map = base.insert(workspace, InstanceBuilder::new("Model").with_name("Map"));
    base.insert(workspace, InstanceBuilder::new("Terrain").with_name("Terrain"));
    base.insert(workspace, InstanceBuilder::new("ObjectValue").with_name("Spawn").with_property("Value", map));
    let storage = base.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"));
    let shared = base.insert(storage, folder("Shared").with_child(folder("Old")));
    let util = InstanceBuilder::new("ModuleScript").with_name("Util");
    let util = util.with_property("Source", Variant::String("return 0".into()));
    let util = base.insert(shared, util.with_property("Attributes", marked("Stale", "yes")));
    let gui = base.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui"));
    let hud = InstanceBuilder::new("ScreenGui").with_name("HUD").with_property("ResetOnSpawn", false);
    let hud = hud.with_property("DisplayOrder", 1i32).with_property("Attributes", marked("Theme", "dark"));
    let hud = base.insert(gui, hud.with_property("Tags", Tags::from(vec!["UI".to_string()])));
    base.insert(hud, InstanceBuilder::new("Frame").with_name("Panel"));
    let link = |name: &str, to: Ref| InstanceBuilder::new("ObjectValue").with_name(name).with_property("Value", to);
    base.insert(storage, folder("StudioUI").with_child(link("ToUtil", util)).with_child(link("ToHud", hud)));
    let scripts = base.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
    base.insert(scripts, InstanceBuilder::new("Script").with_name("Old"));
    base.insert(root, InstanceBuilder::new("Lighting").with_name("Lighting").with_property("Brightness", 3f32));
    let server = InstanceBuilder::new("ServerStorage").with_name("ServerStorage");
    base.insert(root, server.with_property("Attributes", marked("HangarToken", "old")));
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &base, base.root().children()).unwrap();

    let dom = common::read(&tree.place_file_over(Some(&bytes), &[("HangarToken", "abc")]).unwrap());
    let child = |parent: Ref, name: &str| -> Option<Ref> {
        let children = dom.get_by_ref(parent).unwrap().children();
        children.iter().copied().find(|r| dom.get_by_ref(*r).unwrap().name == name)
    };
    let names = |parent: Ref| -> Vec<String> {
        let children = dom.get_by_ref(parent).unwrap().children();
        let mut names: Vec<String> = children.iter().map(|r| dom.get_by_ref(*r).unwrap().name.clone()).collect();
        names.sort();
        names
    };
    let property = |r: Ref, key: &str| dom.get_by_ref(r).unwrap().properties.get(&key.into()).cloned();
    let root = dom.root_ref();
    let kinds = ["Lighting", "ReplicatedStorage", "ServerScriptService", "ServerStorage", "StarterGui", "Workspace"];
    assert_eq!(names(root), kinds);

    // Workspace keeps its map and Terrain, takes the files' properties and its id.
    let workspace = child(root, "Workspace").unwrap();
    assert_eq!(names(workspace), ["Map", "Spawn", "Terrain"]);
    assert_eq!(property(workspace, "Gravity"), Some(Variant::Float32(100.0)));
    assert_eq!(attribute(&dom, workspace, ID_ATTRIBUTE), Some(Variant::String(id(&tree, "Workspace"))));
    let map = child(workspace, "Map").unwrap();
    assert_eq!(property(child(workspace, "Spawn").unwrap(), "Value"), Some(Variant::Ref(map)));
    assert_eq!(attribute(&dom, map, ID_ATTRIBUTE), None);

    // What the files own is the files': Shared and ServerScriptService hold only theirs.
    let storage = child(root, "ReplicatedStorage").unwrap();
    assert_eq!(names(storage), ["Shared", "StudioUI"]);
    let shared = child(storage, "Shared").unwrap();
    assert_eq!(names(shared), ["Util"]);
    let util = child(shared, "Util").unwrap();
    assert_eq!(attribute(&dom, util, ID_ATTRIBUTE), Some(Variant::String(id(&tree, UTIL))));
    assert_eq!(names(child(root, "ServerScriptService").unwrap()), ["Main"]);
    // An instance the files own is exactly theirs, but stays the same instance, so a reference into
    // it from the rest of the place still points at it.
    assert_eq!(property(util, "Source"), Some(Variant::String("return 1".into())));
    assert_eq!(attribute(&dom, util, "Stale"), None);
    let studio_ui = child(storage, "StudioUI").unwrap();
    assert_eq!(property(child(studio_ui, "ToUtil").unwrap(), "Value"), Some(Variant::Ref(util)));

    // One with $ignoreUnknownInstances is shared: it keeps its own properties, attributes, tags and
    // children beside the files', and references to it.
    let hud = child(child(root, "StarterGui").unwrap(), "HUD").unwrap();
    assert_eq!(property(child(studio_ui, "ToHud").unwrap(), "Value"), Some(Variant::Ref(hud)));
    assert_eq!(names(hud), ["Main", "Panel"]);
    assert_eq!(property(hud, "DisplayOrder"), Some(Variant::Int32(5)));
    assert_eq!(property(hud, "ResetOnSpawn"), Some(Variant::Bool(false)));
    assert_eq!(property(hud, "Tags"), Some(Variant::Tags(Tags::from(vec!["UI".to_string()]))));
    assert_eq!(attribute(&dom, hud, "Theme"), Some(Variant::String("dark".into())));
    assert_eq!(attribute(&dom, hud, ID_ATTRIBUTE), Some(Variant::String(id(&tree, "StarterGui/HUD"))));

    // The rest of the place is as it was, with this Studio's token.
    assert_eq!(property(child(root, "Lighting").unwrap(), "Brightness"), Some(Variant::Float32(3.0)));
    assert_eq!(property(child(root, "Lighting").unwrap(), "Technology"), None);
    let server = child(root, "ServerStorage").unwrap();
    assert_eq!(attribute(&dom, server, "HangarToken"), Some(Variant::String("abc".into())));
}

#[test]
fn script_models_hold_a_script_and_its_children() {
    let model =
        hangar_sync::script_model(("Script", "HangarBridge", "print(1)"), &[("ModuleScript", "Sync", "return {}")]);
    let dom = common::read(&model);
    let script = dom.get_by_ref(dom.root().children()[0]).unwrap();
    assert_eq!((script.name.as_str(), script.class.as_str()), ("HangarBridge", "Script"));
    assert_eq!(script.properties.get(&"Source".into()), Some(&Variant::String("print(1)".into())));
    let module = dom.get_by_ref(script.children()[0]).unwrap();
    assert_eq!((module.name.as_str(), module.class.as_str()), ("Sync", "ModuleScript"));
    assert_eq!(module.properties.get(&"Source".into()), Some(&Variant::String("return {}".into())));
}

#[test]
fn watched_roots_cover_projects_and_paths() {
    let dir = common::fixture("place");
    let roots = open(&dir).watched_roots();
    let absolute = |rel: &str| std::path::absolute(dir.join(rel)).unwrap();
    for expected in ["default.project.json", "src/shared", "lib", "lib/default.project.json", "lib/src"] {
        assert!(roots.contains(&absolute(expected)), "{expected} in {roots:?}");
    }
    let _: Vec<PathBuf> = roots;
}

#[test]
fn terrain_material_colors_come_from_the_project_file() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let with = |grass: &str| {
        format!(
            r#"{{"name": "Game", "tree": {{"$className": "DataModel", "Workspace": {{"$className": "Workspace",
                "Terrain": {{"$properties": {{"MaterialColors": {{"Grass": {grass}}}}}}}}}}}}}"#
        )
    };
    write(&project, &with("[10, 20, 30]"));
    let mut tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    // Built into the place: Terrain is inferred under Workspace, with the colors.
    let dom = common::read(&tree.place_file(&[]).unwrap());
    let terrain = dom.descendants().find(|i| i.class == "Terrain").expect("a Terrain");
    let Some(Variant::MaterialColors(colors)) = terrain.properties.get(&"MaterialColors".into()) else { panic!() };
    let grass = rbx_dom_weak::types::TerrainMaterials::Grass;
    assert_eq!(colors.get_color(grass), rbx_dom_weak::types::Color3uint8::new(10, 20, 30));

    // A change goes to Studio as every material's color, apart from the model.
    write(&project, &with("[1, 2, 3]"));
    let patch = tree.refresh(std::slice::from_ref(&project)).unwrap();
    let update = &patch.updated[0];
    assert_eq!(update.id, id(&tree, "Workspace/Terrain"));
    assert!(update.model.is_none());
    let sent = update.material_colors.as_ref().unwrap();
    assert_eq!(sent["Grass"], serde_json::json!([1, 2, 3]));
    assert!(sent["Mud"].is_array(), "defaults are named too: {sent}");
    assert_eq!(patch.to_json()["updated"][0]["materialColors"], *sent);

    // Once the files stop setting them, Studio keeps its colors, as any shared property.
    let bare = r#"{"name": "Game", "tree": {"$className": "DataModel", "Workspace": {"$className": "Workspace",
        "Terrain": {}}}}"#;
    write(&project, bare);
    let patch = tree.refresh(std::slice::from_ref(&project));
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    assert!(patch.is_none(), "{patch:?}");
}

#[test]
fn a_file_names_the_instances_it_makes() {
    let (dir, tree) = open_fixture("place");
    assert_eq!(tree.made_from(&dir.path().join("src/shared/Util.luau")), vec![id(&tree, UTIL)]);
    assert_eq!(tree.made_from(&dir.path().join("src/shared")), vec![id(&tree, "ReplicatedStorage/Shared")]);
    assert!(tree.made_from(&dir.path().join("src/missing.luau")).is_empty());
}

#[test]
fn file_lookups_follow_both_mounts_and_only_the_outermost_instance_of_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let file = dir.path().join("Map.model.json");
    write(&file, r#"{"className":"Model","children":[{"name":"Part","className":"Part"}]}"#);
    let text = r#"{"name":"Game","tree":{"$className":"DataModel","Workspace":{
        "A":{"$path":"Map.model.json"},"B":{"$path":"Map.model.json"}}}}"#;
    write(&project, text);
    let mut tree = open(dir.path());
    let a = id(&tree, "Workspace/A");
    let b = id(&tree, "Workspace/B");
    assert_eq!(tree.made_from(&file), [a.as_str(), b.as_str()]);
    assert_eq!(tree.instance_path(&b).as_deref(), Some("Workspace/B"));
    let other = dir.path().join("Copy.model.json");
    std::fs::copy(&file, &other).unwrap();
    write(&project, &text.replacen("Map.model.json", "Copy.model.json", 1));
    assert!(tree.refresh(&[project, other.clone()]).is_none());
    assert_eq!(tree.made_from(&file), [b]);
    assert_eq!(tree.made_from(&other), [a]);
}

#[test]
fn duplicate_ids_survive_content_edits_and_clear_when_the_id_changes() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let script = dir.path().join("Main.luau");
    let text = r#"{"name":"Game","tree":{"$className":"Folder","A":{"$className":"Folder","$id":"same"},
        "B":{"$path":"Main.luau","$id":"same"}}}"#;
    write(&project, text);
    write(&script, "return 1");
    let mut tree = open(dir.path());
    let errors = tree.errors();
    assert_eq!(errors.len(), 2);
    write(&script, "return 2");
    tree.refresh(&[script]).unwrap();
    assert_eq!(tree.errors(), errors);
    write(&project, &text.replacen("same", "other", 1));
    tree.refresh(&[project]);
    assert!(tree.errors().is_empty());
}

#[test]
fn a_service_folder_meta_file_without_its_class_says_what_to_add() {
    let dir = common::scratch("place");
    let meta = dir.path().join("src/server/init.meta.json");
    write(&meta, r#"{"properties": {"LoadStringEnabled": true}}"#);
    let errors = open(dir.path()).errors();
    let [error] = &errors[..] else { panic!("one error: {errors:?}") };
    assert!(error.message.contains(r#"add "className": "ServerScriptService""#), "{}", error.message);
}

/// The references a patch sets, as (id, property, target).
fn refs(patch: &Patch) -> Vec<(String, String, Option<String>)> {
    patch.refs.iter().map(|r| (r.id.clone(), r.property.clone(), r.target.clone())).collect()
}

#[test]
fn rojo_references_travel_beside_the_models() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let with = |target: &str, extra: &str| {
        format!(
            r#"{{"name": "Game", "tree": {{"$className": "DataModel", "Workspace": {{
                "A": {{"$className": "Part", "$id": "a"}}, "B": {{"$className": "Part", "$id": "b"}}, {extra}
                "Value": {{"$className": "ObjectValue", "$attributes": {{"Rojo_Target_Value": "{target}"}}}}}}}}}}"#
        )
    };
    write(&project, &with("a", ""));
    let mut tree = Tree::open(&project).unwrap();
    // Value retargeted, and a new C pointing outside itself.
    let added = r#""C": {"$className": "ObjectValue", "$attributes": {"Rojo_Target_Value": "a"}},"#;
    write(&project, &with("b", added));
    let patch = tree.refresh(std::slice::from_ref(&project)).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let at = |path: &str| id(&tree, path);
    let set = refs(&patch);
    assert!(set.contains(&(at("Workspace/Value"), "Value".into(), Some(at("Workspace/B")))), "{set:?}");
    assert!(set.contains(&(at("Workspace/C"), "Value".into(), Some(at("Workspace/A")))), "{set:?}");
    assert_eq!(set.len(), 2, "{set:?}");

    // Use files sets those of what it updates, and those into what it adds from outside.
    let use_files = |updated: &[&str], added: &[&str]| {
        let ids = |paths: &[&str]| paths.iter().map(|path| at(path)).collect::<Vec<_>>();
        let set = tree.use_files_refs(&ids(updated), &ids(added));
        set.iter().map(|r| (r.id.clone(), r.property.clone(), r.target.clone())).collect::<Vec<_>>()
    };
    let value = |from: &str, to: &str| (at(from), "Value".to_string(), Some(at(to)));
    assert_eq!(use_files(&["Workspace/Value"], &[]), [value("Workspace/Value", "Workspace/B")]);
    assert_eq!(use_files(&[], &["Workspace/A"]), [value("Workspace/C", "Workspace/A")]);
    assert_eq!(use_files(&[], &["Workspace/C"]), [value("Workspace/C", "Workspace/A")]);
}

/// A Car model file: a Chassis (red with `red`) holding a Joint welded to it, the Car's
/// PrimaryPart; with `wheel`, a Wheel with its own Weld to the Chassis, and the Joint's Part1.
fn car(wheel: bool, red: bool) -> Vec<u8> {
    use rbx_dom_weak::InstanceBuilder;
    use rbx_dom_weak::types::Color3;
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let car = dom.insert(root, InstanceBuilder::new("Model").with_name("Car"));
    let mut chassis = InstanceBuilder::new("Part").with_name("Chassis");
    if red {
        chassis = chassis.with_property("Color", Color3::new(1.0, 0.0, 0.0));
    }
    let chassis = dom.insert(car, chassis);
    let joint =
        dom.insert(chassis, InstanceBuilder::new("WeldConstraint").with_name("Joint").with_property("Part0", chassis));
    dom.get_by_ref_mut(car).unwrap().properties.insert("PrimaryPart".into(), Variant::Ref(chassis));
    if wheel {
        let wheel = dom.insert(car, InstanceBuilder::new("Part").with_name("Wheel"));
        dom.insert(wheel, InstanceBuilder::new("WeldConstraint").with_name("Weld").with_property("Part0", chassis));
        dom.get_by_ref_mut(joint).unwrap().properties.insert("Part1".into(), Variant::Ref(wheel));
    }
    let mut out = Vec::new();
    rbx_binary::to_writer(&mut out, &dom, &[car]).unwrap();
    out
}

#[test]
fn model_file_references_reach_new_and_replaced_instances() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(
        &project,
        r#"{"name": "Game", "tree": {"$className": "DataModel", "Workspace": {"Car": {"$path": "Car.rbxm"}}}}"#,
    );
    let model = dir.path().join("Car.rbxm");
    std::fs::write(&model, car(false, false)).unwrap();
    let mut tree = Tree::open(&project).unwrap();
    // A new Wheel welded to the Chassis, and the Joint pointed at it: neither travels in a model.
    std::fs::write(&model, car(true, false)).unwrap();
    let patch = tree.refresh(std::slice::from_ref(&model)).unwrap();
    let at = |path: &str| id(&tree, path);
    let chassis = Some(at("Workspace/Car/Chassis"));
    let set = refs(&patch);
    assert!(set.contains(&(at("Workspace/Car/Wheel/Weld"), "Part0".into(), chassis.clone())), "{set:?}");
    assert!(set.contains(&(at("Workspace/Car/Chassis/Joint"), "Part1".into(), Some(at("Workspace/Car/Wheel")))));
    assert_eq!(set.len(), 2, "{set:?}");
    // The Chassis's model is sent, so what points at it is set again, in case Studio replaced it.
    std::fs::write(&model, car(true, true)).unwrap();
    let patch = tree.refresh(std::slice::from_ref(&model)).unwrap();
    let at = |path: &str| id(&tree, path);
    let set = refs(&patch);
    for (referrer, property) in [("Workspace/Car", "PrimaryPart"), ("Workspace/Car/Chassis/Joint", "Part0")] {
        assert!(set.contains(&(at(referrer), property.into(), chassis.clone())), "{referrer}: {set:?}");
    }
    assert!(set.contains(&(at("Workspace/Car/Wheel/Weld"), "Part0".into(), chassis.clone())), "{set:?}");
}

#[test]
fn a_model_file_child_without_a_name_is_named_after_its_class() {
    // As Rojo names it; the file used to fail whole.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{"name": "Game", "tree": {"$className": "Folder", "Src": {"$path": "src"}}}"#);
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let model =
        r#"{"className": "Model", "children": [{"className": "Humanoid"}, {"name": "Head", "className": "Part"}]}"#;
    write(&dir.path().join("src/Npc.model.json"), model);
    let tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    assert!(has(&tree, "Src/Npc/Humanoid") && has(&tree, "Src/Npc/Head"));
}

#[test]
fn a_model_files_id_is_what_rojo_references_point_at() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(
        &project,
        r#"{"name": "Game", "tree": {"$className": "Folder", "Src": {"$path": "src"},
            "Link": {"$className": "ObjectValue", "$attributes": {"Rojo_Target_Value": "door"}}}}"#,
    );
    std::fs::create_dir(dir.path().join("src")).unwrap();
    write(&dir.path().join("src/Door.model.json"), r#"{"className": "Part", "id": "door"}"#);
    let tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let dom = common::read(&tree.build(Format::Rbxm).unwrap());
    let door = dom.descendants().find(|i| i.name == "Door").unwrap().referent();
    let link = dom.descendants().find(|i| i.name == "Link").unwrap();
    assert_eq!(link.properties.get(&"Value".into()), Some(&Variant::Ref(door)));
}

#[test]
fn a_csv_leaves_out_rows_without_a_key_or_source_and_unnamed_columns_as_rojo_does() {
    // A spreadsheet's export often ends in rows of bare commas, or a trailing comma on each line.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{"name": "Game", "tree": {"$className": "Folder", "Src": {"$path": "src"}}}"#);
    std::fs::create_dir(dir.path().join("src")).unwrap();
    write(&dir.path().join("src/Strings.csv"), "Key,Source,Context,Example,de,\nHi,Hello,,,Hallo,x\n,,,,Nur,\n,,,,,\n");
    let tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let dom = common::read(&tree.build(Format::Rbxm).unwrap());
    let table = dom.descendants().find(|i| i.name == "Strings").unwrap();
    let contents = match table.properties.get(&"Contents".into()) {
        Some(Variant::String(contents)) => contents.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(contents, r#"[{"key":"Hi","source":"Hello","values":{"de":"Hallo"}}]"#);
}

#[test]
fn an_xml_build_keeps_properties_newer_than_hangar() {
    // An .rbxmx a newer Studio saved keeps properties Hangar's reflection database lacks: read in
    // and written out again by an .rbxmx build, as a binary build does.
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{"name": "Door", "tree": {"$path": "Door.rbxmx"}}"#);
    let model = r#"<roblox version="4"><Item class="Part" referent="RBX0"><Properties>
        <string name="Name">Door</string><string name="FutureHangarProperty">kept</string>
        </Properties></Item></roblox>"#;
    write(&dir.path().join("Door.rbxmx"), model);
    let tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let xml = String::from_utf8(tree.build(Format::Rbxmx).unwrap()).unwrap();
    assert!(xml.contains("FutureHangarProperty"), "{xml}");
}

#[test]
fn rojo_jsonc_files_load_like_their_json_ones() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{"name": "Game", "tree": {"$className": "Folder", "Src": {"$path": "src"}}}"#);
    std::fs::create_dir(dir.path().join("src")).unwrap();
    write(&dir.path().join("src/Door.model.jsonc"), "// a door\n{\"className\": \"Part\"}");
    write(&dir.path().join("src/Config.jsonc"), "{ \"speed\": 2, /* fast */ }");
    write(&dir.path().join("src/Config.meta.jsonc"), "{ \"attributes\": { \"Tuned\": true } }");
    let tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    let hydrated = tree.hydrate();
    let children = hydrated["children"][0]["children"].as_array().unwrap();
    let class = |name: &str| children.iter().find(|c| c["name"] == name).map(|c| c["className"].clone());
    assert_eq!(class("Door"), Some(Value::from("Part")));
    assert_eq!(class("Config"), Some(Value::from("ModuleScript")));
    let dom = common::read(&tree.build(Format::Rbxm).unwrap());
    let config = dom.descendants().find(|i| i.name == "Config").unwrap().referent();
    assert_eq!(attribute(&dom, config, "Tuned"), Some(Variant::Bool(true)));
}

#[test]
fn argon_sync_rules_map_to_middleware_and_skip_what_has_none() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    let project = dir.path().join("default.project.json");
    let rules = r#"[
        { "type": "StringValue", "pattern": "*.notes", "suffix": ".notes", "exclude": ["src/Draft.notes"] },
        { "type": "MsgpackModule", "pattern": "*.msgpack" },
        { "type": "RichStringValue", "pattern": "*.md" },
        { "type": "InstanceData", "pattern": "*.data.json", "childPattern": ".data.json" },
        { "type": "ServerScript", "childPattern": "main.server.luau" },
        { "type": "RbxmModel", "pattern": "*.rbxm", "childPattern": "init.rbxm" }
    ]"#;
    write(&project, &format!(r#"{{ "name": "MyGame", "syncRules": {rules}, "tree": {{ "$path": "src" }} }}"#));
    write(&dir.path().join("src/Readme.notes"), "hi");
    write(&dir.path().join("src/Draft.notes"), "later");
    // A childPattern makes its file the folder's init, with the folder's meta file and children.
    std::fs::create_dir_all(dir.path().join("src/Door")).unwrap();
    write(&dir.path().join("src/Door/main.server.luau"), "print(1)");
    write(&dir.path().join("src/Door/init.meta.json"), r#"{ "attributes": { "Open": true } }"#);
    write(&dir.path().join("src/Door/Hinge.luau"), "return 1");
    // Argon's own types: MessagePack, Markdown, and InstanceData files beside a file and in a folder.
    std::fs::write(dir.path().join("src/Stats.msgpack"), [0x82, 0xa2, b'h', b'p', 0x64, 0x01, 0xc3]).unwrap();
    write(&dir.path().join("src/Guide.md"), "# Guide\n\nRead **this** & `that`.\n\n- one\n- two\n");
    write(&dir.path().join("src/Door/Hinge.data.json"), r#"{ "attributes": { "Oiled": true }, "tags": ["Metal"] }"#);
    std::fs::create_dir_all(dir.path().join("src/Props")).unwrap();
    write(&dir.path().join("src/Props/.data.json"), r#"{ "className": "Model" }"#);
    let tree = Tree::open(&project).unwrap();
    assert!(has(&tree, "Readme") && !has(&tree, "Draft"), "{}", tree.hydrate());
    assert!(has(&tree, "Door/Hinge") && !has(&tree, "Door/main"), "{}", tree.hydrate());
    let door = id(&tree, "Door");
    assert_eq!(tree.owner(&door), Some(dir.path().join("src/Door/main.server.luau").as_path()));
    assert_eq!(tree.made_from(&dir.path().join("src/Door")), vec![door]);
    let dom = common::read(&tree.build(Format::Rbxm).unwrap());
    let door = dom.descendants().find(|i| i.name == "Door").unwrap();
    assert_eq!((door.class.as_str(), attribute(&dom, door.referent(), "Open")), ("Script", Some(Variant::Bool(true))));
    let find = |name: &str| dom.descendants().find(|i| i.name == name).unwrap();
    let prop = |name: &str, key: &str| find(name).properties.get(&key.into()).cloned();
    let stats = "return {\n\thp = 100,\n\t[1] = true,\n}";
    assert_eq!((find("Stats").class.as_str(), prop("Stats", "Source")), ("ModuleScript", Some(stats.into())));
    let (mono, dot) = ("<font family='rbxasset://fonts/families/RobotoMono.json'>", "<b>\u{2022}</b>");
    let guide = format!("<b>Guide</b>\n\nRead <b>this</b> &amp; {mono}that</font>.\n\n{dot} one\n{dot} two");
    assert_eq!((find("Guide").class.as_str(), prop("Guide", "Value")), ("StringValue", Some(guide.into())));
    assert_eq!(attribute(&dom, find("Hinge").referent(), "Oiled"), Some(Variant::Bool(true)));
    assert_eq!(prop("Hinge", "Tags"), Some(Variant::Tags(vec!["Metal".to_string()].into())));
    assert_eq!(find("Props").class.as_str(), "Model");
    assert!(!has(&tree, "Door/Hinge.data") && !has(&tree, "Props/.data"), "{}", tree.hydrate());
    // A model has no init file, so a childPattern for one skips the rule.
    let errors = tree.errors();
    assert!(errors.len() == 1 && errors[0].message.contains("childPattern for rbxm"), "{errors:?}");

    // Argon reads the same rules alone: they replace its built-ins, so nothing makes Hinge.luau a
    // script. It also makes a folder with an init.rbxm that model, so no rule is skipped.
    let argon = Tree::open_as(&project, Dialect::Argon).unwrap();
    assert!(has(&argon, "Readme") && !has(&argon, "Door/Hinge"), "{}", argon.hydrate());
    assert!(argon.errors().is_empty(), "{:?}", argon.errors());

    // Without syncRules Argon's built-ins apply, not Rojo's: Markdown, legacy `.src` inits, no
    // `.local` form, originalName, and a project node's `$tags`.
    let root = r#"{ "$className": "Folder", "Src": { "$path": "src", "$tags": ["Synced"] } }"#;
    write(&project, &format!(r#"{{ "name": "MyGame", "tree": {root} }}"#));
    write(&dir.path().join("src/Lamp.local.luau"), "return 1");
    std::fs::create_dir_all(dir.path().join("src/Pack")).unwrap();
    write(&dir.path().join("src/Pack/.src.luau"), "return 2");
    write(&dir.path().join("src/Pack/.data.json"), r#"{ "originalName": "Pack?" }"#);
    let argon = Tree::open_as(&project, Dialect::Argon).unwrap();
    for path in ["Src/Guide", "Src/Stats", "Src/Door/main", "Src/Door/Hinge", "Src/Lamp.local", "Src/Pack?"] {
        assert!(has(&argon, path), "{path}: {}", argon.hydrate());
    }
    assert!(!has(&argon, "Src/Readme") && !has(&argon, "Src/Pack?/.src"), "{}", argon.hydrate());
    let dom = common::read(&argon.build(Format::Rbxm).unwrap());
    let find = |name: &str| dom.descendants().find(|i| i.name == name).unwrap();
    assert_eq!((find("Pack?").class.as_str(), find("Lamp.local").class.as_str()), ("ModuleScript", "ModuleScript"));
    let tags = find("Src").properties.get(&"Tags".into()).cloned();
    assert_eq!(tags, Some(Variant::Tags(vec!["Synced".to_string()].into())));
    // Rojo's rules read it everywhere else: Rojo places, and Hangar ones whose toolchain lists no
    // Argon (`hangar_server::hangar_dialect`).
    let rojo = Tree::open(&project).unwrap();
    assert!(!has(&rojo, "Src/Guide") && has(&rojo, "Src/Lamp") && !has(&rojo, "Src/Pack?"), "{}", rojo.hydrate());
}

#[test]
fn a_bad_model_json_value_fails_the_file_under_rojo_and_only_itself_under_argon() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{ "name": "MyGame", "tree": { "$path": "src" } }"#);
    let lamp = r#"{ "className": "Part", "properties": { "Anchored": true, "Size": "big" },
        "children": [{ "name": "Bulb", "className": "PointLight", "properties": { "Brightness": "x", "Range": 12 } }] }"#;
    write(&dir.path().join("src/Lamp.model.json"), lamp);
    let rojo = Tree::open(&project).unwrap();
    assert!(!has(&rojo, "Lamp"), "{}", rojo.hydrate());
    assert_eq!(rojo.errors().len(), 1, "{:?}", rojo.errors());
    let argon = Tree::open_as(&project, Dialect::Argon).unwrap();
    let errors: Vec<String> = argon.errors().into_iter().map(|e| e.message).collect();
    let listed = |what: &str| errors.iter().any(|e| e.contains(what));
    assert!(errors.len() == 2 && listed("Part.Size") && listed("Bulb: PointLight.Brightness"), "{errors:?}");
    let dom = common::read(&argon.build(Format::Rbxm).unwrap());
    let prop = |name: &str, key: &str| {
        dom.descendants().find(|i| i.name == name).unwrap().properties.get(&key.into()).cloned()
    };
    assert_eq!((prop("Lamp", "Anchored"), prop("Bulb", "Range")), (Some(true.into()), Some(12.0f32.into())));
}

#[test]
fn empty_json_files_make_nothing_and_set_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{ "name": "MyGame", "tree": { "$path": "src" } }"#);
    write(&dir.path().join("src/Lamp.model.json"), "");
    write(&dir.path().join("src/Config.json"), "  \n");
    write(&dir.path().join("src/Door.luau"), "return 1");
    write(&dir.path().join("src/Door.meta.json"), "\n");
    for tree in [Tree::open(&project).unwrap(), Tree::open_as(&project, Dialect::Argon).unwrap()] {
        assert!(tree.errors().is_empty(), "{:?}", tree.errors());
        assert!(!has(&tree, "Lamp") && !has(&tree, "Config") && has(&tree, "Door"), "{}", tree.hydrate());
    }
    // One that gains a value makes its instance.
    let mut tree = Tree::open(&project).unwrap();
    let lamp = dir.path().join("src/Lamp.model.json");
    write(&lamp, r#"{ "className": "Part" }"#);
    tree.refresh(&[lamp]).unwrap();
    assert!(has(&tree, "Lamp"), "{}", tree.hydrate());
}

#[test]
fn argon_model_json_takes_tags_pascal_attributes_and_no_class_as_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let project = dir.path().join("default.project.json");
    write(&project, r#"{ "name": "MyGame", "tree": { "$path": "src" } }"#);
    let crate_json = r#"{ "tags": ["Loot"], "Attributes": { "Weight": 3 },
        "children": [{ "name": "Lid", "className": "Part" }] }"#;
    write(&dir.path().join("src/Crate.model.json"), crate_json);
    let argon = Tree::open_as(&project, Dialect::Argon).unwrap();
    assert!(argon.errors().is_empty(), "{:?}", argon.errors());
    let dom = common::read(&argon.build(Format::Rbxm).unwrap());
    let found = dom.descendants().find(|i| i.name == "Crate").unwrap();
    assert_eq!(found.class.as_str(), "Folder");
    assert_eq!(found.properties.get(&"Tags".into()), Some(&Variant::Tags(vec!["Loot".to_string()].into())));
    assert_eq!(attribute(&dom, found.referent(), "Weight"), Some(Variant::Float64(3.0)));
    // Rojo's rules need a className, as `rojo build` does.
    let rojo = Tree::open(&project).unwrap();
    assert!(!has(&rojo, "Crate") && rojo.errors().len() == 1, "{:?}", rojo.errors());
}

#[test]
fn an_unnamed_jsonc_default_project_is_named_after_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("MyGame");
    std::fs::create_dir_all(folder.join("lib")).unwrap();
    let project = folder.join("default.project.jsonc");
    let root = r#"// No name, as Rojo allows
{ "tree": { "$className": "Folder", "Lib": { "$path": "lib" } } }"#;
    write(&project, root);
    let nested = r#"{ "tree": { "$className": "Folder", "Inner": { "$className": "Folder" } } }"#;
    write(&folder.join("lib/default.project.jsonc"), nested);
    let tree = Tree::open(&project).unwrap();
    assert!(tree.errors().is_empty(), "{:?}", tree.errors());
    assert_eq!(hangar_sync::project_info(&project).unwrap().name, "MyGame");
    let map = tree.sourcemap(true);
    assert_eq!(map["name"], "MyGame");
    assert_eq!(map["children"][0]["children"][0]["name"], "Inner", "the folder's own default project: {map}");
}

#[test]
fn editing_a_jsonc_project_file_rebuilds_what_its_rules_made() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    write(&dir.path().join("src/Input.client.luau"), "print(1)");
    let project = dir.path().join("default.project.jsonc");
    write(&project, r#"{ "name": "MyGame", "tree": { "$path": "src" } }"#);
    let mut tree = Tree::open(&project).unwrap();
    let class = |tree: &Tree| tree.hydrate()["children"][0]["className"].clone();
    assert_eq!(class(&tree), "LocalScript");
    write(&project, r#"{ "name": "MyGame", "emitLegacyScripts": false, "tree": { "$path": "src" } }"#);
    assert!(tree.refresh(std::slice::from_ref(&project)).is_some());
    assert_eq!(class(&tree), "Script");
}

/// A hydrate or sourcemap tree as one line per node (its path and every field but children), so a
/// difference shows as the first line apart instead of two whole trees.
fn lines(node: &Value, at: &str, out: &mut Vec<String>) {
    let here = format!("{at}/{}", node["name"].as_str().unwrap_or_default());
    let mut fields = node.as_object().cloned().unwrap_or_default();
    fields.remove("children");
    out.push(format!("{here} {}", Value::Object(fields)));
    for child in node["children"].as_array().into_iter().flatten() {
        lines(child, &here, out);
    }
}

fn assert_same_tree(a: &Value, b: &Value, context: &str) {
    let (mut x, mut y) = (Vec::new(), Vec::new());
    lines(a, "", &mut x);
    lines(b, "", &mut y);
    if let Some(at) = (0..x.len().max(y.len())).find(|&i| x.get(i) != y.get(i)) {
        panic!("{context}: incremental {:?}, fresh {:?}", x.get(at), y.get(at));
    }
}

/// Every id in a hydrate tree.
fn ids(node: &Value, out: &mut std::collections::HashSet<String>) {
    if let Some(id) = node["id"].as_str() {
        out.insert(id.to_string());
    }
    for child in node["children"].as_array().into_iter().flatten() {
        ids(child, out);
    }
}

#[test]
fn incremental_refreshes_match_a_fresh_load_through_random_churn() {
    // Each refresh reuses what it can (cached files, kept subtrees, the diff's shortcuts); after any
    // mix of edits, creations, deletions, renames and meta files it must hold what a fresh load of
    // the same files holds, and its patch must name only ids that exist.
    let dir = common::scratch("place");
    let root = dir.path().to_path_buf();
    let mut tree = open(&root);
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut pick = move |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    let dirs = ["src/shared", "src/server", "src/shared/Gen"];
    // Same names under several extensions make siblings that share a name, or a name and a class.
    let names = ["A", "B", "Util", "Main"];
    let kinds = [".luau", ".lua", ".server.luau", ".client.luau"];
    let files_in = |dir: &Path| -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && !p.to_string_lossy().ends_with(".project.json"))
            .collect();
        files.sort();
        files
    };
    for step in 0..300 {
        let mut changed = Vec::new();
        for _ in 0..1 + pick(3) {
            let folder = root.join(dirs[pick(dirs.len())]);
            let existing = files_in(&folder);
            match pick(6) {
                0 | 1 => {
                    // Rewrite a script there, or make a new one. Only scripts: a file that stops
                    // parsing keeps its last good content, which a fresh load cannot know.
                    let script = |p: &&PathBuf| [".luau", ".lua"].iter().any(|ext| p.to_string_lossy().ends_with(ext));
                    let path = match existing.iter().filter(script).count() {
                        n if n > 0 && pick(2) == 0 => existing.iter().filter(script).nth(pick(n)).unwrap().clone(),
                        _ => folder.join(format!("{}{}", names[pick(names.len())], kinds[pick(kinds.len())])),
                    };
                    if !folder.exists() {
                        std::fs::create_dir_all(&folder).unwrap();
                        changed.push(folder.clone());
                    }
                    write(&path, &format!("return {step}\n"));
                    changed.push(path);
                }
                2 if !existing.is_empty() => {
                    let path = existing[pick(existing.len())].clone();
                    std::fs::remove_file(&path).unwrap();
                    changed.push(path);
                }
                3 if !existing.is_empty() => {
                    let from = existing[pick(existing.len())].clone();
                    let to = folder.join(format!("{}{}", names[pick(names.len())], kinds[pick(kinds.len())]));
                    if !to.exists() {
                        std::fs::rename(&from, &to).unwrap();
                        changed.extend([from, to]);
                    }
                }
                4 if folder.exists() => {
                    // A meta file: attributes, or a className only a directory takes (an error).
                    let meta = folder.join(format!("{}.meta.json", names[pick(names.len())]));
                    let text = match pick(3) {
                        0 => r#"{ "className": "Model" }"#.to_string(),
                        _ => format!(r#"{{ "attributes": {{ "Step": {step} }} }}"#),
                    };
                    write(&meta, &text);
                    changed.push(meta);
                }
                5 => {
                    // A whole directory comes or goes.
                    let sub = root.join("src/shared/Gen");
                    if sub.exists() {
                        changed.extend(files_in(&sub));
                        std::fs::remove_dir_all(&sub).unwrap();
                    } else {
                        std::fs::create_dir_all(&sub).unwrap();
                        write(&sub.join("Inner.luau"), "return 0\n");
                        changed.push(sub.join("Inner.luau"));
                    }
                    changed.push(sub);
                }
                _ => {}
            }
        }
        let before = tree.hydrate();
        let patch = tree.refresh(&changed);
        let fresh = open(&root);
        let context = format!("step {step} after {changed:?}");
        assert_same_tree(&tree.hydrate(), &fresh.hydrate(), &context);
        assert_same_tree(&tree.sourcemap(true), &fresh.sourcemap(true), &context);
        assert_eq!(tree.errors(), fresh.errors(), "{context}");
        assert_eq!(
            common::dump(&tree.place_file(&[]).unwrap()),
            common::dump(&fresh.place_file(&[]).unwrap()),
            "{context}"
        );
        if let Some(patch) = patch {
            let (mut old, mut new) = (Default::default(), Default::default());
            ids(&before, &mut old);
            ids(&tree.hydrate(), &mut new);
            for update in &patch.updated {
                assert!(old.contains(&update.id) && new.contains(&update.id), "{context}: updated {}", update.id);
            }
            for removed in &patch.removed {
                assert!(old.contains(removed) && !new.contains(removed), "{context}: removed {removed}");
            }
        }
    }
}

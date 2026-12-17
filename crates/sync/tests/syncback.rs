//! Syncback without Studio: a place or model file matched against the files and written back.

mod common;

use std::path::Path;

use common::{open, open_fixture};
use hangar_sync::{FileAction, Format, Tree};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

/// The place the files build, as syncback reads one.
fn place(tree: &Tree) -> WeakDom {
    hangar_sync::read_binary(&tree.build(Format::Rbxl).unwrap()).unwrap()
}

/// The instance at `path` (names from below the DataModel).
fn find(dom: &WeakDom, path: &[&str]) -> Ref {
    let mut at = dom.root_ref();
    for name in path {
        let children = dom.get_by_ref(at).unwrap().children();
        at = *children.iter().find(|r| dom.get_by_ref(**r).unwrap().name == *name).unwrap_or_else(|| panic!("{name}"));
    }
    at
}

fn set(dom: &mut WeakDom, path: &[&str], key: &str, value: impl Into<Variant>) {
    let r = find(dom, path);
    dom.get_by_ref_mut(r).unwrap().properties.insert(key.into(), value.into());
}

fn text(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

/// Edits to the place fixture's place: a script's Source, a service's own property, a new script
/// where the files own the children, and a removal.
fn edit(dom: &mut WeakDom) {
    set(dom, &["ReplicatedStorage", "Shared", "Util"], "Source", "return 2");
    set(dom, &["Workspace"], "Gravity", 150.0f32);
    let shared = find(dom, &["ReplicatedStorage", "Shared"]);
    let extra = InstanceBuilder::new("ModuleScript").with_name("Extra").with_property("Source", "return 3");
    dom.insert(shared, extra);
    let inside = find(dom, &["ReplicatedStorage", "Shared", "Folder", "Inside"]);
    dom.destroy(inside);
}

#[test]
fn a_place_writes_back_what_differs_from_the_files_and_nothing_else() {
    let (dir, mut tree) = open_fixture("place");
    let journal = dir.path().join("journal");
    let mut dom = place(&tree);
    let report = tree.syncback(&dom, true, Some(&journal), false).unwrap();
    assert_eq!(report.differences, 0, "the files' own build differs in nothing: {report:?}");

    edit(&mut dom);
    let report = tree.syncback(&dom, true, Some(&journal), false).unwrap();
    assert!(report.skipped.is_empty() && !report.failed, "{report:?}");
    assert_eq!(report.differences, 4);
    assert_eq!(text(dir.path(), "src/shared/Util.luau"), "return 2");
    assert_eq!(text(dir.path(), "src/shared/Extra.luau"), "return 3");
    assert!(!dir.path().join("src/shared/Folder/Inside.luau").exists());
    // Workspace has no $path, so its own property goes to its node, in place.
    let project = text(dir.path(), "default.project.json");
    assert!(project.contains(r#""$properties": { "Gravity": 150 },"#), "{project}");
    assert!(project.contains("// Comments and trailing commas are allowed (jsonc)."), "{project}");
    assert!(journal.is_dir(), "what it overwrote and deleted is journaled");

    assert_eq!(tree.syncback(&dom, true, None, false).unwrap().differences, 0, "the files now hold it");
    let error = tree.syncback(&dom, false, None, false).unwrap_err();
    assert!(error.contains("is a place project"), "a place project takes a place: {error}");
}

#[test]
fn a_dry_run_lists_what_it_would_write_and_writes_nothing() {
    let (dir, mut tree) = open_fixture("place");
    let mut dom = place(&tree);
    edit(&mut dom);
    let (project, util) = (text(dir.path(), "default.project.json"), text(dir.path(), "src/shared/Util.luau"));
    let report = tree.syncback(&dom, true, Some(&dir.path().join("journal")), true).unwrap();
    let mut files: Vec<(String, FileAction)> = report
        .files
        .iter()
        .map(|f| (f.path.strip_prefix(dir.path()).unwrap().to_string_lossy().replace('\\', "/"), f.action.clone()))
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        files,
        [
            ("default.project.json".into(), FileAction::Wrote),
            ("src/shared/Extra.luau".into(), FileAction::Created),
            ("src/shared/Folder/Inside.luau".into(), FileAction::Deleted),
            ("src/shared/Util.luau".into(), FileAction::Wrote),
        ]
    );
    assert_eq!(text(dir.path(), "src/shared/Util.luau"), util);
    assert!(!dir.path().join("src/shared/Extra.luau").exists());
    assert!(dir.path().join("src/shared/Folder/Inside.luau").exists());
    assert_eq!(text(dir.path(), "default.project.json"), project);
    assert!(!dir.path().join("journal").exists());
}

#[test]
fn a_model_project_takes_a_model_of_its_root() {
    let (_dir, mut tree) = open_fixture("model");
    let mut dom = hangar_sync::read_binary(&tree.build(Format::Rbxm).unwrap()).unwrap();
    assert_eq!(tree.syncback(&dom, false, None, true).unwrap().differences, 0);
    // Its root is the project's whatever the model names it, and is synced back as any instance.
    let root = dom.root().children()[0];
    dom.get_by_ref_mut(root).unwrap().name = "Other".into();
    set(&mut dom, &["Other"], "Source", "print(2)");
    let report = tree.syncback(&dom, false, None, true).unwrap();
    assert_eq!(report.differences, 1, "{report:?}");
    assert!(tree.syncback(&dom, true, None, true).unwrap_err().contains("is a model project"));
}

/// A place project with ReplicatedStorage in `src`, holding `files` (path, content).
fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "ReplicatedStorage": {"$path": "src"}}}"#;
    std::fs::write(dir.path().join("default.project.json"), project).unwrap();
    for (path, content) in files {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    dir
}

#[test]
fn siblings_alike_pair_by_state_before_order() {
    let doors = r#"{ "className": "Folder", "children": [
        { "name": "Door", "className": "Part", "properties": { "Transparency": 0.5 } },
        { "name": "Door", "className": "Part", "properties": { "Transparency": 1 } } ] }"#;
    let dir = project(&[("Doors.model.json", doors)]);
    let mut tree = open(dir.path());
    let mut dom = place(&tree);
    // The same two doors in the other order: each still finds its own.
    let folder = find(&dom, &["ReplicatedStorage", "Doors"]);
    let first = dom.get_by_ref(folder).unwrap().children()[0];
    dom.transfer_within(first, folder);
    let report = tree.syncback(&dom, true, None, false).unwrap();
    assert_eq!(report.differences, 0, "{report:?}");
}

#[test]
fn a_reference_to_a_new_instance_is_written_once_it_has_an_id() {
    let dir = project(&[("Pointer.model.json", r#"{ "className": "ObjectValue" }"#)]);
    let mut tree = open(dir.path());
    let mut dom = place(&tree);
    let storage = find(&dom, &["ReplicatedStorage"]);
    let target = dom.insert(storage, InstanceBuilder::new("Part").with_name("Target"));
    set(&mut dom, &["ReplicatedStorage", "Pointer"], "Value", target);
    let report = tree.syncback(&dom, true, None, false).unwrap();
    assert!(report.skipped.is_empty() && !report.failed, "{report:?}");

    let built = place(&open(dir.path()));
    let pointer = built.get_by_ref(find(&built, &["ReplicatedStorage", "Pointer"])).unwrap();
    let Some(Variant::Ref(value)) = pointer.properties.get(&"Value".into()) else { panic!("{pointer:?}") };
    assert_eq!(built.get_by_ref(*value).map(|i| i.name.as_str()), Some("Target"));
    assert_eq!(tree.syncback(&dom, true, None, false).unwrap().differences, 0);
}

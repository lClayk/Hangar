//! Helpers shared by the integration tests.
#![allow(dead_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hangar_sync::Tree;
use rbx_dom_weak::WeakDom;
use rbx_dom_weak::types::{Ref, Variant};

pub const UTIL: &str = "ReplicatedStorage/Shared/Util";

pub fn open(dir: &Path) -> Tree {
    Tree::open(&dir.join("default.project.json")).unwrap()
}

pub fn open_fixture(name: &str) -> (tempfile::TempDir, Tree) {
    let dir = scratch(name);
    let tree = open(dir.path());
    (dir, tree)
}

fn find<'a>(mut node: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    for name in path.split('/') {
        node = node["children"].as_array().unwrap().iter().find(|child| child["name"] == name)?;
    }
    Some(node)
}

/// The id of the node at `path` ("ReplicatedStorage/Shared/Util"), from the hydrate tree.
pub fn id(tree: &Tree, path: &str) -> String {
    let root = tree.hydrate();
    let node = find(&root, path).unwrap_or_else(|| panic!("no node at {path}"));
    node["id"].as_str().unwrap().to_string()
}

pub fn has(tree: &Tree, path: &str) -> bool {
    find(&tree.hydrate(), path).is_some()
}

/// Found when the test runs: CI builds the tests on one machine and runs them on another.
pub fn fixture(name: &str) -> PathBuf {
    let root = std::env::var_os("CARGO_MANIFEST_DIR").expect("run by cargo test or tests/windows.ps1");
    Path::new(&root).join("tests/fixtures").join(name)
}

/// A fresh copy of a fixture in a temp folder, to edit. Text files get LF line endings, whatever
/// the checkout gave them, so tests read the same everywhere.
pub fn scratch(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy(&fixture(name), dir.path());
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            let bytes = std::fs::read(entry.path()).unwrap();
            let bytes = match String::from_utf8(bytes) {
                Ok(text) => text.replace("\r\n", "\n").into_bytes(),
                Err(binary) => binary.into_bytes(),
            };
            std::fs::write(target, bytes).unwrap();
        }
    }
}

pub fn read(bytes: &[u8]) -> WeakDom {
    rbx_binary::from_reader(bytes).expect("a valid binary model")
}

/// A canonical text form of a binary place or model for comparing builds: children sorted, Refs
/// shown as the path they point at, the `HangarId` and pivot attributes dropped, and properties equal to their
/// class default dropped (rbx_binary fills those in differently depending on what else is in the file).
pub fn dump(bytes: &[u8]) -> Vec<String> {
    let dom = read(bytes);
    let mut out = Vec::new();
    let mut roots: Vec<Ref> = dom.root().children().to_vec();
    roots.sort_by_key(|r| key(&dom, *r));
    for r in roots {
        walk(&dom, r, "", &mut out);
    }
    out
}

fn key(dom: &WeakDom, r: Ref) -> (String, String) {
    let i = dom.get_by_ref(r).unwrap();
    (i.name.clone(), i.class.to_string())
}

fn path_of(dom: &WeakDom, r: Ref) -> String {
    let mut names = Vec::new();
    let mut current = r;
    while let Some(i) = dom.get_by_ref(current) {
        if current == dom.root_ref() {
            break;
        }
        names.push(i.name.clone());
        current = i.parent();
    }
    names.reverse();
    names.join("/")
}

fn is_default(class: &str, property: &str, value: &Variant) -> bool {
    match value {
        Variant::Attributes(a) => return a.is_empty(),
        Variant::Tags(t) => return t.is_empty(),
        _ => {}
    }
    let db = rbx_reflection_database::get().unwrap();
    let mut current = db.classes.get(class);
    while let Some(descriptor) = current {
        if let Some(default) = descriptor.default_properties.get(property) {
            return default == value;
        }
        current = descriptor.superclass.and_then(|s| db.classes.get(s));
    }
    false
}

fn walk(dom: &WeakDom, r: Ref, parent: &str, out: &mut Vec<String>) {
    let i = dom.get_by_ref(r).unwrap();
    let path = format!("{parent}/{}", i.name);
    out.push(format!("{path} ({})", i.class));
    let mut props: Vec<(String, String)> = Vec::new();
    for (k, v) in &i.properties {
        let mut v = v.clone();
        if let Variant::Attributes(a) = &mut v {
            a.remove(hangar_sync::ID_ATTRIBUTE);
            a.remove(hangar_sync::PIVOT_ATTRIBUTE);
        }
        if is_default(i.class.as_str(), k.as_str(), &v) {
            continue;
        }
        let shown = match &v {
            Variant::Ref(target) if target.is_none() => "nil".to_string(),
            Variant::Ref(target) => format!("-> {}", path_of(dom, *target)),
            other => format!("{other:?}"),
        };
        props.push((k.to_string(), shown));
    }
    props.sort();
    for (k, v) in props {
        out.push(format!("{path}.{k} = {v}"));
    }
    let mut children = i.children().to_vec();
    children.sort_by_key(|c| key(dom, *c));
    for c in children {
        walk(dom, c, &path, out);
    }
}

/// `rojo` from PATH, if installed.
pub fn rojo() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) { &["rojo.exe", "rojo.cmd"] } else { &["rojo"] };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

/// Builds the project with `rojo build` and with Hangar, and returns how the trees differ: lines only
/// Rojo's build has (`-`) and only Hangar's has (`+`).
pub fn compare_with_rojo(rojo: &Path, project_file: &Path) -> Result<Vec<String>, String> {
    let tree = hangar_sync::Tree::open(project_file)?;
    let (ours, extension) = match tree.place_file(&[]) {
        Ok(place) => (place, "rbxl"),
        Err(_) => (tree.model_file()?, "rbxm"),
    };
    let out = tempfile::tempdir().map_err(|e| e.to_string())?;
    let output = out.path().join(format!("rojo.{extension}"));
    let result = std::process::Command::new(rojo)
        .arg("build")
        .arg(project_file)
        .arg("--output")
        .arg(&output)
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!("rojo build failed: {}", String::from_utf8_lossy(&result.stderr)));
    }
    let theirs = std::fs::read(&output).map_err(|e| e.to_string())?;
    let (a, b) = (dump(&theirs), dump(&ours));
    let (in_a, in_b): (HashSet<&String>, HashSet<&String>) = (a.iter().collect(), b.iter().collect());
    let only_a = a.iter().filter(|l| !in_b.contains(l)).map(|l| format!("- {l}"));
    let only_b = b.iter().filter(|l| !in_a.contains(l)).map(|l| format!("+ {l}"));
    Ok(only_a.chain(only_b).collect())
}

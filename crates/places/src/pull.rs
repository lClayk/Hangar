//! Pull: write what Studio has for a project's synced instances back into its files. They are put
//! into a place built from the project, and `rojo syncback` (Rojo 7.7 or later) writes the
//! difference. The project file itself is never changed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use hangar_core::Pulled;
use hangar_server::CaptureEntry;
use hangar_sync::{Format, ID_ATTRIBUTE, Tree};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde_json::{Value, json};

use crate::procs;

/// The most synced folders a project may have for a pull, and files listed per kind of change.
const MAX_ROOTS: usize = 200;
const MAX_LISTED: usize = 200;
/// The copy of the project file syncback runs on, since it rewrites the one it is given.
const PROJECT_COPY: &str = ".hangar-pull.project.json";
/// Properties Studio gives instances that say nothing about the project. With them, syncback writes
/// a .meta.json beside each script and folder, and rewrites every script because its id differs.
const STUDIO_PROPERTIES: [&str; 3] = ["SerializedOverrides", "ScriptGuid", "ExplorerIconContent"];

/// The instances a place project syncs from folders: the path of names of each topmost `$path`
/// node under the DataModel.
pub fn roots(project_file: &Path) -> Result<Vec<Vec<String>>, String> {
    let project = read_project(project_file)?;
    let tree = project.get("tree").and_then(Value::as_object).ok_or("The project file has no tree")?;
    if tree.get("$className").and_then(Value::as_str) != Some("DataModel") || tree.contains_key("$path") {
        return Err("Pull needs a place project: one whose tree is a DataModel with services under it".into());
    }
    fn walk(node: &serde_json::Map<String, Value>, path: &mut Vec<String>, roots: &mut Vec<Vec<String>>) {
        for (name, child) in node.iter().filter(|(name, _)| !name.starts_with('$')) {
            let Some(child) = child.as_object() else { continue };
            path.push(name.clone());
            match child.contains_key("$path") {
                true => roots.push(path.clone()),
                false => walk(child, path, roots),
            }
            path.pop();
        }
    }
    let mut roots = Vec::new();
    walk(tree, &mut Vec::new(), &mut roots);
    match roots.len() {
        0 => Err("The project syncs no folders, so there is nothing to pull".into()),
        count if count > MAX_ROOTS => Err(format!("The project syncs {count} folders; Pull handles {MAX_ROOTS}")),
        _ => Ok(roots),
    }
}

/// The Rojo that can pull for the project in `folder`: 7.7 or later.
pub fn rojo(folder: &Path) -> Result<PathBuf, String> {
    let rojo = hangar_core::find_tool("rojo").ok_or("Rojo is not installed")?;
    let shown = run(&rojo, &["--version".into()], folder)?;
    let version = shown.trim().trim_start_matches("Rojo ");
    let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
    match (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (7, 7) {
        true => Ok(rojo),
        false => Err(format!("Pull needs Rojo 7.7 or later; this project uses {version}")),
    }
}

/// Studio's instances in a place built from the project, ready for `rojo syncback`.
pub struct Prepared {
    rojo: PathBuf,
    project: PathBuf,
    /// The place, deleted with this.
    input: PathBuf,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.input);
    }
}

/// Put `model`, whose roots `entries` describe, into a place built from `project`. Nothing in the
/// project's folder is touched.
pub fn prepare(rojo: PathBuf, project: PathBuf, model: &[u8], entries: &[CaptureEntry]) -> Result<Prepared, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let place = assemble(&Tree::open(&project)?.build(Format::Rbxl)?, model, entries)?;
    let name = format!("hangar-pull-{}-{}.rbxl", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let input = std::env::temp_dir().join(name);
    std::fs::write(&input, place).map_err(|e| format!("Could not write {}: {e}", input.display()))?;
    Ok(Prepared { rojo, project, input })
}

/// `base` (a place) with each entry's instances in place of its own. The rest stays as the project
/// built it, so syncback finds no difference there.
fn assemble(base: &[u8], model: &[u8], entries: &[CaptureEntry]) -> Result<Vec<u8>, String> {
    let read =
        |bytes: &[u8], what: &str| hangar_sync::read_binary(bytes).map_err(|e| format!("Could not read {what}: {e}"));
    let mut place = read(base, "the project's place")?;
    let mut captured = match model.is_empty() {
        true => WeakDom::new(InstanceBuilder::new("DataModel")),
        false => read(model, "Studio's instances")?,
    };
    strip_ids(&mut captured);
    let mut roots: VecDeque<Ref> = captured.root().children().iter().copied().collect();
    for entry in entries {
        if entry.count > roots.len() || (!entry.children && entry.count != 1) {
            return Err("Studio sent fewer instances than it listed".into());
        }
        let find = |names: &[String]| {
            let found = names.iter().try_fold(place.root_ref(), |at, name| child(&place, at, name));
            found.ok_or_else(|| format!("The project builds no {}", names.join(".")))
        };
        let (parent, old) = match (entry.children, entry.path.split_last()) {
            (true, _) => {
                let service = find(&entry.path)?;
                (service, place.get_by_ref(service).map(|i| i.children().to_vec()).unwrap_or_default())
            }
            (false, Some((name, above))) => {
                let parent = find(above)?;
                (parent, child(&place, parent, name).into_iter().collect())
            }
            (false, None) => return Err("Studio sent an instance without a path".into()),
        };
        old.into_iter().for_each(|old| place.destroy(old));
        for root in roots.drain(..entry.count) {
            captured.transfer(root, &mut place, parent);
        }
    }
    let mut out = Vec::new();
    let services = place.root().children().to_vec();
    rbx_binary::to_writer(&mut out, &place, &services).map_err(|e| format!("Could not write the place: {e}"))?;
    Ok(out)
}

fn child(dom: &WeakDom, parent: Ref, name: &str) -> Option<Ref> {
    let mut children = dom.get_by_ref(parent)?.children().iter().copied();
    children.find(|c| dom.get_by_ref(*c).is_some_and(|c| c.name == name))
}

/// A place file Hangar built marks its instances with an id, which is nothing for the files.
fn strip_ids(dom: &mut WeakDom) {
    let all: Vec<Ref> = dom.descendants().map(|i| i.referent()).collect();
    for instance in all {
        let Some(instance) = dom.get_by_ref_mut(instance) else { continue };
        let key = "Attributes".into();
        if let Some(Variant::Attributes(attributes)) = instance.properties.get_mut(&key) {
            attributes.remove(ID_ATTRIBUTE);
            if attributes.is_empty() {
                instance.properties.remove(&key);
            }
        }
    }
}

impl Prepared {
    /// Write the difference between Studio's instances and the files into the files, or with
    /// `preview` only list it.
    pub fn syncback(&self, preview: bool) -> Result<Pulled, String> {
        let folder = self.project.parent().ok_or("The project file has no folder")?;
        let copy = folder.join(PROJECT_COPY);
        std::fs::write(&copy, project_copy(&self.project)?)
            .map_err(|e| format!("Could not write in the project folder: {e}"))?;
        let mut args: Vec<PathBuf> =
            ["syncback", "--color", "never", "--non-interactive", "--list"].map(PathBuf::from).to_vec();
        if preview {
            args.push("--dry-run".into());
        }
        args.extend(["--input".into(), self.input.clone(), copy.clone()]);
        let listed = run(&self.rojo, &args, folder);
        let _ = std::fs::remove_file(&copy);
        let (written, removed) = parse_list(&listed.map_err(|error| syncback_error(&error))?);
        Ok(Pulled { preview, written, removed, missing: Vec::new() })
    }
}

fn read_project(project: &Path) -> Result<Value, String> {
    let data = std::fs::read(project).map_err(|e| format!("Could not read the project file: {e}"))?;
    serde_json::from_slice(&data).map_err(|e| format!("The project file is not plain JSON, which Pull needs: {e}"))
}

/// The project file's text for syncback to run on: the same project, ignoring `STUDIO_PROPERTIES`.
/// A project without a name gets its folder's, as Rojo names it, since Rojo only does that for a
/// file called default.project.json.
fn project_copy(project: &Path) -> Result<Vec<u8>, String> {
    let mut value = read_project(project)?;
    let object = value.as_object_mut().ok_or("The project file is not an object")?;
    if let Some(folder) = project.parent().and_then(Path::file_name) {
        object.entry("name").or_insert_with(|| json!(folder.to_string_lossy()));
    }
    let rules = object.entry("syncbackRules").or_insert_with(|| json!({}));
    let ignored = rules.as_object_mut().map(|rules| rules.entry("ignoreProperties").or_insert_with(|| json!({})));
    let instance = ignored
        .and_then(Value::as_object_mut)
        .map(|ignored| ignored.entry("Instance").or_insert_with(|| json!([])))
        .and_then(Value::as_array_mut);
    if let Some(list) = instance {
        list.extend(STUDIO_PROPERTIES.map(Value::from));
    }
    serde_json::to_vec(&value).map_err(|e| e.to_string())
}

/// What `rojo syncback --list` names: ("Writing <path>", "Removing <path>"). It also names the
/// folders above each of those, which are left out, as is the project copy.
fn parse_list(output: &str) -> (Vec<String>, Vec<String>) {
    let mut paths: Vec<(bool, String)> = Vec::new();
    for line in output.lines().map(str::trim) {
        let (written, path) = match (line.strip_prefix("Writing "), line.strip_prefix("Removing ")) {
            (Some(path), _) => (true, path),
            (_, Some(path)) => (false, path),
            _ => continue,
        };
        let path = path.replace('\\', "/");
        if path != PROJECT_COPY {
            paths.push((written, path));
        }
    }
    let above = |folder: &str| {
        paths.iter().any(|(_, path)| path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/')))
    };
    let list = |written: bool| {
        let kept = paths.iter().filter(|(kind, path)| *kind == written && !above(path));
        kept.map(|(_, path)| path.clone()).take(MAX_LISTED).collect()
    };
    (list(true), list(false))
}

/// What to tell the user when syncback fails: what to fix for duplicate names, which it refuses, else
/// Rojo's own error without its warnings.
fn syncback_error(error: &str) -> String {
    let named = error.split("The child '").nth(1).and_then(|rest| rest.split_once("' of '"));
    let named = named.and_then(|(child, rest)| Some((child, rest.split_once("' is duplicated")?.0)));
    if let Some((child, parent)) = named {
        return format!(
            "{parent} has more than one child named {child}, which Rojo cannot write as files. Rename them in Studio, \
             then pull again."
        );
    }
    let error = error.find("[ERROR").map_or(error, |at| &error[at..]);
    format!("Rojo could not pull: {}", error.trim_start_matches("[ERROR rojo] "))
}

/// Run a console program with no window and return its standard output; its output is the error
/// when it fails.
fn run(program: &Path, args: &[PathBuf], folder: &Path) -> Result<String, String> {
    let mut command = Command::new(program);
    command.args(args).current_dir(folder).stdin(Stdio::null());
    procs::no_window(&mut command);
    let output = command.output().map_err(|e| format!("Could not run {}: {e}", program.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let text = stdout + &String::from_utf8_lossy(&output.stderr);
    let text: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    Err(if text.is_empty() { format!("it exited with {}", output.status) } else { text.join(" ") })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(dir: &Path, text: Value) -> PathBuf {
        let file = dir.join("default.project.json");
        std::fs::write(&file, text.to_string()).unwrap();
        file
    }

    #[test]
    fn roots_are_the_topmost_synced_nodes_of_a_place_project() {
        let dir = tempfile::tempdir().unwrap();
        let game = json!({"name": "MyGame", "tree": {
            "$className": "DataModel",
            "ReplicatedStorage": {"Shared": {"$path": "src/shared", "Inner": {"$path": "src/inner"}}},
            "StarterGui": {"$path": "src/gui"},
            "Workspace": {"$properties": {"Gravity": 50}, "Baseplate": {"$className": "Part"}}
        }});
        assert_eq!(
            roots(&project(dir.path(), game)).unwrap(),
            [vec!["ReplicatedStorage", "Shared"], vec!["StarterGui"]]
        );
        let library = json!({"name": "Lib", "tree": {"$path": "src"}});
        assert!(roots(&project(dir.path(), library)).unwrap_err().contains("place project"));
    }

    #[test]
    fn studios_instances_replace_the_projects_without_hangars_ids() {
        let model = |roots: Vec<InstanceBuilder>| {
            let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children(roots));
            let mut out = Vec::new();
            rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
            out
        };
        let named = |class: &str, name: &str| InstanceBuilder::new(class).with_name(name);
        let base = model(vec![
            named("ReplicatedStorage", "ReplicatedStorage")
                .with_child(named("Folder", "Shared").with_child(named("Folder", "Old")))
                .with_child(named("Folder", "Kept")),
            named("StarterGui", "StarterGui").with_child(named("Folder", "Old")),
        ]);
        let mut ids = rbx_dom_weak::types::Attributes::new();
        ids.insert(ID_ATTRIBUTE.to_string(), Variant::String("a1".into()));
        let shared = named("Folder", "Shared").with_property("Attributes", ids).with_child(named("Folder", "New"));
        let captured = model(vec![shared, named("ScreenGui", "Hud"), named("ScreenGui", "Shop")]);
        let entry = |path: &[&str], count, children| CaptureEntry {
            path: path.iter().map(|p| p.to_string()).collect(),
            count,
            children,
        };
        let entries = [entry(&["ReplicatedStorage", "Shared"], 1, false), entry(&["StarterGui"], 2, true)];
        let place = assemble(&base, &captured, &entries).unwrap();
        let place = rbx_binary::from_reader(place.as_slice()).unwrap();
        let names: Vec<&str> = place.descendants().skip(1).map(|i| i.name.as_str()).collect();
        for (name, there) in [("New", true), ("Kept", true), ("Hud", true), ("Shop", true), ("Old", false)] {
            assert_eq!(names.contains(&name), there, "{name} in {names:?}");
        }
        let marked = |i: &rbx_dom_weak::Instance| match i.properties.get(&"Attributes".into()) {
            Some(Variant::Attributes(a)) => a.get(ID_ATTRIBUTE).is_some(),
            _ => false,
        };
        assert!(!place.descendants().any(marked));
        assert!(assemble(&base, &captured, &[entry(&["StarterGui"], 9, true)]).is_err());
    }

    #[test]
    fn the_syncback_list_drops_the_folders_above_a_change_and_the_project_copy() {
        let output = "Writing .hangar-pull.project.json\nWriting src/shared/Hud.rbxm\nWriting src\\shared\n\
                      Writing src/gui\nWriting src/gui/Empty\nRemoving src/gui/Old.luau\nFinished";
        let (written, removed) = parse_list(output);
        assert_eq!(written, ["src/shared/Hud.rbxm", "src/gui/Empty"]); // a new empty folder stays
        assert_eq!(removed, ["src/gui/Old.luau"]);
    }

    #[test]
    fn the_project_copy_ignores_studios_own_properties_and_keeps_existing_rules() {
        let dir = tempfile::tempdir().unwrap();
        let rules = json!({"ignoreProperties": {"Instance": ["Tags"]}, "ignoreTrees": ["Workspace/Map"]});
        let file = project(dir.path(), json!({"tree": {}, "syncbackRules": rules}));
        let copy: Value = serde_json::from_slice(&project_copy(&file).unwrap()).unwrap();
        let ignored = &copy["syncbackRules"]["ignoreProperties"]["Instance"];
        assert_eq!(*ignored, json!(["Tags", "SerializedOverrides", "ScriptGuid", "ExplorerIconContent"]));
        assert_eq!(copy["syncbackRules"]["ignoreTrees"], json!(["Workspace/Map"]));
        assert_eq!(copy["name"], dir.path().file_name().unwrap().to_string_lossy().as_ref());
    }

    #[test]
    fn duplicate_names_say_what_to_rename() {
        let error = "[WARN x] noise [ERROR rojo] Failed to syncback because The child 'Admin' of \
                     'ServerScriptService' is duplicated in the place file.";
        assert!(syncback_error(error).starts_with("ServerScriptService has more than one child named Admin"));
        assert_eq!(syncback_error("[WARN x] noise [ERROR rojo] No input"), "Rojo could not pull: No input");
    }
}

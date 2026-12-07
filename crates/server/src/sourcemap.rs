//! The tree of a project that another tool (Rojo, Argon) syncs, kept current as Hangar Sync keeps its
//! own: for sourcemap.json beside it (luau-lsp), and so the Studio tools name the file each instance
//! comes from there too.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use hangar_sync::{Dialect, Tree, Watcher};
use serde_json::Value;

/// Keeps the tree current until dropped.
#[derive(Clone)]
pub struct Sourcemap {
    kept: Arc<Kept>,
}

struct Kept {
    tree: Mutex<Tree>,
    watcher: OnceLock<Watcher>,
    /// sourcemap.json, when Hangar writes it.
    file: Option<PathBuf>,
}

impl Sourcemap {
    /// Load the project file `project` as the tool syncing it reads it, and keep it current after each
    /// change to its files. For Rojo it writes sourcemap.json beside it each time; Argon writes its own
    /// when asked to. Blocks while the project loads. `log` gets the watcher's rescan lines, for the
    /// place's log.
    pub fn keep(
        project: &Path,
        tool: Dialect,
        log: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<Sourcemap, String> {
        let tree = Tree::open_as(project, tool)?;
        // What the project file itself got wrong, such as a sync rule Hangar skips, for the log.
        for error in tree.errors().into_iter().filter(|error| error.path == project) {
            log(format!("{}: {}", project.display(), error.message));
        }
        let roots = tree.watched_roots();
        let kept = Arc::new(Kept {
            tree: Mutex::new(tree),
            watcher: OnceLock::new(),
            file: (tool == Dialect::Rojo).then(|| project.with_file_name("sourcemap.json")),
        });
        let weak = Arc::downgrade(&kept);
        let watcher = Watcher::new(roots, move |paths| {
            let Some(kept) = weak.upgrade() else { return };
            let mut tree = kept.tree.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = tree.refresh(&paths).is_some();
            if let Some(watcher) = kept.watcher.get() {
                let _ = watcher.set_roots(tree.watched_roots());
            }
            if changed {
                let _ = kept.write(&tree);
            }
        })?;
        watcher.log_to(log);
        let _ = kept.watcher.set(watcher);
        kept.write(&kept.tree.lock().unwrap_or_else(PoisonError::into_inner))?;
        Ok(Sourcemap { kept })
    }

    /// Give each instance in a Studio tool's result that comes from a file of the project the `file`
    /// it comes from, found by its path: instances in a place another tool syncs carry no Hangar id.
    /// That is each object with a `path`, and each node of a tree (`roots`) but one standing for
    /// siblings that share a name, which a path cannot tell apart.
    pub fn add_files(&self, result: &mut Value) {
        let tree = self.kept.tree.lock().unwrap_or_else(PoisonError::into_inner);
        add_files(result, &tree);
    }
}

fn add_files(value: &mut Value, tree: &Tree) {
    fn found(object: &mut serde_json::Map<String, Value>, path: &str, tree: &Tree) {
        if let Some(file) = tree.owner_of_names(&hangar_core::path_names(path)) {
            object.insert("file".into(), Value::String(file.to_string_lossy().into_owned()));
        }
    }
    fn node(item: &mut Value, parent: Option<&str>, tree: &Tree) {
        let Some(object) = item.as_object_mut() else { return };
        if object.contains_key("count") || object.contains_key("nth") {
            return;
        }
        let name = object.get("name").and_then(Value::as_str).unwrap_or_default();
        let path = parent.map_or_else(|| name.to_string(), |parent| format!("{parent}/{name}"));
        found(object, &path, tree);
        for child in object.get_mut("children").and_then(Value::as_array_mut).into_iter().flatten() {
            node(child, Some(&path), tree);
        }
    }
    match value {
        Value::Object(object) => {
            if let Some(path) = object.get("path").and_then(Value::as_str).map(str::to_string) {
                found(object, &path, tree);
            }
            match object.get_mut("roots").and_then(Value::as_array_mut) {
                Some(roots) => roots.iter_mut().for_each(|root| node(root, None, tree)),
                None => object.values_mut().for_each(|value| add_files(value, tree)),
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|value| add_files(value, tree)),
        _ => {}
    }
}

impl Kept {
    fn write(&self, tree: &Tree) -> Result<(), String> {
        let Some(file) = &self.file else { return Ok(()) };
        let text = tree.sourcemap(true).to_string();
        // Unchanged, it is left alone: luau-lsp reads it again on every write.
        if std::fs::read_to_string(file).is_ok_and(|current| current == text) {
            return Ok(());
        }
        if let Some(watcher) = self.watcher.get() {
            watcher.ignore_next_write(file);
        }
        std::fs::write(file, text).map_err(|e| format!("Could not write sourcemap.json: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_new_file_reaches_the_sourcemap() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("default.project.json");
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(&project, r#"{"name": "MyGame", "tree": {"$path": "src"}}"#).unwrap();
        let map = || std::fs::read_to_string(dir.path().join("sourcemap.json")).unwrap();
        let kept = Sourcemap::keep(&project, Dialect::Rojo, |_| {}).unwrap();
        assert!(map().contains("MyGame") && !map().contains("Door"));
        std::fs::write(dir.path().join("src/Door.luau"), "return 1").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !map().contains("Door") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(map().contains("Door"));

        // The Studio tools' results name the file by the instance's path, in a tree too.
        let mut result = serde_json::json!({"path": "Door", "class": "ModuleScript",
            "roots": [{"name": "Door", "class": "ModuleScript"}, {"name": "Door", "class": "Folder", "nth": 2}]});
        kept.add_files(&mut result);
        let door = std::path::absolute(dir.path().join("src/Door.luau")).unwrap();
        assert_eq!(result["file"].as_str().map(PathBuf::from), Some(door.clone()));
        assert_eq!(result["roots"][0]["file"].as_str().map(PathBuf::from), Some(door));
        assert!(result["roots"][1]["file"].is_null(), "a name siblings share names no file");
    }
}

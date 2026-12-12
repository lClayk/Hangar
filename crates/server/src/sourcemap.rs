//! The tree of a project that another tool (Rojo, Argon) syncs, kept current as Hangar Sync keeps its
//! own: for sourcemap.json beside it (luau-lsp), and so the Studio tools name the file each instance
//! comes from there too.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use hangar_sync::{Dialect, Tree, Watcher};
use serde_json::Value;

/// Keeps the tree current until dropped.
#[derive(Clone)]
pub struct Sourcemap {
    kept: Arc<WatchedTree>,
}

/// Shared by Hangar sync and places another tool syncs. Never take the tree's lock while holding
/// the server's: a refresh takes the tree first, then the server to publish its patch.
pub(crate) struct WatchedTree {
    tree: Mutex<Tree>,
    pub watcher: OnceLock<Watcher>,
    /// sourcemap.json, when Hangar writes it.
    file: Option<PathBuf>,
    /// The last layout successfully written. Serialize writers before reading the current tree
    /// so an earlier refresh finishing late cannot overwrite a newer map or its watch roots.
    written: Mutex<Option<u64>>,
}

impl WatchedTree {
    pub fn new(tree: Tree, file: Option<PathBuf>) -> Self {
        Self { tree: Mutex::new(tree), watcher: OnceLock::new(), file, written: Mutex::new(None) }
    }

    pub fn tree(&self) -> MutexGuard<'_, Tree> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Roots can change without a Studio patch, and source edits need no new sourcemap.
    /// Call after releasing the tree lock. Keep disk I/O outside it.
    pub fn update_files(&self) -> Result<(), String> {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let tree = self.tree();
        let roots = tree.watched_roots();
        let layout = tree.layout_revision();
        let map = self.file.as_ref().filter(|_| *written != Some(layout)).map(|file| (file, tree.sourcemap(true)));
        drop(tree);
        let watching = self.watcher.get().map_or(Ok(()), |watcher| watcher.set_roots(roots));
        if let Some((file, map)) = map {
            let text = map.to_string();
            // luau-lsp reloads on every write, including the first after restarting Hangar.
            if !std::fs::read_to_string(file).is_ok_and(|current| current == text) {
                if let Some(watcher) = self.watcher.get() {
                    watcher.ignore_next_write(file);
                }
                std::fs::write(file, text).map_err(|e| format!("Could not write sourcemap.json: {e}"))?;
            }
            *written = Some(layout);
        }
        watching
    }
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
        let file = (tool == Dialect::Rojo).then(|| project.with_file_name("sourcemap.json"));
        let kept = Arc::new(WatchedTree::new(tree, file));
        let weak = Arc::downgrade(&kept);
        let watcher = Watcher::new(roots, move |paths| {
            let Some(kept) = weak.upgrade() else { return };
            kept.tree().refresh(&paths);
            let _ = kept.update_files();
        })?;
        watcher.log_to(log);
        let _ = kept.watcher.set(watcher);
        kept.update_files()?;
        Ok(Sourcemap { kept })
    }

    /// Give each instance in a Studio tool's result that comes from a file of the project the `file`
    /// it comes from, found by its path: instances in a place another tool syncs carry no Hangar id.
    /// That is each object with a `path`, and each node of a tree (`roots`) but one standing for
    /// siblings that share a name, which a path cannot tell apart.
    pub fn add_files(&self, result: &mut Value) {
        add_files(result, &self.kept.tree());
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

//! sourcemap.json beside a project that another tool syncs, kept current for luau-lsp as Hangar Sync
//! keeps its own.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use hangar_sync::{Tree, Watcher};

/// Keeps the sourcemap current until dropped.
pub struct Sourcemap {
    _kept: Arc<Kept>,
}

struct Kept {
    tree: Mutex<Tree>,
    watcher: OnceLock<Watcher>,
    file: PathBuf,
}

impl Sourcemap {
    /// Write the sourcemap of the project file `project`, and again after each change to its files.
    /// Blocks while the project loads. `log` gets the watcher's rescan lines, for the place's log.
    pub fn keep(project: &Path, log: impl Fn(String) + Send + Sync + 'static) -> Result<Sourcemap, String> {
        let tree = Tree::open(project)?;
        let roots = tree.watched_roots();
        let kept = Arc::new(Kept {
            tree: Mutex::new(tree),
            watcher: OnceLock::new(),
            file: project.with_file_name("sourcemap.json"),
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
        Ok(Sourcemap { _kept: kept })
    }
}

impl Kept {
    fn write(&self, tree: &Tree) -> Result<(), String> {
        let text = tree.sourcemap(false).to_string();
        // Unchanged, it is left alone: luau-lsp reads it again on every write.
        if std::fs::read_to_string(&self.file).is_ok_and(|current| current == text) {
            return Ok(());
        }
        if let Some(watcher) = self.watcher.get() {
            watcher.ignore_next_write(&self.file);
        }
        std::fs::write(&self.file, text).map_err(|e| format!("Could not write sourcemap.json: {e}"))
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
        let _kept = Sourcemap::keep(&project, |_| {}).unwrap();
        assert!(map().contains("MyGame") && !map().contains("Door"));
        std::fs::write(dir.path().join("src/Door.luau"), "return 1").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !map().contains("Door") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(map().contains("Door"));
    }
}

//! A cache of what the tree read from disk: directory listings, path kinds and parsed files. A
//! refresh invalidates only the changed paths, so rebuilding the tree reads and parses only those.
//! A file that fails to parse keeps its last good content and reports the error.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::project::{Meta, Project};
use crate::snapshot::Node;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    File,
    Dir,
}

/// A file's parsed content.
pub(crate) enum Parsed {
    Text(String),
    Node(Node),
    Meta(Meta),
    Project(Project),
}

struct FileEntry {
    parsed: Option<Arc<Parsed>>,
    error: Option<String>,
    fresh: bool,
    /// Loaded by the current build; [`Vfs::prune`] drops the rest.
    used: bool,
}

#[derive(Default)]
pub(crate) struct Vfs {
    kinds: HashMap<PathBuf, Option<Kind>>,
    dirs: HashMap<PathBuf, Arc<Vec<(String, Kind)>>>,
    files: HashMap<PathBuf, FileEntry>,
}

/// An absolute path with `.` and `..` resolved and the platform's separators, so the same file always
/// has the same key no matter how a project or the watcher spelled it.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

impl Vfs {
    /// Whether `path` is a file or a directory, or `None` when it does not exist.
    pub fn kind(&mut self, path: &Path) -> Option<Kind> {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
            && let Some(list) = self.dirs.get(parent)
            && let Some((_, kind)) = list.iter().find(|(n, _)| n == name)
        {
            return Some(*kind);
        }
        *self.kinds.entry(path.to_path_buf()).or_insert_with(|| {
            let meta = std::fs::metadata(path).ok()?;
            Some(if meta.is_dir() { Kind::Dir } else { Kind::File })
        })
    }

    /// A directory's entries, sorted by name. Names that are not UTF-8 are skipped.
    pub fn list(&mut self, dir: &Path) -> Arc<Vec<(String, Kind)>> {
        self.dirs
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                let mut entries: Vec<(String, Kind)> = std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().into_string().ok()?;
                        let is_dir = entry.file_type().ok()?.is_dir()
                            || (entry.file_type().ok()?.is_symlink() && entry.path().is_dir());
                        Some((name, if is_dir { Kind::Dir } else { Kind::File }))
                    })
                    .collect();
                entries.sort();
                Arc::new(entries)
            })
            .clone()
    }

    /// The file's parsed content: cached, or read and parsed now. `None` when it does not exist, or
    /// has never parsed.
    pub fn load(&mut self, path: &Path, parse: impl FnOnce(&[u8]) -> Result<Parsed, String>) -> Option<Arc<Parsed>> {
        if let Some(entry) = self.files.get_mut(path).filter(|e| e.fresh) {
            entry.used = true;
            return entry.parsed.clone();
        }
        let result = match std::fs::read(path) {
            Ok(bytes) => parse(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.files.remove(path);
                return None;
            }
            Err(e) => Err(format!("could not read the file: {e}")),
        };
        let entry = self.files.entry(path.to_path_buf()).or_insert(FileEntry {
            parsed: None,
            error: None,
            fresh: true,
            used: true,
        });
        entry.fresh = true;
        entry.used = true;
        match result {
            Ok(parsed) => {
                entry.parsed = Some(Arc::new(parsed));
                entry.error = None;
            }
            Err(e) => entry.error = Some(e),
        }
        entry.parsed.clone()
    }

    /// Forgets what is cached for `path`, everything under it and its parent's listing. Returns
    /// whether the tree had read anything there, so unrelated changes can be skipped.
    pub fn invalidate(&mut self, path: &Path) -> bool {
        let parent = path.parent();
        let mut relevant = false;
        self.kinds.retain(|p, _| {
            let hit = p.starts_with(path);
            relevant |= hit;
            !hit
        });
        self.dirs.retain(|p, _| {
            let hit = p.starts_with(path) || Some(p.as_path()) == parent;
            relevant |= hit;
            !hit
        });
        for (p, entry) in &mut self.files {
            if p.starts_with(path) {
                entry.fresh = false;
                relevant = true;
            }
        }
        relevant
    }

    /// Starts a build: files it does not load are dropped by [`Vfs::prune`] after it.
    pub fn begin(&mut self) {
        self.files.values_mut().for_each(|e| e.used = false);
    }

    pub fn prune(&mut self) {
        self.files.retain(|_, e| e.used);
    }

    /// Files that failed to load, with the reason.
    pub fn errors(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.files.iter().filter_map(|(p, e)| Some((p.as_path(), e.error.as_deref()?)))
    }
}

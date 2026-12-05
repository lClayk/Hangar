//! Watches a tree's files. Event driven (the OS reports changes, nothing polls) and debounced: a
//! batch of changed paths goes out once nothing has changed for 50 ms, or 500 ms after its first
//! change while changes keep coming. Idle, its thread sleeps on a channel.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::vfs::normalize;

const QUIET: Duration = Duration::from_millis(50);
/// The longest a change waits: a file rewritten faster than QUIET (a tool's log or output beside
/// the project) must not hold back every other edit for as long as it keeps going.
const MOST: Duration = Duration::from_millis(500);
/// How long an ignored write waits for its change to arrive. A write the OS never reports (it can
/// fold events together) must not swallow a real edit to that file later.
const IGNORE_FOR: Duration = Duration::from_secs(2);

enum Message {
    Changed(Vec<PathBuf>),
    /// Deliver what is pending now, then answer.
    Flush(Sender<()>),
}

pub struct Watcher {
    /// The OS watcher and what it watches; locked so `set_roots` works from the change callback.
    watcher: Mutex<(RecommendedWatcher, Vec<(PathBuf, RecursiveMode)>)>,
    tx: Sender<Message>,
    ignored: Arc<Mutex<HashMap<PathBuf, Instant>>>,
    /// Watched folders whose real path differs (reached through a symlink), as (real, watched).
    aliases: Arc<Mutex<Vec<(PathBuf, PathBuf)>>>,
}

impl Watcher {
    /// Watches `roots` (directories recursively; for a file, its folder) and calls `on_change` from
    /// the watcher's thread with each batch of changed paths.
    pub fn new(roots: Vec<PathBuf>, on_change: impl Fn(Vec<PathBuf>) + Send + 'static) -> Result<Watcher, String> {
        let (tx, rx) = mpsc::channel::<Message>();
        let ignored: Arc<Mutex<HashMap<PathBuf, Instant>>> = Arc::default();
        let events = tx.clone();
        let aliases: Arc<Mutex<Vec<(PathBuf, PathBuf)>>> = Arc::default();
        let real = aliases.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let real = real.lock().unwrap_or_else(|e| e.into_inner());
            let paths = event.paths.iter().map(|p| watched_path(&normalize(p), &real)).collect();
            let _ = events.send(Message::Changed(paths));
        })
        .map_err(|e| format!("Could not watch files: {e}"))?;

        let skip = ignored.clone();
        std::thread::Builder::new()
            .name("hangar-sync-watch".into())
            .spawn(move || {
                let mut pending = BTreeSet::new();
                let deliver = |pending: &mut BTreeSet<PathBuf>| {
                    let mut skip = skip.lock().unwrap_or_else(|e| e.into_inner());
                    skip.retain(|_, at| at.elapsed() < IGNORE_FOR);
                    pending.retain(|p| skip.remove(p).is_none());
                    drop(skip);
                    if !pending.is_empty() {
                        let batch = std::mem::take(pending).into_iter().collect();
                        // A panic handling one batch must not end this thread, or sync stops for good.
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_change(batch)));
                    }
                };
                // Blocks with no timeout while nothing is pending, so an idle watcher costs nothing.
                while let Ok(first) = rx.recv() {
                    let deadline = Instant::now() + MOST;
                    let mut message = Some(first);
                    loop {
                        match message.take() {
                            Some(Message::Changed(paths)) => pending.extend(paths),
                            Some(Message::Flush(done)) => {
                                deliver(&mut pending);
                                let _ = done.send(());
                                break;
                            }
                            None => {}
                        }
                        match rx.recv_timeout(QUIET.min(deadline.saturating_duration_since(Instant::now()))) {
                            Ok(next) => message = Some(next),
                            Err(RecvTimeoutError::Timeout) => {
                                deliver(&mut pending);
                                break;
                            }
                            Err(RecvTimeoutError::Disconnected) => {
                                deliver(&mut pending);
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("Could not start the file watcher: {e}"))?;

        let this = Watcher { watcher: Mutex::new((watcher, Vec::new())), tx, ignored, aliases };
        this.set_roots(roots)?;
        Ok(this)
    }

    /// Changes what is watched, for when a project's `$path`s change.
    pub fn set_roots(&self, roots: Vec<PathBuf>) -> Result<(), String> {
        let wanted = plan(&roots);
        let mut guard = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        let (watcher, watched) = &mut *guard;
        for (path, mode) in watched.clone() {
            if !wanted.contains(&(path.clone(), mode)) {
                let _ = watcher.unwatch(&path);
            }
        }
        for (path, mode) in &wanted {
            if !watched.contains(&(path.clone(), *mode)) {
                watcher.watch(path, *mode).map_err(|e| format!("Could not watch {}: {e}", path.display()))?;
            }
        }
        // macOS reports changes by real path (a temp folder's /var is /private/var), so changes
        // under a symlinked folder are mapped back to the path it is watched by.
        if cfg!(target_os = "macos") {
            let aliases = wanted.iter().filter_map(|(path, _)| {
                let real = std::fs::canonicalize(path).ok().filter(|real| real != path)?;
                Some((real, path.clone()))
            });
            *self.aliases.lock().unwrap_or_else(|e| e.into_inner()) = aliases.collect();
        }
        *watched = wanted;
        Ok(())
    }

    /// Leaves the next change to `path` out of the batches, for Hangar's own writes. Only for paths
    /// the OS reports: a file written, made, deleted or renamed, not the files inside a renamed
    /// directory. Forgotten after two seconds either way.
    pub fn ignore_next_write(&self, path: &Path) {
        self.ignored.lock().unwrap_or_else(|e| e.into_inner()).insert(normalize(path), Instant::now());
    }

    /// Delivers pending changes now and returns once `on_change` has run for them.
    pub fn flush(&self) {
        let (done, wait) = mpsc::channel();
        if self.tx.send(Message::Flush(done)).is_ok() {
            let _ = wait.recv();
        }
    }
}

/// `path` as reported, under the watched folder it belongs to when it came by a real path (see
/// `Watcher::aliases`).
fn watched_path(path: &Path, aliases: &[(PathBuf, PathBuf)]) -> PathBuf {
    let mapped = aliases.iter().find_map(|(real, watched)| Some(watched.join(path.strip_prefix(real).ok()?)));
    mapped.unwrap_or_else(|| path.to_path_buf())
}

/// What to watch for `roots`: existing directories recursively, anything else through its folder,
/// and nothing already inside a recursively watched directory.
fn plan(roots: &[PathBuf]) -> Vec<(PathBuf, RecursiveMode)> {
    let mut recursive: Vec<PathBuf> = Vec::new();
    let mut flat: Vec<PathBuf> = Vec::new();
    for root in roots {
        let root = normalize(root);
        if root.is_dir() {
            recursive.push(root);
        } else if let Some(parent) = root.parent().filter(|p| p.is_dir()) {
            flat.push(parent.to_path_buf());
        }
    }
    recursive.sort();
    recursive.dedup();
    let covered = |p: &Path, list: &[PathBuf]| list.iter().any(|r| p.starts_with(r) && r != p);
    let recursive: Vec<PathBuf> = recursive.iter().filter(|p| !covered(p, &recursive)).cloned().collect();
    flat.sort();
    flat.dedup();
    flat.retain(|p| !recursive.iter().any(|r| p.starts_with(r)));
    recursive
        .into_iter()
        .map(|p| (p, RecursiveMode::Recursive))
        .chain(flat.into_iter().map(|p| (p, RecursiveMode::NonRecursive)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_reported_by_real_path_maps_to_the_watched_folder() {
        let aliases = [(PathBuf::from("/private/var/game"), PathBuf::from("/var/game"))];
        let mapped = watched_path(Path::new("/private/var/game/src/a.luau"), &aliases);
        assert_eq!(mapped, Path::new("/var/game/src/a.luau"));
        assert_eq!(watched_path(Path::new("/other/b.luau"), &aliases), Path::new("/other/b.luau"));
    }
}

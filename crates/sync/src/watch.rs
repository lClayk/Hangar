//! Watches a tree's files. Event driven (the OS reports changes, nothing polls) and debounced: a
//! batch of changed paths goes out once nothing has changed for 50 ms. Idle, its thread sleeps on a
//! channel.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::vfs::normalize;

const QUIET: Duration = Duration::from_millis(50);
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
}

impl Watcher {
    /// Watches `roots` (directories recursively; for a file, its folder) and calls `on_change` from
    /// the watcher's thread with each batch of changed paths.
    pub fn new(roots: Vec<PathBuf>, on_change: impl Fn(Vec<PathBuf>) + Send + 'static) -> Result<Watcher, String> {
        let (tx, rx) = mpsc::channel::<Message>();
        let ignored: Arc<Mutex<HashMap<PathBuf, Instant>>> = Arc::default();
        let events = tx.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let _ = events.send(Message::Changed(event.paths.iter().map(|p| normalize(p)).collect()));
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
                        on_change(std::mem::take(pending).into_iter().collect());
                    }
                };
                // Blocks with no timeout while nothing is pending, so an idle watcher costs nothing.
                while let Ok(first) = rx.recv() {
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
                        match rx.recv_timeout(QUIET) {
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

        let this = Watcher { watcher: Mutex::new((watcher, Vec::new())), tx, ignored };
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

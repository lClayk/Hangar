//! Watches a tree's files. Event driven (the OS reports changes, nothing polls) and debounced: a
//! batch of changed paths goes out once nothing has changed for 50 ms (20 ms when every change so
//! far only rewrote files), or 500 ms after its first change while changes keep coming. Idle, its
//! thread sleeps on a channel.
//!
//! A burst too big for the OS to report one by one (a `git checkout`, `wally install`, StyLua over
//! the tree), or a failed watch, is never lost: the next batch holds every root instead, which
//! refreshes everything under them, and a failed watch is made again.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use notify::event::ModifyKind;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::vfs::normalize;

const QUIET: Duration = Duration::from_millis(50);
/// The quiet for a batch that only rewrote files, the usual save: nothing appeared, went or moved,
/// so no rename or checkout can still be on its way.
const QUIET_REWRITE: Duration = Duration::from_millis(20);
/// The longest a change waits: a file rewritten faster than QUIET (a tool's log or output beside
/// the project) must not hold back every other edit for as long as it keeps going.
const MOST: Duration = Duration::from_millis(500);
/// How long an ignored write waits for its change to arrive. A write the OS never reports (it can
/// fold events together) must not swallow a real edit to that file later.
const IGNORE_FOR: Duration = Duration::from_secs(2);

/// Why the OS's reports cannot be trusted to be complete.
enum Lost {
    /// More changed than the OS could report; the watch goes on.
    Overflow,
    /// The watch failed with this error, and the OS may have dropped it.
    Failed(String),
}

enum Message {
    /// Changed paths, and whether the change only rewrote them.
    Changed(Vec<PathBuf>, bool),
    Lost(Lost),
    /// Deliver what is pending now, then answer.
    Flush(Sender<()>),
}

/// The OS watcher and what it watches.
struct Os {
    watcher: RecommendedWatcher,
    watched: Vec<(PathBuf, RecursiveMode)>,
    /// The roots last asked for, which a rescan refreshes.
    roots: Vec<PathBuf>,
}

impl Os {
    /// Watches what `roots` needs, leaving alone what is watched already unless `again`.
    fn watch(&mut self, roots: Vec<PathBuf>, again: bool) -> Result<(), String> {
        let wanted = plan(&roots);
        for (path, mode) in &self.watched {
            if again || !wanted.contains(&(path.clone(), *mode)) {
                let _ = self.watcher.unwatch(path);
            }
        }
        for (path, mode) in &wanted {
            if again || !self.watched.contains(&(path.clone(), *mode)) {
                self.watcher.watch(path, *mode).map_err(|e| format!("Could not watch {}: {e}", path.display()))?;
            }
        }
        self.watched = wanted;
        self.roots = roots.iter().map(|root| normalize(root)).collect();
        Ok(())
    }
}

type Log = Arc<OnceLock<Box<dyn Fn(String) + Send + Sync>>>;

pub struct Watcher {
    /// Locked so `set_roots` works from the change callback.
    os: Arc<Mutex<Os>>,
    tx: Sender<Message>,
    ignored: Arc<Mutex<HashMap<PathBuf, Instant>>>,
    /// Watched folders whose real path differs (reached through a symlink), as (real, watched).
    aliases: Arc<Mutex<Vec<(PathBuf, PathBuf)>>>,
    log: Log,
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
            let message = match event {
                Err(error) => Message::Lost(Lost::Failed(error.to_string())),
                Ok(event) if event.need_rescan() => Message::Lost(Lost::Overflow),
                Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
                Ok(event) => {
                    let real = real.lock().unwrap_or_else(|e| e.into_inner());
                    let rewrite = matches!(event.kind, EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any));
                    let paths = event.paths.iter().map(|p| watched_path(&normalize(p), &real)).collect();
                    Message::Changed(paths, rewrite)
                }
            };
            let _ = events.send(message);
        })
        .map_err(|e| format!("Could not watch files: {e}"))?;
        let os = Arc::new(Mutex::new(Os { watcher, watched: Vec::new(), roots: Vec::new() }));
        let log: Log = Arc::default();

        let skip = ignored.clone();
        // Weak: the OS watcher holds a sender, so a strong reference here would keep this thread
        // and the watcher alive for good.
        let (rescan, say) = (Arc::downgrade(&os), log.clone());
        std::thread::Builder::new()
            .name("hangar-sync-watch".into())
            .spawn(move || {
                let mut pending = BTreeSet::new();
                let mut lost: Option<Lost> = None;
                let deliver = |pending: &mut BTreeSet<PathBuf>, lost: &mut Option<Lost>| {
                    if let Some(lost) = lost.take() {
                        pending.extend(rescan_roots(&rescan, &lost, &say));
                    }
                    rewatch(&rescan, pending);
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
                    let mut rewrites = true;
                    loop {
                        match message.take() {
                            Some(Message::Changed(paths, rewrite)) => {
                                pending.extend(paths);
                                rewrites &= rewrite;
                            }
                            // A failure outweighs an overflow: its watch is made again.
                            Some(Message::Lost(why)) => {
                                if !matches!(lost, Some(Lost::Failed(_))) {
                                    lost = Some(why);
                                }
                            }
                            Some(Message::Flush(done)) => {
                                deliver(&mut pending, &mut lost);
                                let _ = done.send(());
                                break;
                            }
                            None => {}
                        }
                        let quiet = if rewrites && lost.is_none() { QUIET_REWRITE } else { QUIET };
                        match rx.recv_timeout(quiet.min(deadline.saturating_duration_since(Instant::now()))) {
                            Ok(next) => message = Some(next),
                            Err(RecvTimeoutError::Timeout) => {
                                deliver(&mut pending, &mut lost);
                                break;
                            }
                            Err(RecvTimeoutError::Disconnected) => {
                                deliver(&mut pending, &mut lost);
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("Could not start the file watcher: {e}"))?;

        let this = Watcher { os, tx, ignored, aliases, log };
        this.set_roots(roots)?;
        Ok(this)
    }

    /// Changes what is watched, for when a project's `$path`s change.
    pub fn set_roots(&self, roots: Vec<PathBuf>) -> Result<(), String> {
        let mut os = self.os.lock().unwrap_or_else(|e| e.into_inner());
        os.watch(roots, false)?;
        // macOS reports changes by real path (a temp folder's /var is /private/var), so changes
        // under a symlinked folder are mapped back to the path it is watched by.
        if cfg!(target_os = "macos") {
            let aliases = os.watched.iter().filter_map(|(path, _)| {
                let real = std::fs::canonicalize(path).ok().filter(|real| real != path)?;
                Some((real, path.clone()))
            });
            *self.aliases.lock().unwrap_or_else(|e| e.into_inner()) = aliases.collect();
        }
        Ok(())
    }

    /// Where to report a rescan (once per burst, from the watcher's thread): the target's log in
    /// the app. Without one it goes to stderr.
    pub fn log_to(&self, log: impl Fn(String) + Send + Sync + 'static) {
        let _ = self.log.set(Box::new(log));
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

/// After lost reports: every root, to refresh everything under them. A failed watch is made again
/// first. Logs one line saying what happened.
fn rescan_roots(os: &Weak<Mutex<Os>>, lost: &Lost, log: &Log) -> Vec<PathBuf> {
    let Some(os) = os.upgrade() else { return Vec::new() };
    let mut os = os.lock().unwrap_or_else(|e| e.into_inner());
    let line: String = match lost {
        Lost::Overflow => "Too many files changed at once to report; reading every synced file again".into(),
        Lost::Failed(error) => {
            let roots = os.roots.clone();
            match os.watch(roots, true) {
                Ok(()) => format!("The file watcher failed ({error}); watching again and reading every synced file"),
                Err(again) => format!("The file watcher failed ({error}) and {again}; reading every synced file"),
            }
        }
    };
    let roots = os.roots.clone();
    drop(os);
    match log.get() {
        Some(log) => log(line),
        None => eprintln!("hangar-sync: {line}"),
    }
    roots
}

/// Watch again each recursively watched root among `changed`, which was deleted or made: one
/// deleted and made again within a batch (`wally install` remaking Packages) would leave the OS
/// watching what is gone, while the roots the tree wants look the same as before.
fn rewatch(os: &Weak<Mutex<Os>>, changed: &BTreeSet<PathBuf>) {
    let Some(os) = os.upgrade() else { return };
    let mut os = os.lock().unwrap_or_else(|e| e.into_inner());
    let Os { watcher, watched, .. } = &mut *os;
    for (path, mode) in watched.iter() {
        if *mode == RecursiveMode::Recursive && changed.contains(path) {
            let _ = watcher.unwatch(path);
            let _ = watcher.watch(path, *mode);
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

    #[test]
    fn lost_reports_refresh_every_root_and_a_failed_watch_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = normalize(dir.path());
        let (tx, rx) = mpsc::channel();
        let watcher = Watcher::new(vec![root.clone()], move |paths| {
            let _ = tx.send(paths);
        })
        .unwrap();
        let (said, lines) = mpsc::channel();
        watcher.log_to(move |line| {
            let _ = said.send(line);
        });
        watcher.tx.send(Message::Lost(Lost::Failed("boom".into()))).unwrap();
        let batch = rx.recv_timeout(Duration::from_secs(5)).expect("the rescan arrives");
        assert!(batch.contains(&root), "{batch:?}");
        assert!(lines.recv_timeout(Duration::from_secs(5)).unwrap().contains("boom"));

        let edit = root.join("Edit.luau");
        std::fs::write(&edit, "return 1").unwrap();
        let mut seen = Vec::new();
        while !seen.contains(&edit) {
            seen.extend(rx.recv_timeout(Duration::from_secs(5)).expect("changes arrive after a rewatch"));
        }
    }
}

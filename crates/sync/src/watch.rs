//! Watches a tree's files. Event driven (the OS reports changes, nothing polls) and debounced: a
//! batch of changed paths goes out once nothing has changed for 50 ms (20 ms when every change so
//! far only rewrote files), or 500 ms after its first change while changes keep coming. Idle, its
//! thread sleeps on a channel.
//!
//! A burst too big for the OS to report one by one (a `git checkout`, `wally install`, StyLua over
//! the tree), or a failed watch, is never lost: the next batch holds every root instead, which
//! refreshes everything under them, and a failed watch is made again. A root that is gone (its
//! folder deleted, or the whole project) is watched through the nearest folder above it that
//! exists, and once it is back the next batch holds it, to read it again whole.
//!
//! A folder only modified (its times or attributes: Windows reports a folder whenever an entry in
//! it is made, deleted or renamed) stays out of the batch: its entries' changes arrive as theirs,
//! and a folder in a batch reads everything under it again.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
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

/// How long the OS may take to report a change, where it cannot be asked (see `Watcher::settle`).
const REPORTED: Duration = Duration::from_millis(30);

/// Why the OS's reports cannot be trusted to be complete.
enum Lost {
    /// More changed than the OS could report; the watch goes on.
    Overflow,
    /// The watch failed with this error, and the OS may have dropped it.
    Failed(String),
}

enum Message {
    /// Changed paths, whether the change only rewrote them, and whether it only modified them (their
    /// content, times or attributes), which for a folder is no change.
    Changed(Vec<PathBuf>, bool, bool),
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
    /// Roots that did not exist or could not be watched at the last watch. Nothing reported what
    /// changed under them meanwhile, so one watched again is read again whole.
    missing: Vec<PathBuf>,
    /// Watched folders whose real path differs (reached through a symlink), as (real, watched).
    aliases: Arc<Mutex<Vec<(PathBuf, PathBuf)>>>,
}

impl Os {
    /// Watches what `roots` needs, leaving alone what is watched already unless `again`. Answers
    /// the roots that came back (missing before, watched now) and the first path it could not
    /// watch, which the next call tries again.
    fn watch(&mut self, roots: Vec<PathBuf>, again: bool) -> (Vec<PathBuf>, Result<(), String>) {
        let (wanted, mut missing) = plan(&roots);
        let desired: HashMap<_, _> = wanted.iter().map(|(p, mode)| (p.as_path(), *mode)).collect();
        for (path, mode) in &self.watched {
            if again || desired.get(path.as_path()) != Some(mode) {
                let _ = self.watcher.unwatch(path);
            }
        }
        let current: HashMap<_, _> = self.watched.iter().map(|(p, mode)| (p.as_path(), *mode)).collect();
        let (mut watched, mut result) = (Vec::new(), Ok(()));
        for (path, mode) in wanted {
            if (again || current.get(path.as_path()) != Some(&mode))
                && let Err(e) = self.watcher.watch(&path, mode)
            {
                if result.is_ok() {
                    result = Err(format!("Could not watch {}: {e}", path.display()));
                }
                missing.extend(roots.iter().filter(|root| root.starts_with(&path)).cloned());
                continue;
            }
            watched.push((path, mode));
        }
        let back = if self.missing.is_empty() {
            Vec::new()
        } else {
            let present: HashSet<_> = roots.iter().collect();
            let absent: HashSet<_> = missing.iter().collect();
            self.missing.iter().filter(|root| present.contains(*root) && !absent.contains(*root)).cloned().collect()
        };
        (self.watched, self.roots, self.missing) = (watched, roots, missing);
        // macOS reports changes by real path (a temp folder's /var is /private/var), so changes
        // under a symlinked folder are mapped back to the path it is watched by.
        if cfg!(target_os = "macos") {
            let aliases = self.watched.iter().filter_map(|(path, _)| {
                let real = std::fs::canonicalize(path).ok().filter(|real| real != path)?;
                Some((real, path.clone()))
            });
            *self.aliases.lock().unwrap_or_else(|e| e.into_inner()) = aliases.collect();
        }
        (back, result)
    }
}

type Log = Arc<OnceLock<Box<dyn Fn(String) + Send + Sync>>>;

pub struct Watcher {
    /// Locked so `set_roots` works from the change callback.
    os: Arc<Mutex<Os>>,
    tx: Sender<Message>,
    ignored: Arc<Mutex<HashMap<PathBuf, Instant>>>,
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
                    let modified = rewrite || matches!(event.kind, EventKind::Modify(ModifyKind::Metadata(_)));
                    let paths = event.paths.iter().map(|p| watched_path(&normalize(p), &real)).collect();
                    Message::Changed(paths, rewrite, modified)
                }
            };
            let _ = events.send(message);
        })
        .map_err(|e| format!("Could not watch files: {e}"))?;
        let os = Os { watcher, watched: Vec::new(), roots: Vec::new(), missing: Vec::new(), aliases };
        let os = Arc::new(Mutex::new(os));
        let log: Log = Arc::default();

        let skip = ignored.clone();
        // Weak: the OS watcher holds a sender, so a strong reference here would keep this thread
        // and the watcher alive for good.
        let (rescan, say) = (Arc::downgrade(&os), log.clone());
        std::thread::Builder::new()
            .name("hangar-sync-watch".into())
            .spawn(move || {
                let mut pending = BTreeSet::new();
                // Pending paths something other than a modification reported: made, deleted, moved.
                let mut moved = HashSet::new();
                let mut lost: Option<Lost> = None;
                let deliver = |pending: &mut BTreeSet<PathBuf>,
                               moved: &mut HashSet<PathBuf>,
                               lost: &mut Option<Lost>| {
                    pending.retain(|path| moved.contains(path) || !path.is_dir());
                    moved.clear();
                    let rescan_all = lost.take().map(|lost| rescan_roots(&rescan, &lost, &say));
                    pending.extend(rescan_all.iter().flatten().cloned());
                    let back = rewatch(&rescan, pending);
                    let mut skip = skip.lock().unwrap_or_else(|e| e.into_inner());
                    skip.retain(|_, at| at.elapsed() < IGNORE_FOR);
                    let ignored: Vec<PathBuf> = pending.iter().filter(|p| skip.remove(*p).is_some()).cloned().collect();
                    drop(skip);
                    for path in ignored.iter().filter(|path| as_written(path)) {
                        pending.remove(path);
                    }
                    // A watch gap takes precedence over an echo we expected: other edits under
                    // the very same root may have gone unreported.
                    pending.extend(back);
                    pending.extend(rescan_all.into_iter().flatten());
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
                            Some(Message::Changed(paths, rewrite, modified)) => {
                                if !modified {
                                    moved.extend(paths.iter().cloned());
                                }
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
                                deliver(&mut pending, &mut moved, &mut lost);
                                let _ = done.send(());
                                break;
                            }
                            None => {}
                        }
                        // recv_timeout(0) still returns the next queued message. A continuous
                        // backlog must not postpone delivery until the queue runs dry.
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            deliver(&mut pending, &mut moved, &mut lost);
                            break;
                        };
                        let quiet = if rewrites && lost.is_none() { QUIET_REWRITE } else { QUIET };
                        match rx.recv_timeout(quiet.min(left)) {
                            Ok(next) => message = Some(next),
                            Err(RecvTimeoutError::Timeout) => {
                                deliver(&mut pending, &mut moved, &mut lost);
                                break;
                            }
                            Err(RecvTimeoutError::Disconnected) => {
                                deliver(&mut pending, &mut moved, &mut lost);
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("Could not start the file watcher: {e}"))?;

        let this = Watcher { os, tx, ignored, log };
        this.set_roots(roots)?;
        Ok(this)
    }

    /// Changes what is watched, for when a project's `$path`s change.
    pub fn set_roots(&self, roots: Vec<PathBuf>) -> Result<(), String> {
        let mut os = self.os.lock().unwrap_or_else(|e| e.into_inner());
        // The watcher already handled root replacements before delivering this batch. Most
        // refreshes hand us exactly the same normalized roots.
        if os.roots == roots && os.missing.is_empty() {
            return Ok(());
        }
        let roots = roots.iter().map(|root| normalize(root)).collect();
        let (back, result) = os.watch(roots, false);
        if !back.is_empty() {
            let _ = self.tx.send(Message::Changed(back, false, false));
        }
        result
    }

    /// Where to report a rescan (once per burst, from the watcher's thread): the target's log in
    /// the app. Without one it goes to stderr.
    pub fn log_to(&self, log: impl Fn(String) + Send + Sync + 'static) {
        let _ = self.log.set(Box::new(log));
    }

    /// Leaves the next change to `path` out of the batches, for Hangar's own writes. Only for paths
    /// the OS reports: a file written, made, deleted or renamed, not the files inside a renamed
    /// directory. Forgotten after two seconds either way. A file writeback wrote or deleted goes
    /// out after all when it no longer holds what writeback left there (see `wrote`).
    pub fn ignore_next_write(&self, path: &Path) {
        self.ignored.lock().unwrap_or_else(|e| e.into_inner()).insert(normalize(path), Instant::now());
    }

    /// Delivers every change made before this call, a file written right before it too, and returns
    /// once `on_change` has run for them. For its own drives Windows hands each change to the thread
    /// waiting for them as it is made, which takes it before anything it is asked later. Asked just
    /// as it was busy, it may answer first, so it is asked again once it had time to wait, and once
    /// more for a computer so busy that it had none. Another OS, and a server's or a virtual
    /// machine's drive, is given time to report.
    pub fn settle(&self) {
        if self.os.lock().unwrap_or_else(|e| e.into_inner()).roots.iter().all(|root| reports_at_once(root)) {
            for pause in [0, 1, 1] {
                std::thread::sleep(Duration::from_millis(pause));
                let _ = self.os.lock().unwrap_or_else(|e| e.into_inner()).watcher.watched_paths();
            }
        } else {
            std::thread::sleep(REPORTED);
        }
        self.flush();
    }

    /// Delivers the changes reported so far now and returns once `on_change` has run for them.
    pub fn flush(&self) {
        let (done, wait) = mpsc::channel();
        if self.tx.send(Message::Flush(done)).is_ok() {
            let _ = wait.recv();
        }
    }
}

/// Whether `root` is on a drive of this computer, whose changes Windows reports as they are made.
#[cfg(windows)]
fn reports_at_once(root: &Path) -> bool {
    use std::path::{Component, Prefix};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = root.components().next() else { return false };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else { return false };
    let drive = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: a plain query of a path that ends in a zero and outlives the call.
    unsafe { GetDriveTypeW(drive.as_ptr()) != DRIVE_REMOTE }
}

#[cfg(not(windows))]
fn reports_at_once(_: &Path) -> bool {
    false
}

/// What writeback left at each path it just wrote: a hash of the bytes, or None for nothing there.
/// A change to a path writeback asked to ignore still goes out when the path holds something else,
/// so an edit saved right after Hangar's write is not dropped with it. One entry per path, each
/// replaced by the next write there. Expired entries are swept on writes, with no idle timer.
static WROTE: LazyLock<Mutex<Noted>> = LazyLock::new(|| Mutex::new(Noted::default()));

#[derive(Default)]
struct Noted {
    paths: HashMap<PathBuf, (Option<u64>, Instant)>,
    last_sweep: Option<Instant>,
}

impl Noted {
    fn record(&mut self, path: PathBuf, hash: Option<u64>, now: Instant) {
        // Sweep at most once per expiry interval. A paste may write thousands of files.
        if self.last_sweep.is_none_or(|last| now.duration_since(last) >= IGNORE_FOR) {
            self.paths.retain(|_, (_, at)| now.duration_since(*at) < IGNORE_FOR);
            self.last_sweep = Some(now);
        }
        self.paths.insert(path, (hash, now));
    }

    fn take(&mut self, path: &Path, now: Instant) -> Option<Option<u64>> {
        let (expected, at) = self.paths.remove(path)?;
        (now.duration_since(at) < IGNORE_FOR).then_some(expected)
    }
}

/// Notes what writeback leaves at `path` (its fingerprint, or None when it deletes it).
pub(crate) fn wrote(path: &Path, hash: Option<u64>) {
    let path = normalize(path);
    WROTE.lock().unwrap_or_else(|e| e.into_inner()).record(path, hash, Instant::now());
}

/// Whether an ignored change at `path` was Hangar's own: the path holds what writeback noted for it
/// (see `WROTE`), or writeback noted nothing (the sourcemap, a folder made or moved).
fn as_written(path: &Path) -> bool {
    let noted = WROTE.lock().unwrap_or_else(|e| e.into_inner()).take(path, Instant::now());
    match noted {
        None => true,
        Some(None) => matches!(path.try_exists(), Ok(false)),
        Some(Some(expected)) => std::fs::read(path).is_ok_and(|bytes| fingerprint(&bytes) == expected),
    }
}

pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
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
            match os.watch(roots, true).1 {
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

/// Brings the watches up to date before a batch goes out, and answers the roots that came back,
/// for the batch to read again whole (see `Os::missing`). A watched folder among `changed` was
/// deleted or made, so it is watched again: one deleted and made again within a batch (`wally
/// install` remaking Packages) would leave the OS watching what is gone. One gone for good is
/// watched through the folder above it instead, and one that failed is tried again.
fn rewatch(os: &Weak<Mutex<Os>>, changed: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let Some(os) = os.upgrade() else { return Vec::new() };
    let mut os = os.lock().unwrap_or_else(|e| e.into_inner());
    // A flush without events or a save below a healthy watch changes no subscriptions.
    // Always retry missing watches, even on an empty flush.
    if os.missing.is_empty() && !affects_roots(&os.roots, changed) {
        return Vec::new();
    }
    let Os { watcher, watched, .. } = &mut *os;
    watched.retain(|(path, _)| {
        let stale = path.ancestors().any(|parent| changed.contains(parent));
        if stale {
            let _ = watcher.unwatch(path);
        }
        !stale
    });
    let roots = os.roots.clone();
    os.watch(roots, false).0
}

fn affects_roots(roots: &[PathBuf], changed: &BTreeSet<PathBuf>) -> bool {
    !changed.is_empty() && roots.iter().any(|root| root.ancestors().any(|p| changed.contains(p)))
}

/// `path` as reported, under the watched folder it belongs to when it came by a real path (see
/// `Os::aliases`).
fn watched_path(path: &Path, aliases: &[(PathBuf, PathBuf)]) -> PathBuf {
    let mapped = aliases.iter().find_map(|(real, watched)| Some(watched.join(path.strip_prefix(real).ok()?)));
    mapped.unwrap_or_else(|| path.to_path_buf())
}

/// What to watch for `roots`, and which of them do not exist: existing directories recursively,
/// anything else through the nearest folder above it that exists (a file's own folder, or for one
/// that is gone, the folder that will report it or a folder on its way coming back), and nothing
/// already inside a recursively watched directory.
fn plan(roots: &[PathBuf]) -> (Vec<(PathBuf, RecursiveMode)>, Vec<PathBuf>) {
    let mut recursive: Vec<PathBuf> = Vec::new();
    let mut flat: Vec<PathBuf> = Vec::new();
    let mut missing: Vec<PathBuf> = Vec::new();
    for root in roots {
        let meta = std::fs::metadata(root);
        if meta.as_ref().is_ok_and(|m| m.is_dir()) {
            recursive.push(root.clone());
            continue;
        }
        if let Some(folder) = root.ancestors().skip(1).find(|folder| folder.is_dir()) {
            flat.push(folder.to_path_buf());
        }
        if meta.is_err() {
            missing.push(root.clone());
        }
    }
    recursive.sort();
    recursive.dedup();
    let directories: HashSet<&Path> = recursive.iter().map(PathBuf::as_path).collect();
    let covered = |p: &Path| p.ancestors().any(|a| directories.contains(a));
    flat.sort();
    flat.dedup();
    flat.retain(|p| !covered(p));
    let watches = recursive
        .iter()
        .filter(|p| p.parent().is_none_or(|parent| !covered(parent)))
        .cloned()
        .map(|p| (p, RecursiveMode::Recursive))
        .chain(flat.into_iter().map(|p| (p, RecursiveMode::NonRecursive)))
        .collect();
    (watches, missing)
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
    fn only_a_root_or_ancestor_change_needs_a_new_watch_plan() {
        let root = normalize(Path::new("game"));
        let roots: Vec<_> = (0..256).map(|i| root.join(format!("dir{i}"))).collect();
        assert!(!affects_roots(&roots, &BTreeSet::new()));
        assert!(!affects_roots(&roots, &BTreeSet::from([roots[0].join("edit.luau")])));
        assert!(affects_roots(&roots, &BTreeSet::from([roots[255].clone()])));
        assert!(affects_roots(&roots, &BTreeSet::from([root])));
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
        watcher.ignore_next_write(&root);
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

    #[test]
    fn a_root_gone_is_watched_from_the_folder_above_and_read_whole_once_back() {
        let dir = tempfile::tempdir().unwrap();
        let base = normalize(dir.path());
        let game = base.join("game");
        let roots = vec![game.join("src"), game.join("default.project.json")];
        let make = || {
            std::fs::create_dir_all(&roots[0]).unwrap();
            std::fs::write(&roots[1], "{}").unwrap();
        };
        make();
        let watcher = notify::recommended_watcher(|_: notify::Result<notify::Event>| {}).unwrap();
        let os = Os { watcher, watched: Vec::new(), roots: Vec::new(), missing: Vec::new(), aliases: Arc::default() };
        let os = Arc::new(Mutex::new(os));
        let watched = || os.lock().unwrap().watched.clone();
        assert_eq!(os.lock().unwrap().watch(roots.clone(), false), (Vec::new(), Ok(())));

        // The whole project deleted: the folder above it reports it coming back.
        std::fs::remove_dir_all(&game).unwrap();
        assert!(rewatch(&Arc::downgrade(&os), &BTreeSet::from([game.clone(), roots[0].clone()])).is_empty());
        assert_eq!(watched(), [(base, RecursiveMode::NonRecursive)]);

        // Back: watched again, and read again whole, as nothing reported what changed meanwhile.
        make();
        assert_eq!(rewatch(&Arc::downgrade(&os), &BTreeSet::from([game.clone()])), roots);
        assert_eq!(watched(), [(roots[0].clone(), RecursiveMode::Recursive), (game, RecursiveMode::NonRecursive)]);
        assert!(rewatch(&Arc::downgrade(&os), &BTreeSet::new()).is_empty(), "once");
    }

    #[test]
    fn a_write_whose_change_never_arrives_is_forgotten() {
        // The OS folded its change into another, it came after the ignore ran out, or nothing
        // watches the file: what writeback noted must not stay for good.
        let mut noted = Noted::default();
        let (old, new) = (Path::new("Old.luau"), Path::new("New.luau"));
        let start = Instant::now();
        noted.record(old.into(), Some(1), start);
        noted.record(new.into(), None, start + IGNORE_FOR / 2);
        noted.record("Other.luau".into(), Some(2), start + IGNORE_FOR);
        assert!(!noted.paths.contains_key(old));
        // The deletion expires between sweeps, even if the change arrives before the next write.
        assert_eq!(noted.take(new, start + IGNORE_FOR + IGNORE_FOR / 2), None);
        assert_eq!(noted.take(Path::new("Other.luau"), start + IGNORE_FOR + IGNORE_FOR / 2), Some(Some(2)));
    }

    #[test]
    fn an_edit_right_after_writeback_wrote_the_file_still_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let root = normalize(dir.path());
        std::fs::write(root.join("default.project.json"), r#"{"name": "Game", "tree": {"$path": "src"}}"#).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let (ours, theirs) = (root.join("src").join("Ours.luau"), root.join("src").join("Theirs.luau"));
        for file in [&ours, &theirs] {
            std::fs::write(file, "return 0").unwrap();
        }
        let mut tree = crate::Tree::open(&root.join("default.project.json")).unwrap();
        let (tx, rx) = mpsc::channel();
        let watcher = Watcher::new(vec![root.join("src")], move |paths| {
            let _ = tx.send(paths);
        })
        .unwrap();
        let edit =
            |file: &PathBuf| crate::Change::Source { id: tree.made_from(file)[0].clone(), source: "return 1".into() };
        let changes = [edit(&ours), edit(&theirs)];
        tree.write_back(&changes, None, &|path| watcher.ignore_next_write(path));
        // The user saves over one of them before the watcher's batch goes out.
        std::fs::write(&theirs, "return 'mine'").unwrap();
        let mut seen = Vec::new();
        while !seen.contains(&theirs) {
            seen.extend(rx.recv_timeout(Duration::from_secs(5)).expect("the user's edit arrives"));
        }
        assert!(!seen.contains(&ours), "writeback's own write stays out: {seen:?}");
    }
}

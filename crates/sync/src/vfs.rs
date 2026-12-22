//! A cache of what the tree read from disk: directory listings, path kinds and parsed files. A
//! refresh invalidates only the changed paths, so rebuilding the tree reads and parses only those.
//! A file that fails to parse keeps its last good content and reports the error.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use rustc_hash::FxHashMap;

use crate::project::{Meta, Project};
use crate::snapshot::{Dialect, Middleware, Node, parse};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    File,
    Dir,
    /// A directory a symlink or junction in its folder's listing leads to, which may hold that
    /// folder (see `Builder::linked`).
    Link,
}

/// A directory's entries, sorted by name. Names that are not UTF-8 are skipped.
#[derive(Default)]
pub(crate) struct Listing {
    entries: Vec<(String, Kind)>,
    /// The names in lowercase, made when a name that is not one of them is first asked for.
    lower: OnceLock<HashSet<String>>,
}

impl std::ops::Deref for Listing {
    type Target = [(String, Kind)];

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl Listing {
    pub fn read(dir: &Path) -> Listing {
        let mut entries: Vec<(String, Kind)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let kind = match entry.file_type().ok()? {
                    kind if kind.is_dir() => Kind::Dir,
                    kind if kind.is_symlink() && entry.path().is_dir() => Kind::Link,
                    _ => Kind::File,
                };
                Some((name, kind))
            })
            .collect();
        entries.sort();
        Listing { entries, lower: OnceLock::new() }
    }

    /// Whether the disk may still find `name`, which no entry is called: in another case, as on
    /// Windows and macOS. Anything else is not there, without asking the disk.
    fn may_find(&self, name: &str) -> bool {
        let lower = || self.entries.iter().map(|(name, _)| name.to_lowercase()).collect();
        !name.is_ascii() || self.lower.get_or_init(lower).contains(&name.to_ascii_lowercase())
    }
}

/// A file as read from the disk: what it parsed to, or why it did not.
pub(crate) type Read = io::Result<Result<Parsed, String>>;

pub(crate) fn read(path: &Path, how: Middleware, dialect: Dialect) -> Read {
    std::fs::read(path).map(|bytes| parse(how, dialect, path, &bytes))
}

/// A file's parsed content.
pub(crate) enum Parsed {
    /// A text file, shared with every tree that read the same text (see `shared_text`).
    Text {
        hash: u64,
        text: Arc<str>,
    },
    /// A file's instance, and what it left out (a `.model.json` property Argon skips), which each
    /// build that reads it lists.
    Node(Node, Vec<String>),
    /// A JSON file holding no value (empty, whitespace or comments only): it makes no instance.
    Empty,
    Meta(Meta),
    Project(Project),
}

struct FileEntry {
    parsed: Option<Arc<Parsed>>,
    fresh: bool,
    /// Loaded by the current build; [`Vfs::prune`] drops the rest.
    used: bool,
}

/// A directory's or file's node as the last build made it, and the errors building it reported.
/// A build that reaches it again, with nothing under it changed, takes the same subtree and reports
/// the errors again, so the diff skips it by pointer instead of comparing every script.
pub(crate) struct Subtree {
    /// The project files being loaded when it was built (see `Builder::loading`): their rules
    /// made it, so only a build at the same place takes it.
    pub stack: Arc<Vec<PathBuf>>,
    pub node: Arc<Node>,
    pub errors: Vec<(PathBuf, String)>,
    /// Made from a file, which a meta file beside it (`Door.meta.json`) also describes.
    pub file: bool,
}

/// How far an invalidation reached, which decides how much the next build does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Reach {
    /// Nothing the tree read.
    Nothing,
    /// Only files the tree had loaded, all still there: no listing changed, so no file can have
    /// stopped being read and the build need not prune.
    Files,
    /// Anything else: new, deleted or moved paths, directories, project files.
    More,
}

#[derive(Default)]
pub(crate) struct Vfs {
    kinds: FxHashMap<PathBuf, Option<Kind>>,
    dirs: FxHashMap<PathBuf, Arc<Listing>>,
    files: FxHashMap<PathBuf, FileEntry>,
    /// Usually empty. Reporting a save should not visit every successfully parsed file.
    errors: HashMap<PathBuf, String>,
    /// Directories and files whose subtree reads no project file, by path.
    subtrees: FxHashMap<PathBuf, Subtree>,
    /// The subtrees the current build took: their files stay cached though it never loaded them.
    reused: Vec<PathBuf>,
    /// Files read ahead of the current build asking for them (see `Builder::read_ahead`), with how.
    ahead: FxHashMap<PathBuf, (Middleware, Box<Read>)>,
    /// How many paths the last invalidation was of.
    changed: usize,
    /// The current build may read many files.
    many: bool,
}

/// From this many changed files on, they are read ahead.
const MANY: usize = 8;

/// A normalized path's bytes: comparing them at separators matches `starts_with`, and hashing
/// bytes is far cheaper than hashing a Path's components.
fn bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_encoded_bytes()
}

/// Normalized paths, for telling whether a path is one of them ([`Within::has`]) or under one
/// ([`Within::holds`]).
struct Within<'a> {
    paths: HashSet<&'a [u8]>,
    /// Each length a path has, sorted, so a check hashes only what can match.
    lens: Vec<usize>,
}

impl<'a> Within<'a> {
    fn new(paths: impl Iterator<Item = &'a Path>) -> Within<'a> {
        let paths: HashSet<&[u8]> = paths.map(bytes).collect();
        let mut lens: Vec<usize> = paths.iter().map(|p| p.len()).collect();
        lens.sort_unstable();
        lens.dedup();
        Within { paths, lens }
    }

    fn has(&self, p: &Path) -> bool {
        let p = bytes(p);
        self.lens.binary_search(&p.len()).is_ok() && self.paths.contains(p)
    }

    fn holds(&self, p: &Path) -> bool {
        let p = bytes(p);
        let at = |n: usize| n == p.len() || std::path::is_separator(p[n] as char);
        self.lens.iter().take_while(|n| **n <= p.len()).any(|n| at(*n) && self.paths.contains(&p[..*n]))
    }
}

/// Lanes share identical source files. Hash the bytes once outside the lock so growing
/// the table or retiring an old version never rescans whole scripts.
static TEXTS: LazyLock<Mutex<HashMap<u64, Arc<str>>>> = LazyLock::new(Mutex::default);

pub(crate) fn shared_text(source: &str) -> Parsed {
    let hash = crate::watch::fingerprint(source.as_bytes());
    let mut texts = TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    let text = intern(&mut texts, hash, source);
    Parsed::Text { hash, text }
}

fn intern(texts: &mut HashMap<u64, Arc<str>>, hash: u64, source: &str) -> Arc<str> {
    match texts.entry(hash) {
        Entry::Vacant(slot) => slot.insert(Arc::from(source)).clone(),
        Entry::Occupied(slot) if slot.get().as_ref() == source => slot.get().clone(),
        // A collision only costs sharing. Never substitute another file's contents.
        Entry::Occupied(_) => Arc::from(source),
    }
}

/// A rewrite retires at most one text. Only structural changes and closing a tree can retire
/// many at once, so leave a full sweep for those.
fn replaced(previous: Arc<Parsed>) {
    if let Parsed::Text { hash, text } = &*previous {
        let mut texts = TEXTS.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::strong_count(text) == 2
            && let Entry::Occupied(slot) = texts.entry(*hash)
            && Arc::ptr_eq(slot.get(), text)
        {
            slot.remove();
        }
        drop(previous);
    }
}

fn forget_unshared_texts() {
    TEXTS.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, text| Arc::strong_count(text) > 1);
}

impl Drop for Vfs {
    fn drop(&mut self) {
        self.files.clear();
        forget_unshared_texts();
    }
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

/// `path` (relative to `base`, or absolute) when it names something inside `base`, never `base`
/// itself: what an agent or Studio names must not reach outside the folder it works in. Names
/// compare in any ASCII case, as on Windows.
pub fn inside(base: &Path, path: &Path) -> Option<PathBuf> {
    let base = normalize(base);
    let out = normalize(&base.join(path));
    let mut rest = out.components();
    for part in base.components() {
        rest.next().filter(|next| next.as_os_str().eq_ignore_ascii_case(part.as_os_str()))?;
    }
    rest.next().is_some().then_some(out)
}

impl Vfs {
    /// The last successfully loaded bytes of a script or text file, before newline conversion.
    pub fn cached_text(&self, path: &Path) -> Option<&str> {
        match self.files.get(path)?.parsed.as_deref()? {
            Parsed::Text { text, .. } => Some(text),
            _ => None,
        }
    }

    /// Whether `path` is a file or a directory, or `None` when it does not exist.
    pub fn kind(&mut self, path: &Path) -> Option<Kind> {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
            && let Some(list) = self.dirs.get(parent)
        {
            match list.binary_search_by(|(n, _)| n.as_str().cmp(name)) {
                Ok(at) => return Some(list[at].1),
                // Most scripts have no meta file, and asking the disk about each took as long as
                // reading them.
                Err(_) if !list.may_find(name) => return None,
                Err(_) => {}
            }
        }
        *self.kinds.entry(path.to_path_buf()).or_insert_with(|| {
            let meta = std::fs::metadata(path).ok()?;
            Some(if meta.is_dir() { Kind::Dir } else { Kind::File })
        })
    }

    /// A directory's entries.
    pub fn list(&mut self, dir: &Path) -> Arc<Listing> {
        self.dirs.entry(dir.to_path_buf()).or_insert_with(|| Arc::new(Listing::read(dir))).clone()
    }

    /// Whether the current build may read enough files for reading them ahead to pay.
    pub fn reads_many(&self) -> bool {
        self.many
    }

    /// A directory's entries, when they are cached.
    pub fn listed(&self, dir: &Path) -> Option<&Arc<Listing>> {
        self.dirs.get(dir)
    }

    /// Whether the current build takes the directory or file `path` as it is cached, without reading it.
    pub fn has(&self, path: &Path, stack: &[PathBuf]) -> bool {
        self.subtrees.get(path).is_some_and(|s| *s.stack == stack) || self.files.get(path).is_some_and(|e| e.fresh)
    }

    /// Takes a directory's entries read ahead.
    pub fn list_ahead(&mut self, dir: PathBuf, list: Arc<Listing>) {
        self.dirs.insert(dir, list);
    }

    /// Takes a file read ahead as `how`, for `load`.
    pub fn read_ahead(&mut self, path: PathBuf, how: Middleware, read: Box<Read>) {
        self.ahead.insert(path, (how, read));
    }

    /// The content of the file, parsed as `how`: cached, or read and parsed now. `None` when it does
    /// not exist, or has never parsed.
    pub fn load(&mut self, path: &Path, how: Middleware, dialect: Dialect) -> Option<Arc<Parsed>> {
        if let Some(entry) = self.files.get_mut(path).filter(|e| e.fresh) {
            entry.used = true;
            return entry.parsed.clone();
        }
        let ahead = self.ahead.remove(path).filter(|(as_, _)| *as_ == how);
        let result = match ahead.map_or_else(|| read(path, how, dialect), |(_, read)| *read) {
            Ok(parsed) => parsed,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.files.remove(path);
                self.errors.remove(path);
                return None;
            }
            Err(e) => Err(format!("could not read the file: {e}")),
        };
        let entry = self.files.entry(path.to_path_buf()).or_insert(FileEntry { parsed: None, fresh: true, used: true });
        entry.fresh = true;
        entry.used = true;
        match result {
            Ok(parsed) => {
                if let Some(old) = entry.parsed.replace(Arc::new(parsed)) {
                    replaced(old);
                }
                self.errors.remove(path);
            }
            Err(e) => {
                self.errors.insert(path.to_path_buf(), e);
            }
        }
        entry.parsed.clone()
    }

    /// Forgets what is cached for each of `paths`, everything under them and their parents'
    /// listings, and says how far that reached (see `Reach`). An edit to files the tree loaded,
    /// the usual change, touches only their entries; anything else takes one pass over the cache
    /// for the whole batch: a checkout touching hundreds of files must not scan it once per file.
    pub fn invalidate(&mut self, paths: &[PathBuf]) -> Reach {
        self.changed = paths.len();
        let project = paths.iter().any(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(crate::is_project_file));
        if !project && !paths.is_empty() && paths.iter().all(|p| self.files.contains_key(p) && p.is_file()) {
            let mut beside: HashSet<&Path> = HashSet::new();
            for path in paths {
                self.kinds.remove(path);
                if let Some(entry) = self.files.get_mut(path) {
                    entry.fresh = false;
                }
                if self.subtrees.remove(path).is_none() {
                    // A meta file has no subtree of its own. Invalidate its siblings in one
                    // pass for the whole batch, even when hundreds of meta files changed.
                    beside.extend(path.parent());
                }
                for holder in path.ancestors().skip(1) {
                    self.subtrees.remove(holder);
                }
            }
            if !beside.is_empty() {
                self.subtrees.retain(|p, s| !s.file || p.parent().is_none_or(|dir| !beside.contains(dir)));
            }
            return Reach::Files;
        }
        let changed = Within::new(paths.iter().map(PathBuf::as_path));
        let parents = Within::new(paths.iter().filter_map(|p| p.parent()));
        let under = |p: &Path| changed.holds(p);
        // A project file's rules make every subtree below it; any other path only the directories
        // that hold it or that it holds, and the files beside it when no node came from it (a meta
        // file, or a file new or gone).
        if project {
            self.subtrees.clear();
        }
        let holding = Within::new(paths.iter().flat_map(|p| p.ancestors().skip(1)));
        let loose = Within::new(paths.iter().filter(|p| !self.subtrees.contains_key(*p)).filter_map(|p| p.parent()));
        let beside = |p: &Path, s: &Subtree| s.file && p.parent().is_some_and(|dir| loose.has(dir));
        self.subtrees.retain(|p, s| !under(p) && !holding.has(p) && !beside(p, s));
        let mut relevant = false;
        self.kinds.retain(|p, _| {
            let hit = under(p);
            relevant |= hit;
            !hit
        });
        self.dirs.retain(|p, _| {
            let hit = under(p) || parents.has(p);
            relevant |= hit;
            !hit
        });
        for (p, entry) in &mut self.files {
            if under(p) {
                entry.fresh = false;
                relevant = true;
            }
        }
        if relevant { Reach::More } else { Reach::Nothing }
    }

    /// Starts a build: files it does not load are dropped by [`Vfs::prune`] after it.
    pub fn begin(&mut self, reach: Reach) {
        if reach != Reach::Files {
            self.files.values_mut().for_each(|e| e.used = false);
        }
        self.reused.clear();
        self.ahead.clear();
        self.many = reach != Reach::Files || self.changed >= MANY;
    }

    /// Ends a build: drops the files it did not load (keeping those under a subtree it took), and
    /// the texts no tree holds any more. After a build of `Reach::Files` no file stopped being read.
    pub fn prune(&mut self, reach: Reach) {
        self.ahead.clear();
        if reach != Reach::Files {
            let reused = Within::new(self.reused.iter().map(PathBuf::as_path));
            self.files.retain(|p, e| e.used || reused.holds(p));
            self.errors.retain(|p, _| self.files.contains_key(p));
            forget_unshared_texts();
        }
    }

    /// The subtree of the directory or file `path` from an earlier build, when nothing it read
    /// changed since and it was built with the same project files loading.
    pub fn subtree(&mut self, path: &Path, stack: &[PathBuf]) -> Option<&Subtree> {
        let subtree = self.subtrees.get(path).filter(|s| *s.stack == stack)?;
        self.reused.push(path.to_path_buf());
        // A file's node also read the meta file beside it.
        self.reused.extend(subtree.node.meta.clone());
        Some(subtree)
    }

    /// Keeps a subtree for later builds (see [`Vfs::subtree`]).
    pub fn keep(&mut self, path: &Path, subtree: Subtree) {
        self.subtrees.insert(path.to_path_buf(), subtree);
    }

    /// Files that failed to load, with the reason.
    pub fn errors(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.errors.iter().map(|(p, message)| (p.as_path(), message.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_scripts_share_storage_even_after_a_hash_collision() {
        let mut texts = HashMap::new();
        let original = intern(&mut texts, 7, "return 1");
        let other = intern(&mut texts, 7, "return 2");
        assert_eq!(&*other, "return 2");
        assert!(Arc::ptr_eq(&original, &intern(&mut texts, 7, "return 1")));
    }

    #[test]
    fn a_name_no_listing_holds_is_not_asked_of_the_disk_unless_in_another_case() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Door.luau"), "").unwrap();
        let mut vfs = Vfs::default();
        assert_eq!(vfs.list(dir.path()).len(), 1);
        std::fs::write(dir.path().join("Door.meta.json"), "").unwrap();
        assert_eq!(vfs.kind(&dir.path().join("Door.meta.json")), None, "as listed");
        assert_eq!(vfs.kind(&dir.path().join("Door.luau")), Some(Kind::File));
        let other = dir.path().join("door.LUAU");
        assert_eq!(vfs.kind(&other).is_some(), other.exists(), "as the disk finds it");
        assert_eq!(vfs.invalidate(&[dir.path().join("Door.meta.json")]), Reach::More);
        vfs.list(dir.path());
        assert_eq!(vfs.kind(&dir.path().join("Door.meta.json")), Some(Kind::File));
    }

    #[test]
    fn invalidate_hits_paths_under_a_change_and_its_parent_listing_only() {
        let dir = normalize(Path::new("project"));
        let (src, a, ab) = (dir.join("src"), dir.join("src/a"), dir.join("src/ab"));
        let mut vfs = Vfs::default();
        for path in [&src, &a, &ab] {
            vfs.dirs.insert(path.clone(), Arc::default());
        }
        for file in [a.join("x.luau"), ab.join("y.luau")] {
            vfs.files.insert(file, FileEntry { parsed: None, fresh: true, used: true });
        }
        assert_eq!(vfs.invalidate(std::slice::from_ref(&a)), Reach::More);
        let mut dirs: Vec<_> = vfs.dirs.keys().cloned().collect();
        dirs.sort();
        assert_eq!(dirs, vec![ab.clone()], "a and its parent's listing go, ab stays");
        assert!(!vfs.files[&a.join("x.luau")].fresh);
        assert!(vfs.files[&ab.join("y.luau")].fresh);
        assert_eq!(vfs.invalidate(&[dir.join("elsewhere")]), Reach::Nothing);
    }

    #[test]
    fn inside_keeps_paths_within_their_folder() {
        let base = normalize(Path::new("project"));
        assert_eq!(inside(&base, Path::new("out/Game.rbxl")), Some(base.join("out").join("Game.rbxl")));
        let upper = PathBuf::from(base.to_string_lossy().to_uppercase()).join("x");
        assert!(inside(&base, &upper).is_some(), "any case");
        for outside in ["", ".", "../x", "out/../../x", "../project2/x"] {
            assert_eq!(inside(&base, Path::new(outside)), None, "{outside}");
        }
        assert_eq!(inside(&base, &normalize(Path::new("elsewhere/x"))), None);
    }
}

//! The writeback journal: before Hangar overwrites or deletes a file for a Studio edit, it copies
//! the old content here, so a bad writeback can be undone by hand. One entry per batch of Studio
//! changes, a folder named for when it was written (UTC, `20261130-142501-123`), holding the old
//! files at their paths inside the project folder and `changes.txt`, a line per file written.
//! The newest [`JOURNAL_ENTRIES`] entries are kept, and older ones that hold a deleted file, up to
//! [`JOURNAL_BYTES`] in all (the newest always). Use files keeps a copy of what it replaces in
//! Studio here too ([`keep_in_journal`]).

use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// How many entries a journal keeps, besides older ones that hold a deleted file: a burst of edits
/// must not push out the only copy of what was deleted, so those go by size alone.
pub(crate) const JOURNAL_ENTRIES: usize = 200;
/// How many bytes a journal keeps, so rewrites of a big model file cannot fill the disk.
pub const JOURNAL_BYTES: u64 = 1024 * 1024 * 1024;

pub(crate) struct Journal {
    /// The journal folder for one target.
    root: PathBuf,
    /// The project folder, which saved paths are relative to.
    base: PathBuf,
    /// This batch's entry, made with the first file it saves or line it notes.
    entry: Option<PathBuf>,
    lines: Vec<String>,
}

impl Journal {
    pub fn new(root: &Path, base: &Path) -> Journal {
        Journal { root: root.to_path_buf(), base: base.to_path_buf(), entry: None, lines: Vec::new() }
    }

    fn entry(&mut self) -> std::io::Result<&Path> {
        if self.entry.is_none() {
            let stamp = stamp(SystemTime::now());
            std::fs::create_dir_all(&self.root)?;
            let mut entry = self.root.join(&stamp);
            let mut n = 1;
            // Studio writeback and a keep operation can start in the same millisecond.
            while let Err(error) = std::fs::create_dir(&entry) {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
                n += 1;
                entry = self.root.join(format!("{stamp}-{n}"));
            }
            self.entry = Some(entry);
        }
        Ok(self.entry.as_deref().expect("just made"))
    }

    /// Copy `path` (a file, or a directory with everything in it) into this batch's entry.
    pub fn save(&mut self, path: &Path) -> std::io::Result<()> {
        let relative = match path.strip_prefix(&self.base) {
            Ok(relative) => relative.to_path_buf(),
            // Outside the project folder (a `$path` with `..`): kept under `outside` at its path
            // from the folder both are in, so two files of one name do not take one place.
            Err(_) => {
                let common = self.base.ancestors().find(|a| !a.as_os_str().is_empty() && path.starts_with(a));
                let rest = common.and_then(|common| path.strip_prefix(common).ok()).unwrap_or(path);
                let rest = rest.components().filter(|c| matches!(c, Component::Normal(_)));
                PathBuf::from("outside").join(rest.collect::<PathBuf>())
            }
        };
        let target = self.entry()?.join(relative);
        copy(path, &target)
    }

    pub fn note(&mut self, line: String) {
        self.lines.push(line);
    }

    /// Write `changes.txt` and drop the oldest entries past [`JOURNAL_ENTRIES`] (bar those holding
    /// a deleted file) or [`JOURNAL_BYTES`].
    pub fn finish(mut self) {
        if self.lines.is_empty() && self.entry.is_none() {
            return;
        }
        let mut text = self.lines.join("\n");
        text.push('\n');
        if let Ok(entry) = self.entry() {
            let _ = std::fs::write(entry.join("changes.txt"), text);
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        entries.sort();
        let mut extra = entries.len().saturating_sub(JOURNAL_ENTRIES);
        entries.retain(|entry| {
            if extra == 0 || holds_a_deletion(entry) {
                return true;
            }
            extra -= 1;
            let _ = std::fs::remove_dir_all(entry);
            false
        });
        let mut total = 0;
        for (newer, entry) in entries.iter().rev().enumerate() {
            total += backup_size(entry);
            if newer > 0 && total > JOURNAL_BYTES {
                let _ = std::fs::remove_dir_all(entry);
            }
        }
    }
}

/// Keep `bytes` as the file `name` in a new entry of the journal at `root`, with `changes` as its
/// `changes.txt`. Answers the file's path.
pub fn keep_in_journal(root: &Path, name: &str, bytes: &[u8], changes: &[String]) -> std::io::Result<PathBuf> {
    let mut journal = Journal::new(root, root);
    let path = journal.entry()?.join(name);
    std::fs::write(&path, bytes)?;
    journal.lines = changes.to_vec();
    journal.finish();
    Ok(path)
}

/// Whether the journal at `root` keeps a file writeback deleted, which may be the only copy of it.
pub fn journal_holds_deletion(root: &Path) -> bool {
    let mut entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    entries.any(|entry| holds_a_deletion(&entry.path()))
}

/// Whether a journal entry keeps a file writeback deleted (a "deleted" line in its `changes.txt`).
fn holds_a_deletion(entry: &Path) -> bool {
    let changes = std::fs::read_to_string(entry.join("changes.txt")).unwrap_or_default();
    changes.lines().any(|line| line.starts_with("deleted "))
}

/// Bytes in a journal or Rojo backup folder, including its subfolders. Directory entries
/// already carry file sizes on Windows, so each file needs no separate open.
pub fn backup_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            Some(if metadata.is_dir() { backup_size(&entry.path()) } else { metadata.len() })
        })
        .sum()
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        // A missing entry in the backup must stop the deletion it was meant to cover.
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(from, to).map(|_| ())
}

/// `YYYYMMDD-HHMMSS-mmm` in UTC, so entries and folders named by it sort by time.
pub fn stamp(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (secs, millis) = (since.as_secs(), since.subsec_millis());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}-{millis:03}", rest / 3600, rest % 3600 / 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stamps_are_utc_dates_that_sort() {
        let at = UNIX_EPOCH + Duration::from_millis(1_764_512_701_123);
        assert_eq!(stamp(at), "20251130-142501-123");
        assert_eq!(stamp(UNIX_EPOCH), "19700101-000000-000");
    }

    #[test]
    fn files_outside_the_project_folder_with_one_name_are_both_kept() {
        let root = tempfile::tempdir().unwrap();
        let disk = tempfile::tempdir().unwrap();
        for lib in ["a", "b"] {
            std::fs::create_dir_all(disk.path().join(lib)).unwrap();
            std::fs::write(disk.path().join(lib).join("Util.luau"), lib).unwrap();
        }
        // `$path`s with `..` from the game's folder.
        let mut journal = Journal::new(root.path(), &disk.path().join("game"));
        journal.save(&disk.path().join("a/Util.luau")).unwrap();
        journal.save(&disk.path().join("b/Util.luau")).unwrap();
        let entry = journal.entry.clone().unwrap();
        assert_eq!(std::fs::read_to_string(entry.join("outside/a/Util.luau")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(entry.join("outside/b/Util.luau")).unwrap(), "b");
    }

    #[test]
    fn a_burst_of_edits_never_pushes_out_a_deletion() {
        let root = tempfile::tempdir().unwrap();
        let entry = |name: &str, line: &str| {
            let dir = root.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("changes.txt"), format!("{line}\n")).unwrap();
        };
        entry("20000101-000000-000", "deleted src/Shop.luau");
        entry("20000101-000000-001", "wrote src/Old.luau");
        for i in 0..JOURNAL_ENTRIES {
            entry(&format!("20000102-000000-{i:03}"), "wrote src/Main.luau");
        }
        let mut journal = Journal::new(root.path(), root.path());
        journal.note("wrote src/New.luau".into());
        journal.finish();
        assert!(root.path().join("20000101-000000-000").is_dir(), "the deletion stays");
        assert!(!root.path().join("20000101-000000-001").exists(), "the oldest edit goes");
    }
}

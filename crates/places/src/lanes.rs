//! A lane is an agent session's own working copy of the game: its working directory, which the
//! user or their tools made (a clone, a worktree, or the repo itself). Hangar makes nothing here; the
//! engine serves the place's project folder inside it as a target of its own. This reads what the
//! session changed there.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

use hangar_core::CHANGED_NAMES;
use serde::{Deserialize, Serialize};

/// What changed in a working copy against its HEAD: changed files, and lines added and removed,
/// staged and unstaged work together, new untracked files included.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    /// The first `CHANGED_NAMES` of them, tracked ones first.
    pub files: Vec<String>,
    /// How many more there are.
    pub more: usize,
    pub added: u32,
    pub removed: u32,
}

/// Run git with `args` in `dir`; its trimmed stdout, or its error message. It never takes the
/// repository's index lock to save what it looked up, which would fail a commit the agent makes meanwhile.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("--no-optional-locks").arg("-C").arg(dir).args(args).stdin(std::process::Stdio::null());
    crate::procs::no_window(&mut command);
    let output = command.output().map_err(|e| format!("Could not run git: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_string());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    let error = error.trim();
    Err(if error.is_empty() { format!("git {} failed", args.join(" ")) } else { error.to_string() })
}

/// The working copy's changes against its HEAD. Errors outside a git repository.
pub fn diff_stats(folder: &Path) -> Result<DiffStats, String> {
    let (tracked, untracked) = std::thread::scope(|scope| {
        let tracked = scope.spawn(|| git(folder, &["diff", "--numstat", "HEAD"]));
        let untracked = git(folder, &["ls-files", "--others", "--exclude-standard", "-z"]);
        (tracked.join().unwrap_or_else(|_| Err("git diff failed".into())), untracked)
    });
    let (mut stats, untracked) = (parse_numstat(&tracked?), untracked?);
    let files: Vec<&str> = untracked.split('\0').filter(|file| !file.is_empty()).collect();
    stats.added += untracked_lines(folder, &files);
    files.into_iter().for_each(|file| stats.name(file));
    Ok(stats)
}

/// An untracked file's lines, with the size and time it had when they were counted.
type Counted = HashMap<PathBuf, (u64, SystemTime, u32)>;

/// The lines in `files`, untracked files of `folder`. Refreshes come every few seconds while an
/// agent works, in folders that can hold thousands of untracked files (exports, models), so a file
/// is read again only once its size or time changed, and those come with its folder's listing,
/// which on Windows opens no file.
fn untracked_lines(folder: &Path, files: &[&str]) -> u32 {
    static COUNTED: LazyLock<Mutex<HashMap<PathBuf, Arc<Counted>>>> = LazyLock::new(Mutex::default);
    let before = COUNTED.lock().unwrap_or_else(PoisonError::into_inner).get(folder).cloned().unwrap_or_default();
    let mut folders: HashMap<PathBuf, HashMap<PathBuf, (u64, SystemTime)>> = HashMap::new();
    let mut counted = Counted::with_capacity(files.len());
    for path in files.iter().map(|file| folder.join(file)) {
        let Some(parent) = path.parent() else { continue };
        let listed = folders.entry(parent.to_path_buf()).or_insert_with(|| {
            let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
            entries.filter_map(|entry| stamp(entry.metadata().ok()?).map(|stamp| (entry.path(), stamp))).collect()
        });
        let Some(&(size, at)) = listed.get(&path) else { continue };
        let lines = match before.get(&path) {
            Some(&(size_then, at_then, lines)) if (size_then, at_then) == (size, at) => lines,
            _ => file_lines(&path),
        };
        counted.insert(path, (size, at, lines));
    }
    let lines = counted.values().map(|(_, _, lines)| lines).sum();
    COUNTED.lock().unwrap_or_else(PoisonError::into_inner).insert(folder.to_path_buf(), Arc::new(counted));
    lines
}

fn stamp(meta: std::fs::Metadata) -> Option<(u64, SystemTime)> {
    meta.is_file().then(|| meta.modified().ok().map(|at| (meta.len(), at))).flatten()
}

/// A text file's lines; none for a binary one, which has a zero in its first bytes as git tells
/// them, so the rest of a large model or picture is never read.
fn file_lines(path: &Path) -> u32 {
    let Ok(mut file) = std::fs::File::open(path) else { return 0 };
    let mut data = Vec::new();
    if file.by_ref().take(8000).read_to_end(&mut data).is_err() || data.contains(&0) {
        return 0;
    }
    if file.read_to_end(&mut data).is_err() { 0 } else { line_count(&data) }
}

/// The working copy's diff of `file` (a path as `diff_stats` lists it) against HEAD, as git prints
/// it; a new untracked file reads as all added. None when the folder is not in a git repository,
/// so there is no history to compare with.
pub fn file_diff(folder: &Path, file: &str) -> Result<Option<String>, String> {
    if Path::new(file).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return Err(format!("{file} is not a path inside the working copy."));
    }
    // Outside a repository, git diff compares files instead and says something confusing.
    if git(folder, &["rev-parse", "--git-dir"]).is_err() {
        return Ok(None);
    }
    let diff = git(folder, &["diff", "HEAD", "--", file])?;
    if !diff.is_empty() || git(folder, &["ls-files", "--others", "--exclude-standard", "--", file])?.is_empty() {
        return Ok(Some(diff));
    }
    let text = std::fs::read_to_string(folder.join(file)).map_err(|e| format!("Could not read {file}: {e}"))?;
    let lines: Vec<String> = text.lines().map(|line| format!("+{line}")).collect();
    Ok(Some(format!("@@ new file @@\n{}", lines.join("\n"))))
}

fn line_count(data: &[u8]) -> u32 {
    let newlines = data.iter().filter(|byte| **byte == b'\n').count();
    (newlines + usize::from(data.last().is_some_and(|byte| *byte != b'\n'))) as u32
}

impl DiffStats {
    fn name(&mut self, file: &str) {
        match self.files.len() < CHANGED_NAMES {
            true => self.files.push(file.to_string()),
            false => self.more += 1,
        }
    }
}

/// Sum `git diff --numstat` output: "<added>\t<removed>\t<path>" a line, with "-" for both counts
/// of a binary file, which counts as a changed file with no lines.
pub fn parse_numstat(text: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        stats.name(path);
        stats.added += added.parse::<u32>().unwrap_or(0);
        stats.removed += removed.parse::<u32>().unwrap_or(0);
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_sums_lines_and_counts_binary_files() {
        let text = "3\t1\tsrc/a.luau\n-\t-\tassets/icon.png\n0\t12\tsrc/old.luau\n\nnot numstat\n";
        let files = vec!["src/a.luau".to_string(), "assets/icon.png".into(), "src/old.luau".into()];
        assert_eq!(parse_numstat(text), DiffStats { files, more: 0, added: 3, removed: 13 });
        assert_eq!(parse_numstat(""), DiffStats::default());
    }

    #[test]
    fn a_working_copy_reports_its_changes_and_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.luau"), "local a = 1\nreturn a\n").unwrap();
        let commit = ["-c", "user.name=Alex Rivera", "-c", "user.email=alex@example.com"];
        git(repo, &["init", "-q", "-b", "main"]).unwrap();
        git(repo, &[&commit[..], &["add", "."]].concat()).unwrap();
        git(repo, &[&commit[..], &["commit", "-qm", "init"]].concat()).unwrap();
        assert_eq!(diff_stats(repo).unwrap(), DiffStats::default());

        std::fs::write(repo.join("src/a.luau"), "local a = 2\nreturn a\n").unwrap();
        std::fs::write(repo.join("src/new.luau"), "return {}\n").unwrap();
        let files = vec!["src/a.luau".to_string(), "src/new.luau".into()];
        let stats = DiffStats { files, more: 0, added: 2, removed: 1 };
        assert_eq!(diff_stats(repo).unwrap(), stats);
        // Counted again only once it changed, and never a binary file.
        assert_eq!(diff_stats(repo).unwrap(), stats);
        std::fs::write(repo.join("src/new.luau"), "local b = 1\nlocal c = 2\nreturn b\n").unwrap();
        std::fs::write(repo.join("src/zone.rbxm"), b"<roblox!\n\0\n\n\n").unwrap();
        let stats = diff_stats(repo).unwrap();
        assert_eq!((stats.files.len(), stats.added, stats.removed), (3, 4, 1));
        std::fs::remove_file(repo.join("src/zone.rbxm")).unwrap();
        std::fs::write(repo.join("src/new.luau"), "return {}\n").unwrap();
        assert!(diff_stats(&dir.path().join("missing")).is_err());

        assert!(file_diff(repo, "src/a.luau").unwrap().is_some_and(|diff| diff.contains("+local a = 2")));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(file_diff(plain.path(), "a.luau"), Ok(None), "no git history to compare with");
    }
}

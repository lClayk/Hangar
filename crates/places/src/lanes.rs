//! A lane is an agent session's own working copy of the game: its working directory, which the
//! user or their tools made (a clone, a worktree, or the repo itself). Hangar makes nothing here; the
//! engine serves the place's project folder inside it as a target of its own. This reads what the
//! session changed there.

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

/// What changed in a working copy against its HEAD: changed files, and lines added and removed,
/// staged and unstaged work together, new untracked files included.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    pub files: Vec<String>,
    pub added: u32,
    pub removed: u32,
}

/// Run git with `args` in `dir`; its trimmed stdout, or its error message.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args).stdin(std::process::Stdio::null());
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
    let mut stats = parse_numstat(&git(folder, &["diff", "--numstat", "HEAD"])?);
    let untracked = git(folder, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    for file in untracked.split('\0').filter(|file| !file.is_empty()) {
        let data = std::fs::read(folder.join(file)).unwrap_or_default();
        if !data.contains(&0) {
            stats.added += line_count(&data);
        }
        stats.files.push(file.to_string());
    }
    Ok(stats)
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

/// Sum `git diff --numstat` output: "<added>\t<removed>\t<path>" a line, with "-" for both counts
/// of a binary file, which counts as a changed file with no lines.
pub fn parse_numstat(text: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        stats.files.push(path.to_string());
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
        assert_eq!(parse_numstat(text), DiffStats { files, added: 3, removed: 13 });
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
        assert_eq!(diff_stats(repo).unwrap(), DiffStats { files, added: 2, removed: 1 });
        assert!(diff_stats(&dir.path().join("missing")).is_err());

        assert!(file_diff(repo, "src/a.luau").unwrap().is_some_and(|diff| diff.contains("+local a = 2")));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(file_diff(plain.path(), "a.luau"), Ok(None), "no git history to compare with");
    }
}

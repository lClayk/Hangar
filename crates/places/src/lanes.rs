//! Lanes are git worktrees: a lane of a place is a worktree of the git repository holding the place's
//! project folder, on its own branch `hangar/<lane>`, kept under Hangar's data folder. The engine
//! registers its project folder inside the worktree as a target of its own.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// The longest lane name.
const MAX_NAME: usize = 40;

/// The branch a lane works on.
pub fn branch(lane: &str) -> String {
    format!("hangar/{lane}")
}

/// A lane name is used as a folder and a branch name: letters, digits, `-`, `_` and `.`, starting
/// with a letter or digit, without `..` or a trailing `.lock`, at most MAX_NAME characters.
pub fn check_name(lane: &str) -> Result<(), String> {
    let allowed = lane.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let valid = allowed
        && lane.len() <= MAX_NAME
        && lane.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !lane.contains("..")
        && !lane.ends_with(".lock")
        && !lane.ends_with('.');
    match valid {
        true => Ok(()),
        false => Err(format!(
            "Lane names use letters, digits, -, _ and ., start with a letter or digit, and are at most {MAX_NAME} \
             characters"
        )),
    }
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

/// The root of the repository holding `folder`, and `folder` relative to it.
fn repository(folder: &Path) -> Result<(PathBuf, PathBuf), String> {
    let top = git(folder, &["rev-parse", "--show-toplevel"])
        .map_err(|_| format!("{} is not in a git repository, so it cannot have lanes", folder.display()))?;
    let canonical = |path: &Path| path.canonicalize().map_err(|e| format!("{}: {e}", path.display()));
    let (root, folder) = (canonical(Path::new(&top))?, canonical(folder)?);
    let relative = folder.strip_prefix(&root).map_err(|_| "The project folder is outside its repository")?;
    Ok((root.clone(), relative.to_path_buf()))
}

/// Add a worktree of the repository holding `project` at `worktree`, on branch `hangar/<lane>`: a
/// new branch from the repository's HEAD, or the branch a removed lane kept. A worktree already
/// there on that branch is reused, so a lane survives a restart of Hangar. Answers the lane's
/// project folder: `project`'s place inside the worktree.
pub fn add(project: &Path, worktree: &Path, lane: &str) -> Result<PathBuf, String> {
    check_name(lane)?;
    let (root, relative) = repository(project)?;
    let branch = branch(lane);
    if worktree.exists() {
        let current = git(worktree, &["rev-parse", "--abbrev-ref", "HEAD"]).ok();
        if current.as_deref() != Some(branch.as_str()) {
            return Err(format!("{} exists and is not lane {lane}'s worktree", worktree.display()));
        }
        return Ok(worktree.join(relative));
    }
    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not make {}: {e}", parent.display()))?;
    }
    let path = worktree.to_string_lossy();
    let kept = git(&root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
    match kept {
        true => git(&root, &["worktree", "add", &path, &branch])?,
        false => git(&root, &["worktree", "add", "-b", &branch, &path, "HEAD"])?,
    };
    Ok(worktree.join(relative))
}

/// Remove the worktree; its branch stays. Without `force`, git refuses a worktree with uncommitted
/// or untracked changes, which `force` throws away.
pub fn remove(worktree: &Path, force: bool) -> Result<(), String> {
    let path = worktree.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path);
    // Run from the main repository, never from inside the worktree being removed.
    let common = git(worktree, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    git(Path::new(&common), &args).map(|_| ()).map_err(|error| match force {
        false if error.contains("--force") => {
            "The lane has uncommitted changes. Commit them, or remove it with force to discard them.".into()
        }
        _ => error,
    })
}

/// How much a lane changed since it branched off: changed files and lines added and removed, its
/// commits and uncommitted work together, new untracked files included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    pub files: u32,
    pub added: u32,
    pub removed: u32,
}

/// The lane's changes against where it branched off the repository's current HEAD.
pub fn diff_stats(project: &Path, worktree: &Path) -> Result<DiffStats, String> {
    let head = git(project, &["rev-parse", "HEAD"])?;
    let base = git(worktree, &["merge-base", "HEAD", &head])?;
    let mut stats = parse_numstat(&git(worktree, &["diff", "--numstat", &base])?);
    let untracked = git(worktree, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    for file in untracked.split('\0').filter(|file| !file.is_empty()) {
        stats.files += 1;
        let data = std::fs::read(worktree.join(file)).unwrap_or_default();
        if !data.contains(&0) {
            stats.added += line_count(&data);
        }
    }
    Ok(stats)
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
        let (Some(added), Some(removed), Some(_path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        stats.files += 1;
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
        assert_eq!(parse_numstat(text), DiffStats { files: 3, added: 3, removed: 13 });
        assert_eq!(parse_numstat(""), DiffStats::default());
    }

    #[test]
    fn lane_names_must_work_as_folders_and_branches() {
        for good in ["fix-door", "lane_2", "a.b", "B"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "-x", ".x", "a..b", "a/b", "a b", "x.lock", "x.", &"a".repeat(41)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    fn run(dir: &Path, args: &[&str]) {
        git(dir, args).unwrap();
    }

    /// A repository with one commit, holding a Rojo project in `game/`.
    fn repository_with_project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let project = repo.join("game");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("default.project.json"), "{\"name\": \"MyGame\", \"tree\": {}}\n").unwrap();
        std::fs::write(project.join("src/a.luau"), "local a = 1\nreturn a\n").unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["-c", "user.name=Alex Rivera", "-c", "user.email=alex@example.com", "add", "."]);
        run(&repo, &["-c", "user.name=Alex Rivera", "-c", "user.email=alex@example.com", "commit", "-qm", "init"]);
        (dir, project)
    }

    #[test]
    fn a_lane_is_a_worktree_on_its_branch_that_reports_its_changes_and_keeps_its_branch() {
        let (dir, project) = repository_with_project();
        let worktree = dir.path().join("lanes").join("fix-door");

        let folder = add(&project, &worktree, "fix-door").unwrap();
        assert_eq!(folder, worktree.join("game"));
        assert!(folder.join("default.project.json").is_file());
        assert_eq!(git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(), "hangar/fix-door");
        assert_eq!(diff_stats(&project, &worktree).unwrap(), DiffStats::default());
        // Adding again reuses it, as after a restart.
        assert_eq!(add(&project, &worktree, "fix-door").unwrap(), folder);

        std::fs::write(folder.join("src/a.luau"), "local a = 2\nreturn a\n").unwrap();
        std::fs::write(folder.join("src/new.luau"), "return {}\n").unwrap();
        assert_eq!(diff_stats(&project, &worktree).unwrap(), DiffStats { files: 2, added: 2, removed: 1 });

        // Uncommitted work is not thrown away without force.
        assert!(remove(&worktree, false).unwrap_err().contains("uncommitted"));
        remove(&worktree, true).unwrap();
        assert!(!worktree.exists());
        let repo = project.parent().unwrap();
        assert!(git(repo, &["rev-parse", "--verify", "--quiet", "refs/heads/hangar/fix-door"]).is_ok());

        // The kept branch comes back with the lane.
        add(&project, &worktree, "fix-door").unwrap();
        assert_eq!(git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(), "hangar/fix-door");
        remove(&worktree, false).unwrap();
    }
}

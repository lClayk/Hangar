//! Skills are folders in the layout agents read on their own, `<dir>/<name>/SKILL.md`: a game's in
//! its repo's `.agents/skills`, versioned with the game, and the user's own in `~/.agents/skills`,
//! shared by every game (`SkillScope`). Each SKILL.md is markdown under a small front matter:
//!
//! ```text
//! ---
//! name: ui
//! description: Building responsive Roblox UI from authored templates
//! metadata:
//!   hangar-source: https://github.com/owner/repo/blob/main/skills/ui/SKILL.md
//!   hangar-source-hash: 9f2c4e1a7b3d5c60
//! ---
//!
//! The instructions...
//! ```
//!
//! `name` is the folder's name, and `description` is what Hangar calls the summary.
//! `hangar-source` says where on GitHub a skill was imported from, and `hangar-source-hash` is
//! `content_hash` of what it held when last synced from there, so an update check can tell a remote
//! change from a local edit (see `update`). Other front matter, such as `license` or
//! `allowed-tools`, is written back as it was (`Kept`). Older versions kept a game's skills as
//! `.hangar/skills/<file>.md`; `load_game` moves them over.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde::{Deserialize, Serialize};

use crate::{Skill, SkillScope};

const FILE: &str = "SKILL.md";

/// Where on GitHub a skill came from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Source {
    /// The file, as a `github.com/<owner>/<repo>/blob/<ref>/<path>` URL.
    pub url: String,
    /// `content_hash` of the skill as last synced from there.
    pub hash: String,
}

/// Front matter Hangar doesn't edit, as raw lines: top-level entries, and entries under `metadata`.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Kept {
    pub top: String,
    pub metadata: String,
}

/// Where a game folder keeps its skills.
pub fn game_dir(folder: &Path) -> PathBuf {
    folder.join(".agents").join("skills")
}

/// Where the user's own skills live: `~/.agents/skills`, or `HANGAR_SKILLS_DIR` for tests. Unit
/// tests never read the real one.
pub fn global_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("HANGAR_SKILLS_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(test) {
        return None;
    }
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")).filter(|dir| !dir.is_empty())?;
    Some(PathBuf::from(home).join(".agents").join("skills"))
}

/// The folder holding `scope`'s skills; a game's needs its folder.
pub fn dir(folder: Option<&Path>, scope: SkillScope) -> Option<PathBuf> {
    match scope {
        SkillScope::Game => folder.map(game_dir),
        SkillScope::Global => global_dir(),
    }
}

/// A skill's SKILL.md; None for one never saved, or a game's without a folder.
pub fn path(folder: Option<&Path>, skill: &Skill) -> Option<PathBuf> {
    if skill.file.is_empty() {
        return None;
    }
    Some(dir(folder, skill.scope)?.join(&skill.file).join(FILE))
}

/// The game's skills, then the user's own; none of the game's without a folder.
pub fn load(folder: Option<&Path>) -> Vec<Skill> {
    let mut skills = folder.map(load_game).unwrap_or_default();
    skills.extend(global_dir().map(|dir| load_dir(&dir, SkillScope::Global)).unwrap_or_default());
    skills
}

/// The game folder's skills, after moving any an older version kept over.
pub fn load_game(folder: &Path) -> Vec<Skill> {
    migrate(folder);
    load_dir(&game_dir(folder), SkillScope::Game)
}

/// Every skill folder in `dir`, by name. A missing folder has none; hidden folders and folders
/// without a readable SKILL.md are skipped.
fn load_dir(dir: &Path, scope: SkillScope) -> Vec<Skill> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut skills: Vec<Skill> = entries
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok().filter(|name| !name.starts_with('.'))?;
            let text = String::from_utf8(fs::read(entry.path().join(FILE)).ok()?).ok()?;
            Some(Skill { scope, ..parse(&file, &text) })
        })
        .collect();
    skills.sort_by(|a, b| a.file.cmp(&b.file));
    skills
}

/// Moves the skills an older version kept as `<folder>/.hangar/skills/<file>.md` into
/// `.agents/skills`. The host and the window may both run it at once: creating a skill's folder
/// claims it, and a folder that already holds the same text counts as moved.
fn migrate(folder: &Path) {
    let old = folder.join(".hangar").join("skills");
    let Ok(entries) = fs::read_dir(&old) else { return };
    let new = game_dir(folder);
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else { continue };
        let Some(text) = fs::read(&path).ok().and_then(|bytes| String::from_utf8(bytes).ok()) else { continue };
        let skill = parse(stem, &text);
        if fs::create_dir_all(&new).is_err() {
            return;
        }
        let base = slug(&skill.name);
        for n in 1.. {
            let file = if n == 1 { base.clone() } else { format!("{base}-{n}") };
            let skill = Skill { file: file.clone(), name: file.clone(), scope: SkillScope::Game, ..skill.clone() };
            let moved = match fs::create_dir(new.join(&file)) {
                Ok(()) => write(&new.join(&file), &skill).is_ok(),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    match fs::read(new.join(&file).join(FILE)) {
                        Ok(there) if there == format(&skill).into_bytes() => true,
                        // Another skill has the name.
                        Ok(_) => continue,
                        // The other process is writing it; the next load finishes the move.
                        Err(_) => false,
                    }
                }
                Err(_) => false,
            };
            if moved {
                let _ = fs::remove_file(&path);
            }
            break;
        }
    }
    // Only once empty: backups and anything else stay.
    let _ = fs::remove_dir(&old);
    let _ = fs::remove_dir(folder.join(".hangar"));
}

/// A file's front matter as its top-level entries, each its key and raw lines (the key's line
/// and the indented lines under it), and the body after it; None without front matter.
fn front_matter(text: &str) -> Option<(Vec<(String, String)>, &str)> {
    let rest = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"))?;
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim_end() == "---" {
            let body = &rest[offset..];
            return Some((entries, body.strip_prefix("\r\n").or_else(|| body.strip_prefix('\n')).unwrap_or(body)));
        }
        let under = line.starts_with([' ', '\t', '-', '#']) || line.trim().is_empty();
        match entries.last_mut() {
            Some((_, raw)) if under => raw.push_str(&format!("{line}\n")),
            _ => {
                let key = line.split_once(':').map_or(line, |(key, _)| key).trim();
                entries.push((key.to_string(), format!("{line}\n")));
            }
        }
    }
    // No closing line: not front matter after all.
    None
}

/// An entry's value: the rest of its key's line, or for `key: >` or `key: |` the indented lines
/// under it, joined by spaces.
fn value(raw: &str) -> String {
    let mut lines = raw.lines();
    let first = lines.next().and_then(|line| line.split_once(':')).map_or("", |(_, value)| value.trim());
    match first {
        ">" | "|" | ">-" | "|-" | ">+" | "|+" => {
            lines.map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ")
        }
        value => unquote(value),
    }
}

/// Reads one SKILL.md's text, for the skill in folder `file`.
pub fn parse(file: &str, text: &str) -> Skill {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut skill = Skill { file: file.into(), name: file.into(), body: text.into(), ..Skill::default() };
    let Some((entries, body)) = front_matter(text) else { return skill };
    skill.body = body.into();
    let (mut description, mut summary, mut url, mut hash) = (None, None, String::new(), String::new());
    for (key, raw) in entries {
        match key.as_str() {
            "name" => match value(&raw) {
                name if name.is_empty() => {}
                name => skill.name = name,
            },
            "description" => description = Some(value(&raw)),
            // Older versions' keys.
            "summary" => summary = Some(value(&raw)),
            "source" => url = value(&raw),
            "source_hash" => hash = value(&raw),
            "role" => {}
            "metadata" if value(&raw).is_empty() => {
                for line in raw.lines().skip(1) {
                    match line.split_once(':').map(|(key, value)| (key.trim(), unquote(value.trim()))) {
                        Some(("hangar-source", value)) => url = value,
                        Some(("hangar-source-hash", value)) => hash = value,
                        _ => skill.kept.metadata.push_str(&format!("{line}\n")),
                    }
                }
            }
            _ => skill.kept.top.push_str(&raw),
        }
    }
    skill.summary = description.or(summary).unwrap_or_default();
    if !url.is_empty() {
        skill.source = Some(Source { url, hash });
    }
    skill
}

fn unquote(value: &str) -> String {
    if let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    if let Some(inner) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        return inner.replace("''", "'");
    }
    value.into()
}

/// `value` on one line, quoted when YAML would read it as something other than that text.
fn scalar(value: &str) -> String {
    let value = value.replace(['\r', '\n'], " ").trim().to_string();
    let lower = value.to_ascii_lowercase();
    let quote = value.is_empty()
        || value.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
        ])
        || value.contains(": ")
        || value.contains(" #")
        || value.ends_with(':')
        || ["true", "false", "yes", "no", "on", "off", "null", "~"].contains(&lower.as_str())
        || value.parse::<f64>().is_ok();
    match quote {
        true => format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
        false => value,
    }
}

/// A skill's SKILL.md text; `parse` reads it back unchanged.
pub fn format(skill: &Skill) -> String {
    let mut text = format!("---\nname: {}\ndescription: {}\n", scalar(&skill.name), scalar(&skill.summary));
    text.push_str(&skill.kept.top);
    if skill.source.is_some() || !skill.kept.metadata.is_empty() {
        text.push_str("metadata:\n");
        text.push_str(&skill.kept.metadata);
        if let Some(source) = &skill.source {
            text.push_str(&format!(
                "  hangar-source: {}\n  hangar-source-hash: {}\n",
                scalar(&source.url),
                scalar(&source.hash)
            ));
        }
    }
    text.push_str("---\n\n");
    text.push_str(&skill.body);
    text
}

/// Writes `skill` to its folder's SKILL.md, the folder named after the skill: a renamed skill's
/// folder moves with everything in it, and a name another skill has gets a number. Sets
/// `skill.file`, and `skill.name` to match it. Replaces the SKILL.md whole.
pub fn save(folder: Option<&Path>, skill: &mut Skill) -> io::Result<()> {
    let dir = dir(folder, skill.scope).ok_or_else(|| match skill.scope {
        SkillScope::Game => io::Error::other("the game has no folder"),
        SkillScope::Global => io::Error::other("there is no home folder"),
    })?;
    fs::create_dir_all(&dir)?;
    let file = free_name(&dir, &slug(&skill.name), Some(&skill.file));
    if !skill.file.is_empty() && skill.file != file && dir.join(&skill.file).is_dir() {
        fs::rename(dir.join(&skill.file), dir.join(&file))?;
    }
    fs::create_dir_all(dir.join(&file))?;
    (skill.file, skill.name) = (file.clone(), file);
    write(&dir.join(&skill.file), skill)
}

fn write(folder: &Path, skill: &Skill) -> io::Result<()> {
    let temp = folder.join("SKILL.md.tmp");
    fs::write(&temp, format(skill))?;
    fs::rename(temp, folder.join(FILE))
}

/// Copies the skill's SKILL.md to `SKILL.md.bak` beside it, replacing an older copy: before an
/// update overwrites local edits. A skill never saved has nothing to keep.
pub fn backup(folder: Option<&Path>, skill: &Skill) -> io::Result<()> {
    match path(folder, skill) {
        Some(path) => fs::copy(&path, path.with_extension("md.bak")).map(|_| ()),
        None => Ok(()),
    }
}

/// Deletes the skill's folder with everything in it; a skill never saved has none.
pub fn delete(folder: Option<&Path>, skill: &Skill) -> io::Result<()> {
    if skill.file.is_empty() {
        return Ok(());
    }
    let Some(dir) = dir(folder, skill.scope) else { return Ok(()) };
    match fs::remove_dir_all(dir.join(&skill.file)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// A skill another tool keeps where Hangar doesn't look, which it can copy in.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    /// Its folder.
    pub dir: PathBuf,
    /// The tool that keeps it there, as the user knows it.
    pub tool: &'static str,
    /// Read from its SKILL.md, with the scope it would be copied to.
    pub skill: Skill,
}

/// The skills Claude Code and Codex keep in their own folders that `have` lacks by name:
/// `~/.claude/skills` and `~/.codex/skills` for every game, and the game repo's `.claude/skills`.
pub fn find(folder: Option<&Path>, have: &[Skill]) -> Vec<Found> {
    // The home folder `global_dir` is in, so a test's HANGAR_SKILLS_DIR brings its own.
    let home = global_dir().and_then(|dir| Some(dir.parent()?.parent()?.to_path_buf()));
    find_in(home.as_deref(), folder, have)
}

fn find_in(home: Option<&Path>, folder: Option<&Path>, have: &[Skill]) -> Vec<Found> {
    let mut places: Vec<(PathBuf, &'static str, SkillScope)> = Vec::new();
    if let Some(home) = home {
        places.push((home.join(".claude").join("skills"), "Claude Code", SkillScope::Global));
        places.push((home.join(".codex").join("skills"), "Codex", SkillScope::Global));
    }
    if let Some(folder) = folder {
        places.push((folder.join(".claude").join("skills"), "Claude Code in this repo", SkillScope::Game));
    }
    let mut found: Vec<Found> = Vec::new();
    for (place, tool, scope) in places {
        // A folder linked to one Hangar reads, as `~/.claude/skills` to `~/.agents/skills` can be.
        let ours = dir(folder, scope).and_then(|ours| fs::canonicalize(ours).ok());
        if ours.is_some() && fs::canonicalize(&place).ok() == ours {
            continue;
        }
        for skill in load_dir(&place, scope) {
            let taken = |s: &Skill| s.scope == scope && (s.name == skill.name || s.file == skill.file);
            if have.iter().any(taken) || found.iter().any(|f| taken(&f.skill)) {
                continue;
            }
            found.push(Found { dir: place.join(&skill.file), tool, skill });
        }
    }
    found
}

/// Copies a found skill's folder, with everything in it, in beside its scope's skills, and
/// returns the skill as it now is there. A folder name its scope has gets a number.
pub fn copy_in(folder: Option<&Path>, found: &Found) -> io::Result<Skill> {
    let dir = dir(folder, found.skill.scope).ok_or_else(|| io::Error::other("the game has no folder"))?;
    fs::create_dir_all(&dir)?;
    let file = free_name(&dir, &found.skill.file, None);
    copy_dir(&found.dir, &dir.join(&file))?;
    Ok(Skill { file, ..found.skill.clone() })
}

/// `base`, else `base-2`, `base-3`...: the first that is `own` or that no folder in `dir` has.
fn free_name(dir: &Path, base: &str, own: Option<&str>) -> String {
    let mut file = base.to_string();
    for n in 2.. {
        if own == Some(file.as_str()) || !dir.join(&file).exists() {
            break;
        }
        file = format!("{base}-{n}");
    }
    file
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        match entry.path().is_dir() {
            true => copy_dir(&entry.path(), &target)?,
            false => fs::copy(entry.path(), target).map(drop)?,
        }
    }
    Ok(())
}

/// A folder name from a skill name, as agents want it: up to 64 lowercase letters, digits and
/// dashes, "skill" when nothing is left.
fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(64);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "skill".into() } else { slug.into() }
}

/// A short fingerprint of what a skill tells agents, its summary and body, ignoring line endings
/// and trailing whitespace: 16 hex digits of FNV-1a.
pub fn content_hash(summary: &str, body: &str) -> String {
    let text = format!("{}\n{}", summary.trim(), body.replace("\r\n", "\n").trim_end());
    let hash = text
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3));
    format!("{hash:016x}")
}

/// A skill file as GitHub has it now, read from `url`. The host fetches it; the window imports or
/// updates from it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Remote {
    pub url: String,
    pub name: String,
    pub summary: String,
    pub body: String,
}

impl Remote {
    /// Reads `text`, fetched from `url`. Without a name in its front matter, a skill takes its
    /// folder's name for a `SKILL.md`, its file's otherwise.
    pub fn read(url: &str, text: &str) -> Remote {
        let mut segments = url.trim_end_matches('/').rsplit('/');
        let file = segments.next().unwrap_or_default();
        let fallback = match file.eq_ignore_ascii_case("SKILL.md") {
            true => segments.next().unwrap_or(file),
            false => file.strip_suffix(".md").or_else(|| file.strip_suffix(".MD")).unwrap_or(file),
        };
        let skill = parse(fallback, text);
        Remote { url: url.into(), name: skill.name, summary: skill.summary, body: skill.body }
    }

    pub fn hash(&self) -> String {
        content_hash(&self.summary, &self.body)
    }

    /// A new skill from this file, linked to it.
    pub fn to_skill(&self, scope: SkillScope) -> Skill {
        Skill {
            scope,
            name: self.name.clone(),
            summary: self.summary.clone(),
            body: self.body.clone(),
            source: Some(Source { url: self.url.clone(), hash: self.hash() }),
            ..Skill::default()
        }
    }

    /// Takes this version into `skill`: its name, summary and body, recorded as synced.
    pub fn apply_to(&self, skill: &mut Skill) {
        if !self.name.is_empty() {
            skill.name = self.name.clone();
        }
        skill.summary = self.summary.clone();
        skill.body = self.body.clone();
        skill.source = Some(Source { url: self.url.clone(), hash: self.hash() });
    }
}

/// Where a linked skill stands against its source.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Update {
    /// The source holds nothing the skill lacks.
    Current,
    /// The source changed since the last sync; `local_edited` when the file did too, so updating
    /// would overwrite those edits.
    Available { local_edited: bool },
}

/// Whether the skill was edited since it was last synced from its source; false when unlinked.
pub fn edited_since_sync(skill: &Skill) -> bool {
    skill.source.as_ref().is_some_and(|source| source.hash != content_hash(&skill.summary, &skill.body))
}

/// Where `skill` stands against its source, which now hashes to `remote` (`Remote::hash`); None
/// for an unlinked skill. A remote that matches the skill as it is counts as current.
pub fn update(skill: &Skill, remote: &str) -> Option<Update> {
    let source = skill.source.as_ref()?;
    let local = content_hash(&skill.summary, &skill.body);
    Some(if remote == source.hash || remote == local {
        Update::Current
    } else {
        Update::Available { local_edited: local != source.hash }
    })
}

/// A place on GitHub that a pasted link points at.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GithubLink {
    pub owner: String,
    pub repo: String,
    /// The branch, tag or commit; None for a repository link, meaning its default branch.
    pub git_ref: Option<String>,
    /// The path in the repository, without leading or trailing slashes; empty for its root.
    pub path: String,
    /// A file (`blob` or raw link) rather than a folder (`tree` or repository link).
    pub file: bool,
}

impl GithubLink {
    /// Reads a `github.com` blob, tree or repository link, or a `raw.githubusercontent.com` file
    /// link; with or without the scheme, query or fragment. A ref is taken to be one path segment.
    pub fn parse(url: &str) -> Option<GithubLink> {
        let url = url.trim();
        let url = url.split(['?', '#']).next()?;
        let url = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
        let url = url.strip_prefix("www.").unwrap_or(url);
        let (host, rest) = url.split_once('/')?;
        let parts: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
        let joined = |from: usize| parts.get(from..).map(|rest| rest.join("/")).unwrap_or_default();
        let link = |file, git_ref: Option<&str>, path: String| {
            let repo = parts.get(1)?.trim_end_matches(".git").to_string();
            Some(GithubLink { owner: parts.first()?.to_string(), repo, git_ref: git_ref.map(Into::into), path, file })
        };
        match host.to_ascii_lowercase().as_str() {
            "raw.githubusercontent.com" if parts.len() >= 4 => link(true, Some(parts[2]), joined(3)),
            "github.com" => match parts.get(2).copied() {
                None if parts.len() == 2 => link(false, None, String::new()),
                Some("blob") if parts.len() >= 5 => link(true, Some(parts[3]), joined(4)),
                Some("tree") if parts.len() >= 4 => link(false, Some(parts[3]), joined(4)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The blob URL of file `path` in this link's repository at `git_ref`.
    pub fn blob(&self, git_ref: &str, path: &str) -> String {
        format!("https://github.com/{}/{}/blob/{git_ref}/{path}", self.owner, self.repo)
    }
}

/// The skill files under `folder` in a repository whose files are `paths`: its own `SKILL.md`
/// alone when it has one; otherwise every `SKILL.md` below it and the markdown files directly in
/// it, leaving out a README and the like.
pub fn candidates(paths: &[String], folder: &str) -> Vec<String> {
    let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let own = format!("{prefix}SKILL.md");
    if let Some(own) = paths.iter().find(|p| p.eq_ignore_ascii_case(&own)) {
        return vec![own.clone()];
    }
    const NOT_SKILLS: [&str; 5] = ["readme.md", "changelog.md", "license.md", "contributing.md", "agents.md"];
    let mut found: Vec<String> = paths
        .iter()
        .filter_map(|path| {
            let rest = path.strip_prefix(&prefix)?;
            let name = rest.rsplit('/').next()?;
            let skill = name.eq_ignore_ascii_case("SKILL.md");
            let markdown = !rest.contains('/')
                && name.to_ascii_lowercase().ends_with(".md")
                && !NOT_SKILLS.contains(&name.to_ascii_lowercase().as_str());
            (skill || markdown).then(|| path.clone())
        })
        .collect();
    found.sort();
    found
}

/// Old and new text as a unified diff body, as the diff sheet draws it: each run of changes with
/// up to `CONTEXT` unchanged lines around it, under a `@@` line, removed lines (`-`) before added
/// ones (`+`).
pub fn diff(old: &str, new: &str) -> String {
    const CONTEXT: usize = 3;
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // The longest common subsequence, from the end, so the walk below goes forward.
    let mut lcs = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    // Every line as (sign, text, old line number, new line number), both counted from 1.
    let mut ops: Vec<(char, &str, usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            ops.push((' ', a[i], i + 1, j + 1));
            (i, j) = (i + 1, j + 1);
        } else if i < a.len() && (j == b.len() || lcs[i + 1][j] >= lcs[i][j + 1]) {
            ops.push(('-', a[i], i + 1, j + 1));
            i += 1;
        } else {
            ops.push(('+', b[j], i + 1, j + 1));
            j += 1;
        }
    }
    let changed: Vec<usize> = (0..ops.len()).filter(|&k| ops[k].0 != ' ').collect();
    let mut out = String::new();
    let mut k = 0;
    while let Some(&first) = changed.iter().find(|&&c| c >= k) {
        // A hunk runs from the change's context to where the next change's context no longer meets it.
        let start = first.saturating_sub(CONTEXT).max(k);
        let mut end = first;
        while let Some(&next) = changed.iter().find(|&&c| c > end) {
            if next - end > CONTEXT * 2 {
                break;
            }
            end = next;
        }
        let end = (end + CONTEXT + 1).min(ops.len());
        out.push_str(&format!("@@ -{} +{} @@\n", ops[start].2, ops[start].3));
        for (sign, text, ..) in &ops[start..end] {
            out.push_str(&format!("{sign}{text}\n"));
        }
        k = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str) -> Skill {
        Skill { name: name.into(), summary: "What it covers".into(), body: "Use tabs.\n".into(), ..Skill::default() }
    }

    #[test]
    fn files_parse_and_write_back() {
        let ui = skill("ui");
        let text = format(&ui);
        assert_eq!(text, "---\nname: ui\ndescription: What it covers\n---\n\nUse tabs.\n");
        assert_eq!(parse("", &text), ui);
        // Front matter Hangar doesn't edit is written back as it was.
        let tools = "---\nname: ui\nlicense: MIT\nallowed-tools:\n- Read\ndescription: What it covers\nmetadata:\n  \
                     version: 2\n---\n\nUse tabs.\n";
        let kept = parse("ui", tools);
        assert_eq!(kept.kept.top, "license: MIT\nallowed-tools:\n- Read\n");
        assert_eq!(parse("ui", &format(&kept)), kept);
        // A summary YAML would misread is quoted.
        let colon = Skill { summary: "Data: \"sessions\"".into(), ..skill("data") };
        assert!(format(&colon).contains("description: \"Data: \\\"sessions\\\"\"\n"));
        assert_eq!(parse("data", &format(&colon)), Skill { file: "data".into(), ..colon });

        let crlf = "---\r\nname: \"house-style\"\r\ndescription: Naming\r\n---\r\n\r\nBody\r\n";
        let parsed = parse("house-style", crlf);
        assert_eq!(
            (parsed.name.as_str(), parsed.summary.as_str(), parsed.body.as_str()),
            ("house-style", "Naming", "Body\r\n")
        );
        let plain = parse("notes", "Just markdown\n---\n");
        assert_eq!((plain.name.as_str(), plain.body.as_str()), ("notes", "Just markdown\n---\n"));
    }

    #[test]
    fn a_source_round_trips_and_skill_md_front_matter_maps() {
        let mut linked = skill("PDF");
        let url = "https://github.com/acme/skills/blob/main/pdf/SKILL.md";
        linked.source = Some(Source { url: url.into(), hash: "0123456789abcdef".into() });
        let text = format(&linked);
        assert!(text.contains(&format!("metadata:\n  hangar-source: {url}\n  hangar-source-hash: 0123456789abcdef\n")));
        assert_eq!(parse("", &text), linked);

        // A SKILL.md's description is its summary, even folded over lines; unknown keys are skipped.
        let skill_md = "---\nname: pdf\ndescription: >\n  Read and fill\n  PDF forms\nlicense: MIT\n---\n\n# PDF\n";
        let remote = Remote::read(url, skill_md);
        assert_eq!(
            (remote.name.as_str(), remote.summary.as_str(), remote.body.as_str()),
            ("pdf", "Read and fill PDF forms", "# PDF\n")
        );
        // Without a name, a SKILL.md is named after its folder, any other file after itself.
        assert_eq!(Remote::read(url, "# PDF\n").name, "pdf");
        assert_eq!(Remote::read("https://github.com/a/b/blob/main/house-style.md", "x").name, "house-style");
        let imported = remote.to_skill(SkillScope::Game);
        assert_eq!(imported.source.as_ref().map(|s| s.hash.clone()), Some(remote.hash()));
        assert_eq!(parse("pdf", &format(&imported)), Skill { file: "pdf".into(), ..imported });
    }

    #[test]
    fn github_links_parse() {
        let link = |url| GithubLink::parse(url).map(|l| (l.owner, l.repo, l.git_ref, l.path, l.file));
        let some = |owner: &str, repo: &str, r: Option<&str>, path: &str, file| {
            Some((owner.to_string(), repo.to_string(), r.map(String::from), path.to_string(), file))
        };
        assert_eq!(
            link("https://github.com/acme/skills/blob/main/skills/pdf/SKILL.md?plain=1#L3"),
            some("acme", "skills", Some("main"), "skills/pdf/SKILL.md", true)
        );
        assert_eq!(link("github.com/acme/skills/tree/v2/skills/"), some("acme", "skills", Some("v2"), "skills", false));
        assert_eq!(link("https://github.com/acme/skills/tree/main"), some("acme", "skills", Some("main"), "", false));
        assert_eq!(link("https://github.com/acme/skills.git"), some("acme", "skills", None, "", false));
        assert_eq!(
            link("https://raw.githubusercontent.com/acme/skills/abc123/style.md"),
            some("acme", "skills", Some("abc123"), "style.md", true)
        );
        assert_eq!(link("https://github.com/acme"), None);
        assert_eq!(link("https://gitlab.com/acme/skills/blob/main/a.md"), None);
        let parsed = GithubLink::parse("https://github.com/acme/skills").unwrap();
        assert_eq!(parsed.blob("main", "a/SKILL.md"), "https://github.com/acme/skills/blob/main/a/SKILL.md");
    }

    #[test]
    fn a_folder_offers_its_skill_files() {
        let paths: Vec<String> = [
            "README.md",
            "style.md",
            "skills/pdf/SKILL.md",
            "skills/pdf/forms.md",
            "skills/xlsx/SKILL.md",
            "skills/notes.md",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(candidates(&paths, "skills/pdf"), ["skills/pdf/SKILL.md"], "a folder skill is one skill");
        assert_eq!(candidates(&paths, "skills"), ["skills/notes.md", "skills/pdf/SKILL.md", "skills/xlsx/SKILL.md"]);
        assert_eq!(candidates(&paths, ""), ["skills/pdf/SKILL.md", "skills/xlsx/SKILL.md", "style.md"]);
    }

    #[test]
    fn updates_tell_remote_changes_from_local_edits() {
        let remote = Remote { url: "u".into(), name: "PDF".into(), summary: "Forms".into(), body: "v1\n".into() };
        let mut local = remote.to_skill(SkillScope::Game);
        let v1 = remote.hash();
        let v2 = content_hash("Forms", "v2\n");
        assert_eq!(update(&local, &v1), Some(Update::Current), "unchanged");
        assert_eq!(update(&local, &v2), Some(Update::Available { local_edited: false }), "remote changed");
        // Line endings alone are no edit.
        local.body = "v1\r\n".into();
        assert!(!edited_since_sync(&local));
        local.body = "v1 and my notes\n".into();
        assert!(edited_since_sync(&local));
        assert_eq!(update(&local, &v1), Some(Update::Current), "only the local file changed");
        assert_eq!(update(&local, &v2), Some(Update::Available { local_edited: true }), "both changed");
        // Updating takes the new version and records it as synced.
        let new = Remote { body: "v2\n".into(), ..remote };
        new.apply_to(&mut local);
        assert_eq!((local.body.as_str(), update(&local, &v2)), ("v2\n", Some(Update::Current)));
        assert_eq!(update(&skill("Plain"), &v2), None, "an unlinked skill has no source");
    }

    #[test]
    fn diffs_mark_added_and_removed_lines() {
        assert_eq!(diff("a\nb\nc\n", "a\nc\nd\n"), "@@ -1 +1 @@\n a\n-b\n c\n+d\n");
        // Far apart changes get their own hunks, with three unchanged lines around each.
        let old: String = (1..=20).map(|n| format!("{n}\n")).collect();
        let new: String = (1..=20)
            .map(|n| match n {
                2 => "two\n".to_string(),
                18 => "eighteen\n".to_string(),
                n => format!("{n}\n"),
            })
            .collect();
        assert_eq!(
            diff(&old, &new),
            "@@ -1 +1 @@\n 1\n-2\n+two\n 3\n 4\n 5\n@@ -15 +15 @@\n 15\n 16\n 17\n-18\n+eighteen\n 19\n 20\n"
        );
        assert_eq!(diff("same\n", "same\n"), "", "no changes, no hunks");
    }

    #[test]
    fn saving_names_the_folder_after_the_skill() {
        let folder = tempfile::tempdir().unwrap();
        let (dir, folder) = (folder.path(), Some(folder.path()));
        let mut first = skill("Roblox brain!");
        save(folder, &mut first).unwrap();
        assert_eq!((first.file.as_str(), first.name.as_str()), ("roblox-brain", "roblox-brain"));
        let mut second = skill("Roblox Brain");
        save(folder, &mut second).unwrap();
        assert_eq!(second.file, "roblox-brain-2", "another skill's folder is never overwritten");

        // A rename moves the folder with what else is in it.
        let extra = game_dir(dir).join("roblox-brain-2").join("forms.md");
        fs::write(&extra, "x").unwrap();
        second.name = "Data".into();
        save(folder, &mut second).unwrap();
        assert_eq!(second.file, "data");
        assert!(game_dir(dir).join("data").join("forms.md").exists());
        backup(folder, &second).unwrap();
        let loaded = load_game(dir);
        assert_eq!(loaded, vec![second.clone(), first.clone()], "a backup is no skill");

        delete(folder, &second).unwrap();
        assert_eq!(load_game(dir), vec![first]);
    }

    #[test]
    fn skills_from_older_versions_move_to_agents_skills() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let old = folder.join(".hangar").join("skills");
        fs::create_dir_all(&old).unwrap();
        let url = "https://github.com/acme/skills/blob/main/ui.md";
        fs::write(
            old.join("ui.md"),
            format!("---\nname: UI\nsummary: Menus\nsource: {url}\nsource_hash: abc\n---\n\nUse tabs.\n"),
        )
        .unwrap();
        // A different skill already has the name.
        let mut taken = Skill { scope: SkillScope::Game, ..skill("ui") };
        save(Some(folder), &mut taken).unwrap();

        let loaded = load_game(folder);
        let moved = loaded.iter().find(|s| s.file == "ui-2").expect("moved beside the other");
        assert_eq!((moved.summary.as_str(), moved.body.as_str()), ("Menus", "Use tabs.\n"));
        assert_eq!(moved.source, Some(Source { url: url.into(), hash: "abc".into() }));
        assert!(!folder.join(".hangar").exists(), "the old folder goes once empty");
        assert_eq!(load_game(folder).len(), 2, "moved once");
    }
    #[test]
    fn skills_other_tools_keep_are_found_and_copied_in() {
        let root = tempfile::tempdir().unwrap();
        let (home, game) = (root.path().join("home"), root.path().join("game"));
        let write = |dir: PathBuf, text: &str| {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(FILE), text).unwrap();
        };
        write(home.join(".claude/skills/pdf"), "---\nname: pdf\ndescription: Forms\n---\n\nRead PDFs.\n");
        fs::write(home.join(".claude/skills/pdf/forms.md"), "x").unwrap();
        write(home.join(".codex/skills/pdf"), "---\nname: pdf\n---\n\nThe same name.\n");
        write(home.join(".codex/skills/.system"), "hidden");
        write(game.join(".claude/skills/ui"), "---\nname: ui\n---\n\nMenus.\n");

        let found = find_in(Some(&home), Some(&game), &[]);
        let names: Vec<_> = found.iter().map(|f| (f.tool, f.skill.name.as_str(), f.skill.scope)).collect();
        assert_eq!(
            names,
            [("Claude Code", "pdf", SkillScope::Global), ("Claude Code in this repo", "ui", SkillScope::Game)],
            "one pdf, the first found, and no hidden folder"
        );
        let have = [Skill { scope: SkillScope::Global, ..skill("pdf") }];
        assert_eq!(find_in(Some(&home), Some(&game), &have).len(), 1, "a name Hangar has is not offered");

        let copied = copy_in(Some(&game), &found[1]).unwrap();
        assert_eq!(load_game(&game), vec![copied]);
        let copied = copy_in(Some(&game), &found[1]).unwrap();
        assert_eq!(copied.file, "ui-2", "never over another skill");
    }
}

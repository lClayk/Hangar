//! Skills live in the game's repo as `<folder>/.hangar/skills/<file>.md`, so they are versioned
//! with the game. Each file is markdown with a tiny front matter, then the body agents get:
//!
//! ```text
//! ---
//! name: UI
//! summary: Building responsive Roblox UI from authored templates
//! role: UI
//! source: https://github.com/owner/repo/blob/main/skills/ui/SKILL.md
//! source_hash: 9f2c4e1a7b3d5c60
//! ---
//!
//! The instructions...
//! ```
//!
//! A `role` line, even an empty one, makes it a role skill; without one it is general. A file with
//! no front matter is a general skill named after the file. `source` says where on GitHub a skill
//! was imported from, and `source_hash` is `content_hash` of what it held when last synced from
//! there, so an update check can tell a remote change from a local edit (see `update`). Other
//! front matter, such as a SKILL.md's `description`, is read where it maps and otherwise ignored.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Skill, SkillKind};

/// Where a skill came from on GitHub.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Source {
    /// The file, as a `github.com/<owner>/<repo>/blob/<ref>/<path>` URL.
    pub url: String,
    /// `content_hash` of the skill as last synced from there.
    pub hash: String,
}

/// Where a game folder keeps its skills.
pub fn dir(folder: &Path) -> PathBuf {
    folder.join(".hangar").join("skills")
}

/// A skill's file in the game folder; None for one never saved.
pub fn path(folder: &Path, skill: &Skill) -> Option<PathBuf> {
    (!skill.file.is_empty()).then(|| dir(folder).join(format!("{}.md", skill.file)))
}

/// Every skill in the game folder, by file name. A missing folder has none; unreadable files are skipped.
pub fn load(folder: &Path) -> Vec<Skill> {
    let Ok(entries) = fs::read_dir(dir(folder)) else { return Vec::new() };
    let mut skills: Vec<Skill> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
                return None;
            }
            let file = path.file_stem()?.to_str()?.to_string();
            let text = String::from_utf8(fs::read(&path).ok()?).ok()?;
            Some(parse(&file, &text))
        })
        .collect();
    skills.sort_by(|a, b| a.file.cmp(&b.file));
    skills
}

/// A file's front matter as (key, value) pairs, and the body after it; None without front matter.
/// A `key: >` or `key: |` value continues on the indented lines under it, joined by spaces.
fn front_matter(text: &str) -> Option<(Vec<(String, String)>, &str)> {
    let rest = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"))?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut block = false;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim_end() == "---" {
            let body = &rest[offset..];
            return Some((pairs, body.strip_prefix("\r\n").or_else(|| body.strip_prefix('\n')).unwrap_or(body)));
        }
        if block && line.starts_with([' ', '\t']) {
            if let Some((_, value)) = pairs.last_mut() {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(line.trim());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        block = matches!(value, ">" | "|" | ">-" | "|-");
        let value = if block { "" } else { unquote(value) };
        pairs.push((key.trim().to_string(), value.to_string()));
    }
    // No closing line: not front matter after all.
    None
}

/// Reads one skill file's text.
pub fn parse(file: &str, text: &str) -> Skill {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut skill = Skill {
        file: file.into(),
        name: file.into(),
        summary: String::new(),
        kind: SkillKind::General,
        body: text.into(),
        source: None,
    };
    let Some((pairs, body)) = front_matter(text) else { return skill };
    skill.body = body.into();
    let (mut description, mut url, mut hash) = (None, String::new(), String::new());
    let mut summary = None;
    for (key, value) in pairs {
        match key.as_str() {
            "name" if !value.is_empty() => skill.name = value,
            "summary" => summary = Some(value),
            "description" => description = Some(value),
            "role" => skill.kind = SkillKind::Role(value),
            "source" => url = value,
            "source_hash" => hash = value,
            _ => {}
        }
    }
    skill.summary = summary.or(description).unwrap_or_default();
    if !url.is_empty() {
        skill.source = Some(Source { url, hash });
    }
    skill
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            return inner;
        }
    }
    value
}

/// A skill's file text; `parse` reads it back unchanged.
pub fn format(skill: &Skill) -> String {
    let line = |value: &str| value.replace(['\r', '\n'], " ").trim().to_string();
    let mut text = format!("---\nname: {}\nsummary: {}\n", line(&skill.name), line(&skill.summary));
    if let SkillKind::Role(role) = &skill.kind {
        text.push_str(&format!("role: {}\n", line(role)));
    }
    if let Some(source) = &skill.source {
        text.push_str(&format!("source: {}\nsource_hash: {}\n", line(&source.url), line(&source.hash)));
    }
    text.push_str("---\n\n");
    text.push_str(&skill.body);
    text
}

/// Writes `skill` to its file, named after the skill: a renamed skill moves to its new name, and a
/// name another file has gets a number. Sets `skill.file`. Replaces the file whole.
pub fn save(folder: &Path, skill: &mut Skill) -> io::Result<()> {
    let dir = dir(folder);
    fs::create_dir_all(&dir)?;
    let base = slug(&skill.name);
    let mut file = base.clone();
    for n in 2.. {
        if file == skill.file || !dir.join(format!("{file}.md")).exists() {
            break;
        }
        file = format!("{base}-{n}");
    }
    let path = dir.join(format!("{file}.md"));
    let temp = dir.join(format!("{file}.md.tmp"));
    fs::write(&temp, format(skill))?;
    fs::rename(&temp, &path)?;
    if !skill.file.is_empty() && skill.file != file {
        let _ = fs::remove_file(dir.join(format!("{}.md", skill.file)));
    }
    skill.file = file;
    Ok(())
}

/// Copies the skill's file to `<file>.md.bak` beside it, replacing an older copy: before an update
/// overwrites local edits. A skill never saved has nothing to keep.
pub fn backup(folder: &Path, skill: &Skill) -> io::Result<()> {
    match path(folder, skill) {
        Some(path) => fs::copy(&path, path.with_extension("md.bak")).map(|_| ()),
        None => Ok(()),
    }
}

/// Deletes the skill's file; a skill never saved has none.
pub fn delete(folder: &Path, skill: &Skill) -> io::Result<()> {
    let Some(path) = path(folder, skill) else { return Ok(()) };
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// A file name from a skill name: lowercase letters, digits and dashes, "skill" when nothing is left.
fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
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

    /// A new general skill from this file, linked to it.
    pub fn to_skill(&self) -> Skill {
        Skill {
            file: String::new(),
            name: self.name.clone(),
            summary: self.summary.clone(),
            kind: SkillKind::General,
            body: self.body.clone(),
            source: Some(Source { url: self.url.clone(), hash: self.hash() }),
        }
    }

    /// Takes this version into `skill`: its name, summary and body, recorded as synced. Its role
    /// stays the user's.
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

    fn skill(name: &str, kind: SkillKind) -> Skill {
        Skill {
            file: String::new(),
            name: name.into(),
            summary: "What it covers".into(),
            kind,
            body: "Use tabs.\n".into(),
            source: None,
        }
    }

    #[test]
    fn files_parse_and_write_back() {
        let ui = skill("UI", SkillKind::Role("UI".into()));
        let text = format(&ui);
        assert_eq!(text, "---\nname: UI\nsummary: What it covers\nrole: UI\n---\n\nUse tabs.\n");
        assert_eq!(parse("", &text), ui);
        // An empty role is still a role skill, so a half-typed role survives a reload.
        let empty_role = skill("Data", SkillKind::Role(String::new()));
        assert_eq!(parse("", &format(&empty_role)).kind, SkillKind::Role(String::new()));

        let crlf = "---\r\nname: \"House style\"\r\nsummary: Naming\r\n---\r\n\r\nBody\r\n";
        let parsed = parse("house-style", crlf);
        assert_eq!(
            (parsed.name.as_str(), parsed.summary.as_str(), parsed.body.as_str()),
            ("House style", "Naming", "Body\r\n")
        );
        assert_eq!(parsed.kind, SkillKind::General);
        let plain = parse("notes", "Just markdown\n---\n");
        assert_eq!((plain.name.as_str(), plain.body.as_str()), ("notes", "Just markdown\n---\n"));
    }

    #[test]
    fn a_source_round_trips_and_skill_md_front_matter_maps() {
        let mut linked = skill("PDF", SkillKind::Role("Docs".into()));
        let url = "https://github.com/acme/skills/blob/main/pdf/SKILL.md";
        linked.source = Some(Source { url: url.into(), hash: "0123456789abcdef".into() });
        let text = format(&linked);
        assert!(text.contains(&format!("source: {url}\nsource_hash: 0123456789abcdef\n")));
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
        let imported = remote.to_skill();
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
        let mut local = remote.to_skill();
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
        // Updating takes the new version and records it as synced; the role stays.
        local.kind = SkillKind::Role("Docs".into());
        let new = Remote { body: "v2\n".into(), ..remote };
        new.apply_to(&mut local);
        assert_eq!((local.body.as_str(), update(&local, &v2)), ("v2\n", Some(Update::Current)));
        assert_eq!(local.kind, SkillKind::Role("Docs".into()));
        assert_eq!(update(&skill("Plain", SkillKind::General), &v2), None, "an unlinked skill has no source");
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
    fn saving_names_the_file_after_the_skill() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let mut first = skill("Roblox brain!", SkillKind::General);
        save(folder, &mut first).unwrap();
        assert_eq!(first.file, "roblox-brain");
        let mut second = skill("Roblox Brain", SkillKind::General);
        save(folder, &mut second).unwrap();
        assert_eq!(second.file, "roblox-brain-2", "another skill's file is never overwritten");

        second.name = "Data".into();
        save(folder, &mut second).unwrap();
        assert_eq!(second.file, "data");
        backup(folder, &second).unwrap();
        let loaded = load(folder);
        assert_eq!(loaded, vec![second.clone(), first.clone()], "the rename moved the file, and a backup is no skill");

        delete(folder, &second).unwrap();
        assert_eq!(load(folder), vec![first]);
    }
}

//! Skills live in the game's repo as `<folder>/.hangar/skills/<file>.md`, so they are versioned
//! with the game. Each file is markdown with a tiny front matter, then the body agents get:
//!
//! ```text
//! ---
//! name: UI
//! summary: Building responsive Roblox UI from authored templates
//! role: UI
//! ---
//!
//! The instructions...
//! ```
//!
//! A `role` line, even an empty one, makes it a role skill; without one it is general. A file with
//! no front matter is a general skill named after the file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::{Skill, SkillKind};

/// Where a game folder keeps its skills.
pub fn dir(folder: &Path) -> PathBuf {
    folder.join(".hangar").join("skills")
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

/// Reads one skill file's text.
pub fn parse(file: &str, text: &str) -> Skill {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut skill = Skill {
        file: file.into(),
        name: file.into(),
        summary: String::new(),
        kind: SkillKind::General,
        body: text.into(),
    };
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else { return skill };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim_end() == "---" {
            let body = &rest[offset..];
            skill.body = body.strip_prefix("\r\n").or_else(|| body.strip_prefix('\n')).unwrap_or(body).into();
            return skill;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = unquote(value.trim()).to_string();
        match key.trim() {
            "name" if !value.is_empty() => skill.name = value,
            "summary" => skill.summary = value,
            "role" => skill.kind = SkillKind::Role(value),
            _ => {}
        }
    }
    // No closing line: not front matter after all.
    Skill { file: file.into(), name: file.into(), summary: String::new(), kind: SkillKind::General, body: text.into() }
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

/// Deletes the skill's file; a skill never saved has none.
pub fn delete(folder: &Path, skill: &Skill) -> io::Result<()> {
    if skill.file.is_empty() {
        return Ok(());
    }
    match fs::remove_file(dir(folder).join(format!("{}.md", skill.file))) {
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
        let loaded = load(folder);
        assert_eq!(loaded, vec![second.clone(), first.clone()], "the rename moved the file");

        delete(folder, &second).unwrap();
        assert_eq!(load(folder), vec![first]);
    }
}

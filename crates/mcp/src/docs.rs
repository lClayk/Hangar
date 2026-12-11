//! Roblox's engine reference for the docs tool: classes, enums, datatypes, libraries and globals,
//! and one member of any of them. Roblox publishes each reference page as Markdown at
//! `create.roblox.com/docs/reference/engine/<kind>/<Name>.md`, and lists them all on the reference's
//! front page. Both are fetched on the user's machine with curl, as check's definitions are, and kept
//! in the data folder's `docs` for a week. Nothing is bundled.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

const BASE: &str = "https://create.roblox.com/docs/reference/engine";
/// The page kinds, in the order a bare name is looked for (`Font` is a datatype before an enum).
const KINDS: [&str; 5] = ["classes", "datatypes", "enums", "libraries", "globals"];
/// The pages that hold the global functions, such as `print` and `typeof`.
const GLOBALS: [&str; 2] = ["LuaGlobals", "RobloxGlobals"];
/// How old a kept page may get before it is fetched again.
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Longer pages are cut here, with their sections listed so a section can be asked for.
const MAX_CHARS: usize = 30_000;

/// A reference page: its kind (`classes`) and name (`Part`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Page {
    kind: String,
    name: String,
}

/// Looks up `name`: a page (`Part`, `Enum.Material`, `Vector3`, `math`), a member (`Part.Anchored`,
/// `BasePart:GetMass`, `math.floor`, `Enum.Material.Neon`, `print`), or one `section` of a page
/// (`Properties`). Names match in any case. Pages and members inherited from a superclass are
/// found there.
pub fn lookup(data: &Path, name: &str, section: Option<&str>) -> Result<String, String> {
    let dir = data.join("docs");
    let index = index(&dir);
    let (enums_only, wanted) = match name.trim().strip_prefix("Enum.") {
        Some(rest) => (true, rest),
        None => (false, name.trim()),
    };
    let find = |name: &str| resolve(&dir, index.as_deref(), name, enums_only);
    // The whole name as a page, else a page and a member of it, else a global function.
    if let Some(page) = find(wanted)? {
        let text = read(&dir, &page)?.ok_or_else(|| missing(name, index.as_deref()))?;
        return match section {
            Some(section) => self::section(&text, section).ok_or_else(|| {
                format!("{} has no section {section}. Its sections: {}.", page.name, sections(&text).join(", "))
            }),
            None => Ok(whole(&text)),
        };
    }
    if let Some(cut) = wanted.rfind(['.', ':'])
        && let Some(page) = find(&wanted[..cut])?
    {
        let member = &wanted[cut + 1..];
        let text = read(&dir, &page)?.ok_or_else(|| missing(name, index.as_deref()))?;
        if let Some(found) = self::member(&text, &page, member) {
            return Ok(found);
        }
        // An inherited member is documented on the class it comes from.
        if let Some(from) = inherited_from(&text, member) {
            let from = Page { kind: "classes".into(), name: from };
            if let Some(found) = read(&dir, &from)?.and_then(|text| self::member(&text, &from, member)) {
                return Ok(found);
            }
        }
        return Err(format!("{} has no member {member}. Its sections: {}.", page.name, sections(&text).join(", ")));
    }
    for global in GLOBALS {
        let page = Page { kind: "globals".into(), name: global.into() };
        if let Some(found) = read(&dir, &page)?.and_then(|text| self::member(&text, &page, wanted)) {
            return Ok(found);
        }
    }
    Err(missing(name, index.as_deref()))
}

/// The page `name` names: from the index in any case, or when there is none, the first kind that
/// has a page of exactly that name.
fn resolve(dir: &Path, index: Option<&[Page]>, name: &str, enums_only: bool) -> Result<Option<Page>, String> {
    let fits = |page: &&Page| !enums_only || page.kind == "enums";
    if let Some(index) = index {
        let ranked = |exact: bool| {
            KINDS.iter().find_map(|kind| {
                index
                    .iter()
                    .filter(fits)
                    .find(|p| &p.kind == kind && if exact { p.name == name } else { p.name.eq_ignore_ascii_case(name) })
            })
        };
        return Ok(ranked(true).or_else(|| ranked(false)).cloned());
    }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Ok(None);
    }
    for kind in KINDS.iter().filter(|kind| !enums_only || **kind == "enums") {
        let page = Page { kind: kind.to_string(), name: name.into() };
        if read(dir, &page)?.is_some() {
            return Ok(Some(page));
        }
    }
    Ok(None)
}

/// Why nothing matched, with the closest names the index has.
fn missing(name: &str, index: Option<&[Page]>) -> String {
    let last = name.rsplit(['.', ':']).next().unwrap_or(name).to_lowercase();
    let mut near: Vec<String> = index
        .unwrap_or_default()
        .iter()
        .filter(|p| last.len() > 2 && (p.name.to_lowercase().contains(&last) || last.contains(&p.name.to_lowercase())))
        .map(|p| if p.kind == "enums" { format!("Enum.{}", p.name) } else { p.name.clone() })
        .collect();
    near.truncate(8);
    let mut text = format!("No Roblox reference for {}.", crate::tools::brief(name));
    if !near.is_empty() {
        text.push_str(&format!(" Close: {}.", near.join(", ")));
    }
    text
}

/// The index of every page, from the reference's front page; None when it cannot be had.
fn index(dir: &Path) -> Option<Vec<Page>> {
    let path = dir.join("index.html");
    fetch(BASE, &path).ok().filter(|found| *found)?;
    let html = std::fs::read_to_string(&path).ok()?;
    let pages = parse_index(&html);
    (!pages.is_empty()).then_some(pages)
}

/// The pages an index page links to, each once, in the order first linked.
fn parse_index(html: &str) -> Vec<Page> {
    let mut pages: Vec<Page> = Vec::new();
    let mut seen: HashSet<Page> = HashSet::new();
    for (at, _) in html.match_indices("reference/engine/") {
        let rest = &html[at + "reference/engine/".len()..];
        let Some((kind, rest)) = rest.split_once('/') else { continue };
        let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        let page = Page { kind: kind.into(), name };
        if KINDS.contains(&kind) && !page.name.is_empty() && seen.insert(page.clone()) {
            pages.push(page);
        }
    }
    pages
}

/// A page's Markdown, fetched when missing or a week old; None when Roblox has no such page.
fn read(dir: &Path, page: &Page) -> Result<Option<String>, String> {
    let path: PathBuf = dir.join(&page.kind).join(format!("{}.md", page.name));
    match fetch(&format!("{BASE}/{}/{}.md", page.kind, page.name), &path)? {
        true => std::fs::read_to_string(&path).map(Some).map_err(|e| e.to_string()),
        false => Ok(None),
    }
}

/// Keeps `url` at `path`, fetched when missing or a week old. False when Roblox has nothing there.
/// A failed fetch keeps the copy there is.
fn fetch(url: &str, path: &Path) -> Result<bool, String> {
    let age = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok());
    if age.is_some_and(|age| age < MAX_AGE) {
        return Ok(true);
    }
    std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
    // Tool calls run side by side, and other sessions share the folder: each fetch writes its own
    // partial file, and the last rename wins.
    static FETCHES: AtomicU64 = AtomicU64::new(0);
    let fetch = FETCHES.fetch_add(1, Ordering::Relaxed);
    let partial = path.with_extension(format!("{}-{fetch}.partial", std::process::id()));
    let fetched = Command::new("curl")
        .args(["--silent", "--show-error", "--location", "--max-time", "30", "--write-out", "%{http_code}", "--output"])
        .arg(&partial)
        .arg(url)
        .stdin(Stdio::null())
        .output();
    let result = match fetched {
        Ok(output) => match String::from_utf8_lossy(&output.stdout).trim() {
            "200" => std::fs::rename(&partial, path).map(|()| true).map_err(|e| e.to_string()),
            "404" => Ok(false),
            code => Err(format!("HTTP {code} {}", String::from_utf8_lossy(&output.stderr).trim())),
        },
        Err(error) => Err(error.to_string()),
    };
    let _ = std::fs::remove_file(&partial);
    match result {
        Err(_) if age.is_some() => Ok(true),
        Err(error) => Err(format!("Could not reach Roblox's docs: {error}")),
        found => found,
    }
}

/// The whole page, cut at `MAX_CHARS` with its sections listed.
fn whole(text: &str) -> String {
    if text.len() <= MAX_CHARS {
        return text.to_string();
    }
    let end = (0..=MAX_CHARS).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0);
    let cut = text[..end].rfind('\n').unwrap_or(end);
    format!(
        "{}\n\n[Cut at {MAX_CHARS} characters. Pass section ({}), or name a member (Class.Member).]",
        &text[..cut],
        sections(text).join(", ")
    )
}

/// The page's `## ` headings.
fn sections(text: &str) -> Vec<&str> {
    text.lines().filter_map(|line| line.strip_prefix("## ")).map(str::trim).collect()
}

/// One `## ` section, matched in any case, to the next `## `.
fn section(text: &str, wanted: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.strip_prefix("## ").is_some_and(|h| h.trim().eq_ignore_ascii_case(wanted)))?;
    let end = lines[start + 1..].iter().position(|line| line.starts_with("## ")).map_or(lines.len(), |n| start + 1 + n);
    Some(lines[start..end].join("\n").trim_end().to_string())
}

/// One member's part of a page: a `### ` heading naming it ("Property: BasePart.Anchored",
/// "Vector3.X", "print") to the next heading, under the page's own heading line. An enum's item is
/// its row of the items table.
fn member(text: &str, page: &Page, member: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let title = lines.iter().find(|line| line.starts_with("# ")).copied().unwrap_or_default();
    if page.kind == "enums" {
        let row = lines.iter().find(|line| {
            line.strip_prefix("| `")
                .and_then(|rest| rest.split_once('`'))
                .is_some_and(|(n, _)| n.eq_ignore_ascii_case(member))
        })?;
        return Some(format!("{title}\n\n| Name | Value | Description |\n|------|-------|-------------|\n{row}"));
    }
    let names = |heading: &str| {
        let heading = heading.rsplit_once(": ").map_or(heading, |(_, rest)| rest).trim();
        heading.rsplit(['.', ':']).next().is_some_and(|last| last.eq_ignore_ascii_case(member))
    };
    let start = lines.iter().position(|line| line.strip_prefix("### ").is_some_and(names))?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with("### ") || line.starts_with("## "))
        .map_or(lines.len(), |n| start + 1 + n);
    Some(format!("{title}\n\n{}", lines[start..end].join("\n").trim_end()))
}

/// The class an inherited member comes from: the "### From [Class](...)" part of "## Inherited
/// Members" that lists it.
fn inherited_from(text: &str, member: &str) -> Option<String> {
    let inherited = section(text, "Inherited Members")?;
    let mut from = None;
    for line in inherited.lines() {
        if let Some(rest) = line.strip_prefix("### From [") {
            from = rest.split_once(']').map(|(class, _)| class.to_string());
        } else if line.to_lowercase().contains(&format!("`{}`", member.to_lowercase())) {
            return from;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PART: &str = "---\nname: Part\n---\n\n# Class: Part\n\n## Description\n\nA part.\n\n## Properties\n\n\
        ### Property: Part.Shape\n\n```json\n{\"type\": \"PartType\"}\n```\n\nIts shape.\n\n\
        ## Inherited Members\n\n### From [BasePart](/docs/reference/engine/classes/BasePart.md)\n\n\
        - **Property `Anchored`** (`boolean`): Determines whether a part is immovable.\n";

    #[test]
    fn members_sections_and_inherited_members_come_from_the_page() {
        let page = Page { kind: "classes".into(), name: "Part".into() };
        assert_eq!(
            member(PART, &page, "shape").unwrap(),
            "# Class: Part\n\n### Property: Part.Shape\n\n```json\n{\"type\": \"PartType\"}\n```\n\nIts shape."
        );
        assert_eq!(member(PART, &page, "Anchored"), None, "documented where it comes from");
        assert_eq!(inherited_from(PART, "anchored").as_deref(), Some("BasePart"));
        assert_eq!(section(PART, "description").unwrap(), "## Description\n\nA part.");
        assert_eq!(sections(PART), ["Description", "Properties", "Inherited Members"]);

        let material = "# Material\n\n## Items\n\n| Name | Value | Description |\n|------|-------|-------------|\n\
            | `Plastic` | 256 | Parts. |\n| `Neon` | 288 | Glows. |\n";
        let enums = Page { kind: "enums".into(), name: "Material".into() };
        assert!(member(material, &enums, "neon").unwrap().ends_with("| `Neon` | 288 | Glows. |"));

        // A long page is cut between characters, never inside one.
        let long = format!("x{}", "\u{2014}".repeat(MAX_CHARS));
        assert!(whole(&long).starts_with("x\u{2014}"));
    }

    #[test]
    fn the_index_lists_each_page_once() {
        let html = r#"<a href="/docs/reference/engine/classes/Part">Part</a> <a href="/docs/reference/engine/classes/Part">
            </a><a href="/docs/reference/engine/enums/Material"></a><a href="/docs/reference/engine/guides/x"></a>"#;
        let pages = parse_index(html);
        let names: Vec<String> = pages.iter().map(|p| format!("{}/{}", p.kind, p.name)).collect();
        assert_eq!(names, ["classes/Part", "enums/Material"]);
        let dir = Path::new("unused");
        let found = resolve(dir, Some(&pages), "part", false).unwrap();
        assert_eq!(found, Some(Page { kind: "classes".into(), name: "Part".into() }), "any case");
        assert_eq!(resolve(dir, Some(&pages), "Part", true).unwrap(), None, "Enum. finds enums only");
        assert!(missing("Matrial", Some(&pages)).ends_with("No Roblox reference for Matrial."));
        assert_eq!(missing("Enum.Mater", Some(&pages)), "No Roblox reference for Enum.Mater. Close: Enum.Material.");
    }
}

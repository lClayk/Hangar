//! Roblox Studio's built-in Assistant skills, read from the Assistant plugin the user's Studio
//! installs (`BuiltInStandalonePlugins/.../Assistant.rbxm`, or a newer one Studio downloaded into
//! `OTAPlugins`): StringValues named `SKILL` or `SKILL-combined` that hold a SKILL.md. Read from
//! the user's own Studio on each call, never bundled.

use std::path::{Path, PathBuf};

use rbx_dom_weak::types::Variant;

/// One built-in skill: `rbx-` before its name, as Studio's Assistant lists it.
pub struct StudioSkill {
    pub name: String,
    pub summary: String,
    pub body: String,
}

/// The installed Studio's built-in skills; empty without Studio or its Assistant.
pub fn studio_skills() -> Vec<StudioSkill> {
    let Some(bundle) = assistant() else { return Vec::new() };
    std::fs::read(bundle).ok().and_then(|bytes| parse(&bytes).ok()).unwrap_or_default()
}

/// The skills in an Assistant.rbxm. A skill with a `SKILL-combined` document (the skill with its
/// references) gives that one.
fn parse(bytes: &[u8]) -> Result<Vec<StudioSkill>, String> {
    let dom = hangar_sync::read_binary(bytes)?;
    let mut skills: Vec<(bool, StudioSkill)> = Vec::new();
    for instance in dom.descendants() {
        let combined = match instance.name.as_str() {
            "SKILL" => false,
            "SKILL-combined" => true,
            _ => continue,
        };
        let Some(Variant::String(text)) = instance.properties.get(&"Value".into()) else { continue };
        let skill = hangar_core::skills::parse("", text);
        if skill.name.is_empty() {
            continue;
        }
        let name = match skill.name.to_lowercase().starts_with("rbx-") {
            true => skill.name.clone(),
            false => format!("rbx-{}", skill.name),
        };
        let found = StudioSkill { name, summary: skill.summary, body: text.clone() };
        match skills.iter_mut().find(|(_, s)| s.name.eq_ignore_ascii_case(&found.name)) {
            Some(kept) if combined && !kept.0 => *kept = (combined, found),
            Some(_) => {}
            None => skills.push((combined, found)),
        }
    }
    let mut skills: Vec<StudioSkill> = skills.into_iter().map(|(_, skill)| skill).collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

/// The newest Assistant.rbxm of the installed Studio.
fn assistant() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if cfg!(windows) {
        let roblox = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Roblox");
        // Each Studio version has its own folder; Studio downloads newer built-in plugins on its own.
        let versions = std::fs::read_dir(roblox.join("Versions")).ok()?;
        roots.extend(versions.flatten().map(|v| v.path().join("BuiltInStandalonePlugins")));
        roots.push(roblox.join("OTAPlugins"));
    } else {
        let apps = [PathBuf::from("/Applications"), std::env::home_dir()?.join("Applications")];
        roots.extend(apps.map(|a| a.join("RobloxStudio.app/Contents/Resources/BuiltInStandalonePlugins")));
    }
    let mut found = Vec::new();
    for root in roots {
        find(&root, 0, &mut found);
    }
    found.into_iter().max_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
}

/// Every Assistant.rbxm under `dir`, a few folders deep.
fn find(dir: &Path, depth: u8, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && depth < 4 {
            find(&path, depth + 1, found);
        } else if path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Assistant.rbxm")) {
            found.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use super::*;

    #[test]
    fn a_combined_skill_wins_and_every_name_starts_with_rbx() {
        // A StringValue named `value_name` holding a SKILL.md.
        let skill = |value_name: &str, name: &str, description: &str| {
            let md = format!("---\nname: {name}\ndescription: {description}\n---\nBody");
            InstanceBuilder::new("StringValue").with_name(value_name).with_property("Value", md)
        };
        let mut dom = WeakDom::new(InstanceBuilder::new("Folder"));
        let root = dom.root_ref();
        let build = dom.insert(root, InstanceBuilder::new("Folder").with_name("build"));
        dom.insert(build, skill("SKILL", "build", "Builds"));
        dom.insert(build, skill("SKILL-combined", "build", "Builds, with refs"));
        let ui = dom.insert(root, InstanceBuilder::new("Folder").with_name("ui"));
        dom.insert(ui, skill("SKILL", "rbx-ui", "UI"));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[root]).unwrap();

        let skills = parse(&bytes).unwrap();
        let read: Vec<(&str, &str)> = skills.iter().map(|s| (s.name.as_str(), s.summary.as_str())).collect();
        assert_eq!(read, [("rbx-build", "Builds, with refs"), ("rbx-ui", "UI")]);
    }
}

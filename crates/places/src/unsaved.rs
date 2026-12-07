//! What lived only in a lane's Studio, which no file holds, kept before Hangar closes that Studio
//! (see `Engine::close_studio`): each parent's Studio-only children as one model in
//! `<lane folder>/.hangar/unsaved/<time>/`, named after that parent, for the user to insert there
//! again in Studio, and a changed Terrain as one TerrainRegion in `Terrain.rbxm` there, which
//! `PASTE` puts back where it was.

use std::path::Path;
use std::time::SystemTime;

use hangar_server::Unsaved;

/// The longest file name a model takes from its parent's path, before ".rbxm".
const MAX_NAME: usize = 120;
/// The file a changed Terrain is saved to. No parent's model takes it: each path starts with a
/// service.
const TERRAIN: &str = "Terrain.rbxm";
/// How a saved Terrain goes back: the bridge names its TerrainRegion SavedTerrain and gives it the
/// cell it was copied from as its Corner attribute (see `unsaved` in HangarBridge.luau).
const PASTE: &str = "insert it into Workspace, then run local r = workspace.SavedTerrain local c = \
                     r:GetAttribute(\"Corner\") workspace.Terrain:PasteRegion(r, Vector3int16.new(c.X, c.Y, c.Z), \
                     true) in the command bar to put it back where it was";
/// What a Terrain cleared of every cell takes to make again.
const CLEARED: &str = "Its Terrain was cleared, which no file holds: workspace.Terrain:Clear() clears it again.";
/// Why Terrain went unsaved though agent Luau ran (see `Unsaved::terrain_unchecked`).
const UNCHECKED: &str = "Its Terrain was not saved: agent Luau ran there, but neither its code nor a module it \
                         required names Terrain or voxels, and Hangar can't tell a change to Terrain made any other \
                         way.";

/// Save `unsaved` in `folder`'s `.hangar/unsaved/<time>`. Answers what it saved where, in a
/// sentence, how to clear Terrain again when it was cleared, and why Terrain went unsaved after
/// agent Luau; None when there was nothing to say.
pub fn save(folder: &Path, unsaved: &Unsaved, at: SystemTime) -> Result<Option<String>, String> {
    let saved = save_files(folder, unsaved, at)?;
    if !unsaved.terrain_unchecked {
        return Ok(saved);
    }
    Ok(Some(saved.map_or_else(|| UNCHECKED.to_string(), |saved| format!("{saved} {UNCHECKED}"))))
}

fn save_files(folder: &Path, unsaved: &Unsaved, at: SystemTime) -> Result<Option<String>, String> {
    let models = &unsaved.models;
    if models.is_empty() && unsaved.terrain.is_none() {
        return Ok(unsaved.cleared.then(|| CLEARED.to_string()));
    }
    let saved = folder.join(".hangar").join("unsaved").join(hangar_sync::stamp(at));
    let failed = |e: std::io::Error| format!("Could not save what lives only in Studio to {}: {e}", saved.display());
    std::fs::create_dir_all(&saved).map_err(failed)?;
    for (model, name) in models.iter().zip(file_names(models.iter().map(|m| m.parent.as_str()))) {
        std::fs::write(saved.join(name), &model.model).map_err(failed)?;
    }
    if let Some(terrain) = &unsaved.terrain {
        std::fs::write(saved.join(TERRAIN), terrain).map_err(failed)?;
    }
    // Git leaves the saved models out of the working copy's changes.
    let ignore = folder.join(".hangar").join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(ignore, "*\n");
    }
    if models.is_empty() {
        let file = saved.join(TERRAIN);
        return Ok(Some(format!("Saved its changed Terrain as a TerrainRegion in {}: {PASTE}.", file.display())));
    }
    let count: u64 = models.iter().map(|m| m.count).sum();
    let said = format!(
        "Saved {count} instance(s) that lived only in its Studio, which no file holds, as models in {}: one per \
         parent, named after it.",
        saved.display()
    );
    Ok(Some(match (&unsaved.terrain, unsaved.cleared) {
        (Some(_), _) => format!("{said} Its changed Terrain is there too, as a TerrainRegion in {TERRAIN}: {PASTE}."),
        (None, true) => format!("{said} {CLEARED}"),
        (None, false) => said,
    }))
}

/// A file name for each parent path: "Workspace/Map" is "Workspace.Map.rbxm", with `_` for what
/// Windows refuses in a name, and a number after a name an earlier one took.
fn file_names<'a>(parents: impl Iterator<Item = &'a str>) -> Vec<String> {
    let refused = |c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c);
    let mut names: Vec<String> = Vec::new();
    for parent in parents {
        let joined = hangar_core::path_names(parent).join(".");
        let base: String = joined.chars().map(|c| if refused(c) { '_' } else { c }).take(MAX_NAME).collect();
        let base = if base.trim_matches(['.', ' ']).is_empty() { "place".to_string() } else { base };
        let (mut name, mut n) = (format!("{base}.rbxm"), 2);
        while names.iter().any(|taken| taken.eq_ignore_ascii_case(&name)) {
            name = format!("{base} {n}.rbxm");
            n += 1;
        }
        names.push(name);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_parent_gets_a_file_name_of_its_own() {
        let parents = ["Workspace", "Workspace/Map", r"StarterGui/HP\/MP", "workspace", "..", "Lighting/a:b"];
        let names = file_names(parents.into_iter());
        let expected = [
            "Workspace.rbxm",
            "Workspace.Map.rbxm",
            "StarterGui.HP_MP.rbxm",
            "workspace 2.rbxm",
            "place.rbxm",
            "Lighting.a_b.rbxm",
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn a_changed_terrain_is_saved_on_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let at = SystemTime::UNIX_EPOCH;
        assert_eq!(save(dir.path(), &Unsaved::default(), at), Ok(None), "nothing to save, nothing made");
        assert!(!dir.path().join(".hangar").exists());
        let unsaved = Unsaved { terrain: Some(vec![1, 2, 3]), ..Unsaved::default() };
        let said = save(dir.path(), &unsaved, at).unwrap().unwrap();
        let file = dir.path().join(".hangar").join("unsaved").join(hangar_sync::stamp(at)).join(TERRAIN);
        assert_eq!(std::fs::read(&file).unwrap(), [1, 2, 3]);
        assert!(said.contains(&file.display().to_string()) && said.contains("PasteRegion"), "{said}");
        // A cleared Terrain has nothing to save, only how to clear it again.
        let cleared = Unsaved { cleared: true, ..Unsaved::default() };
        assert_eq!(save(dir.path(), &cleared, at).unwrap().as_deref(), Some(CLEARED));
        // Terrain left unsaved after agent Luau that named neither it nor its voxels is said.
        let unchecked = Unsaved { terrain_unchecked: true, ..Unsaved::default() };
        assert_eq!(save(dir.path(), &unchecked, at).unwrap().as_deref(), Some(UNCHECKED));
    }
}

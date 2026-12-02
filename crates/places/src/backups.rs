//! Copies of instances Rojo removed from a Studio that were only there, sent by the bridge just
//! before Rojo removed them. Each backup is an `.rbxm`, which Studio can also insert by hand, beside
//! a `.json` describing it. The newest KEEP of a target are kept.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use hangar_core::RojoBackup;
use hangar_core::rojo::clip;

pub const KEEP: usize = 20;

/// Store a backup in `folder`: the model when the copy worked, else why not.
pub fn save(
    folder: &Path,
    paths: Vec<String>,
    skipped: usize,
    model: Result<Vec<u8>, String>,
) -> Result<RojoBackup, String> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let failed = |e: std::io::Error| format!("Could not save a backup in {}: {e}", folder.display());
    std::fs::create_dir_all(folder).map_err(failed)?;
    // Sorts by time; two in the same microsecond are told apart.
    let mut at = since.as_micros();
    while folder.join(format!("{at:016}.json")).exists() {
        at += 1;
    }
    let (model, error) = match model {
        Ok(model) => (Some(model), None),
        Err(error) => (None, clip(vec![error]).pop()),
    };
    let backup = RojoBackup {
        id: format!("{at:016}"),
        time: since.as_secs(),
        count: paths.len() as u64,
        paths: clip(paths),
        skipped: skipped as u64,
        error,
    };
    if let Some(model) = model {
        std::fs::write(folder.join(format!("{}.rbxm", backup.id)), model).map_err(failed)?;
    }
    let about = serde_json::to_vec_pretty(&backup).map_err(|e| e.to_string())?;
    std::fs::write(folder.join(format!("{}.json", backup.id)), about).map_err(failed)?;
    for old in list(folder).into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(folder.join(format!("{}.rbxm", old.id)));
        let _ = std::fs::remove_file(folder.join(format!("{}.json", old.id)));
    }
    Ok(backup)
}

/// The backups in `folder`, newest first.
pub fn list(folder: &Path) -> Vec<RojoBackup> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut backups: Vec<RojoBackup> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok())
        .collect();
    backups.sort_by(|a, b| b.id.cmp(&a.id));
    backups
}

/// A backup and its model; the newest with something to restore without an `id`.
pub fn read(folder: &Path, id: Option<&str>) -> Result<(RojoBackup, Vec<u8>), String> {
    let mut backups = list(folder).into_iter();
    let backup = match id {
        Some(id) => backups.find(|b| b.id == id).ok_or_else(|| format!("There is no backup {id}"))?,
        None => backups.find(RojoBackup::restorable).ok_or("There is no backup to restore")?,
    };
    if !backup.restorable() {
        return Err(format!("That backup has nothing to restore. {}", backup.summary()));
    }
    let model = std::fs::read(folder.join(format!("{}.rbxm", backup.id)));
    let model = model.map_err(|e| format!("Could not read the backup: {e}"))?;
    Ok((backup, model))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_backups_are_kept_and_one_without_a_copy_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Lobby");
        for i in 0..KEEP + 3 {
            save(&folder, vec![format!("Workspace.Part{i}")], 0, Ok(vec![i as u8])).unwrap();
        }
        save(&folder, vec!["Workspace.Map".into()], 1, Err("too large".into())).unwrap();
        let all = list(&folder);
        assert_eq!((all.len(), all[0].restorable(), all[1].restorable()), (KEEP, false, true));
        let (newest, model) = read(&folder, None).unwrap();
        assert_eq!((newest.id.as_str(), model), (all[1].id.as_str(), vec![KEEP as u8 + 2]));
        assert!(read(&folder, Some(&all[0].id)).unwrap_err().contains("too large"));
        assert!(read(&folder, Some("../other")).is_err());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), KEEP * 2 - 1, "older files are gone");
    }
}

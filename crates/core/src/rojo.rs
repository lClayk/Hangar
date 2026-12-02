//! Rojo mode: where Rojo stands in a place's Studio, and what the window and agents can ask of it.

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum RojoState {
    #[default]
    NotConnected,
    Connecting,
    /// Waiting for its first sync to be accepted.
    Confirming,
    Connected,
    Error,
}

/// A Rojo-synced place or lane whose Rojo server runs, or that has backups.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct RojoSync {
    /// Rojo in its Studio, as far as this place's server goes: NotConnected while it is connected to
    /// another one. None without a Studio whose Rojo plugin is Hangar's.
    pub state: Option<RojoState>,
    /// What accepting its first sync would do, while it waits for that.
    #[serde(default)]
    pub pending: Option<RojoPending>,
    /// Instances Rojo removed that were only in Studio, newest first.
    #[serde(default)]
    pub backups: Vec<RojoBackup>,
}

/// What accepting Rojo's first sync would do in Studio.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct RojoPending {
    pub added: RojoChanges,
    pub changed: RojoChanges,
    /// Instances that are only in Studio.
    pub removed: RojoChanges,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct RojoChanges {
    pub count: u64,
    /// The first of them, as "Workspace.Map".
    pub paths: Vec<String>,
}

impl RojoPending {
    /// "3 added, 5 changed, 2 removed (Workspace.Map, Workspace.Spawn)".
    pub fn summary(&self) -> String {
        let kinds = [(&self.added, "added"), (&self.changed, "changed"), (&self.removed, "removed")];
        let counts: Vec<String> =
            kinds.iter().filter(|(c, _)| c.count > 0).map(|(c, kind)| format!("{} {kind}", c.count)).collect();
        let removed = match self.removed.paths.is_empty() {
            true => String::new(),
            false => format!(" ({})", first_of(&self.removed.paths, self.removed.count)),
        };
        match counts.is_empty() {
            true => "nothing to change".into(),
            false => counts.join(", ") + &removed,
        }
    }

    /// A summary from Studio, or None when it is not one: it must not cost the poll it came with.
    pub fn lenient<'de, D: Deserializer<'de>>(value: D) -> Result<Option<RojoPending>, D::Error> {
        let pending: Option<RojoPending> = serde_json::from_value(serde_json::Value::deserialize(value)?).ok();
        Ok(pending.map(|mut pending| {
            for changes in [&mut pending.added, &mut pending.changed, &mut pending.removed] {
                changes.paths = clip(std::mem::take(&mut changes.paths));
            }
            pending
        }))
    }
}

/// Copies of instances Rojo removed from a Studio that were only there.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RojoBackup {
    pub id: String,
    /// Unix seconds.
    pub time: u64,
    /// How many instances were copied, and the first of them, as "Workspace.Map".
    pub count: u64,
    pub paths: Vec<String>,
    /// How many could not be copied, such as Terrain.
    #[serde(default)]
    pub skipped: u64,
    /// Why there is no copy to restore.
    #[serde(default)]
    pub error: Option<String>,
}

impl RojoBackup {
    /// "3 instances: Workspace.Map, Workspace.Spawn and 1 more".
    pub fn summary(&self) -> String {
        let skipped = if self.skipped > 0 { format!(", {} not copied", self.skipped) } else { String::new() };
        match &self.error {
            Some(error) => format!("Not copied: {error}"),
            None if self.count == 0 => format!("Nothing copied{skipped}"),
            None => format!("{}{skipped}", first_of(&self.paths, self.count)),
        }
    }

    pub fn restorable(&self) -> bool {
        self.error.is_none() && self.count > 0
    }
}

/// What can be asked of a Rojo-synced place or lane.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "rojo", rename_all = "snake_case")]
pub enum RojoAction {
    /// Connect the Rojo in its Studio to its server.
    Connect,
    Disconnect,
    /// Let Rojo make its first sync, or not.
    Accept,
    Abort,
    /// Write what its Studio has back to its files, or with `preview` only list them. Studio wins:
    /// files of instances it does not have go.
    Pull {
        #[serde(default)]
        preview: bool,
    },
    /// Put a backup's instances back in its Studio: the newest that has any without an id.
    Restore {
        #[serde(default)]
        backup: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RojoDone {
    /// What happened, in a sentence.
    pub message: String,
    /// A pull's files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulled: Option<Pulled>,
}

/// The files a pull wrote and removed, or would, relative to the project's folder.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Pulled {
    #[serde(default)]
    pub preview: bool,
    pub written: Vec<String>,
    pub removed: Vec<String>,
    /// Synced instances Studio does not have; their files stay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

/// The most paths kept of a list from Studio, and characters of each.
const MAX_PATHS: usize = 20;
const MAX_PATH: usize = 300;

/// Paths from Studio, cut to what is kept.
pub fn clip(paths: Vec<String>) -> Vec<String> {
    paths.into_iter().take(MAX_PATHS).map(|path| path.chars().take(MAX_PATH).collect()).collect()
}

/// "a, b and 4 more": the first two of `count`.
fn first_of(paths: &[String], count: u64) -> String {
    let shown = &paths[..paths.len().min(2)];
    match count.saturating_sub(shown.len() as u64) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_pending_sync_is_told_in_one_line() {
        let changes =
            |count, paths: &[&str]| RojoChanges { count, paths: paths.iter().map(|p| p.to_string()).collect() };
        let pending = RojoPending {
            added: changes(3, &["Workspace.Door"]),
            changed: changes(0, &[]),
            removed: changes(4, &["Workspace.Map", "Workspace.Spawn", "Workspace.Sky"]),
        };
        assert_eq!(pending.summary(), "3 added, 4 removed (Workspace.Map, Workspace.Spawn and 2 more)");
        assert_eq!(RojoPending::default().summary(), "nothing to change");
    }

    #[test]
    fn studios_summary_is_clipped_and_a_broken_one_is_dropped() {
        let changes = json!({"count": 100, "paths": vec!["x".repeat(1000); 100]});
        let sent = json!({"added": changes, "changed": changes, "removed": changes});
        let pending = RojoPending::lenient(sent).unwrap().unwrap();
        assert_eq!((pending.added.count, pending.added.paths.len(), pending.added.paths[0].len()), (100, 20, 300));
        assert_eq!(RojoPending::lenient(json!({"added": 3})).unwrap(), None);
    }

    #[test]
    fn agents_name_what_to_do_in_one_field() {
        let action = |value| serde_json::from_value::<RojoAction>(value);
        assert_eq!(action(json!({"rojo": "pull", "preview": true})).unwrap(), RojoAction::Pull { preview: true });
        assert_eq!(action(json!({"rojo": "restore"})).unwrap(), RojoAction::Restore { backup: None });
        assert!(action(json!({"rojo": "serve"})).is_err());
    }
}

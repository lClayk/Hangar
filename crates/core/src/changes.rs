//! What an agent changed in Studio through Hangar MCP's instance and script tools: one
//! [`StudioChange`] per tool call that changed the place in Edit mode, recorded by the bridge
//! (`Tools.luau`) and kept on the call's `EventKind::StudioTool`. The agent page lists them with
//! before and after values, and reverts them through the bridge while the Studio that made them
//! runs. Luau runs are not recorded: the bridge cannot tell what they changed.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One tool call's changes, as the bridge recorded them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StudioChange {
    /// The bridge's id for it: "<Studio session>:<number>", so a Studio started since refuses it.
    pub id: String,
    /// What it did, in order; at most the bridge's cap (100).
    pub ops: Vec<ChangeOp>,
    /// Ops left out of `ops`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
    /// The user reverted it from Hangar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reverted: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// One thing a change did. Paths are names from the DataModel, "StarterGui/Shop/Frame" (see
/// `crate::path_name`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ChangeOp {
    /// An instance made (create, clone or insert), with `count` instances in all, itself included.
    Created { path: String, class: String, count: u32 },
    /// An instance removed (parented to nil, so Studio's undo and Hangar's revert bring it back).
    Removed { path: String, class: String },
    /// An instance moved from parent `from`.
    Moved { path: String, class: String, from: String },
    /// A property, an attribute ("attribute Name") or the tags ("tags") set, with the values
    /// before and after as the Studio tools write them (null for none).
    Set {
        path: String,
        name: String,
        #[serde(default)]
        before: Value,
        #[serde(default)]
        after: Value,
    },
    /// A script's source replaced in Studio (one with no file; file edits show in the git diff).
    Source { path: String },
}

impl ChangeOp {
    pub fn path(&self) -> &str {
        match self {
            ChangeOp::Created { path, .. }
            | ChangeOp::Removed { path, .. }
            | ChangeOp::Moved { path, .. }
            | ChangeOp::Set { path, .. }
            | ChangeOp::Source { path } => path,
        }
    }

    /// Where it happened, as path parts (see `crate::path_parts`): the parent an instance was made
    /// in, removed from or moved into, else the instance itself.
    fn place(&self) -> Vec<&str> {
        let mut parts = crate::path_parts(self.path());
        if matches!(self, ChangeOp::Created { .. } | ChangeOp::Removed { .. } | ChangeOp::Moved { .. }) {
            parts.pop();
        }
        parts
    }
}

/// A value as the agent page shows it: text as it is (empty as ""), nothing as "nil", anything
/// else as JSON.
pub fn shown_value(value: &Value) -> String {
    match value {
        Value::Null => "nil".into(),
        Value::String(text) if text.is_empty() => "\"\"".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// What `changes` did together, in a line: "Created 7 instances, changed 12 properties in
/// StarterGui/Shop", counting what each op did and naming the path they all share.
pub fn summary<'a>(changes: impl IntoIterator<Item = &'a StudioChange>) -> String {
    let (mut created, mut removed, mut moved, mut set, mut scripts, mut more) = (0, 0, 0, 0, 0, 0);
    let mut shared: Option<Vec<&str>> = None;
    for change in changes {
        more += change.more;
        for op in &change.ops {
            match op {
                ChangeOp::Created { count, .. } => created += (*count).max(1),
                ChangeOp::Removed { .. } => removed += 1,
                ChangeOp::Moved { .. } => moved += 1,
                ChangeOp::Set { .. } => set += 1,
                ChangeOp::Source { .. } => scripts += 1,
            }
            let names = op.place();
            shared = Some(match shared {
                None => names,
                Some(prefix) => prefix.into_iter().zip(names).take_while(|(a, b)| a == b).map(|(a, _)| a).collect(),
            });
        }
    }
    let count = |n: u32, one: &str, many: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {many}")),
    };
    let parts = [
        count(created, "instance", "instances").map(|c| format!("created {c}")),
        count(set, "property", "properties").map(|c| format!("changed {c}")),
        count(moved, "instance", "instances").map(|c| format!("moved {c}")),
        count(removed, "instance", "instances").map(|c| format!("removed {c}")),
        count(scripts, "script", "scripts").map(|c| format!("edited {c}")),
        count(more, "more change", "more changes").map(|c| format!("and {c}")),
    ];
    let mut line = parts.into_iter().flatten().collect::<Vec<_>>().join(", ");
    if line.is_empty() {
        return "Nothing changed".into();
    }
    line[..1].make_ascii_uppercase();
    if let Some(prefix) = shared.filter(|p| !p.is_empty()) {
        line.push_str(" in ");
        line.push_str(&prefix.join("/"));
    }
    line
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn change(ops: Vec<ChangeOp>) -> StudioChange {
        StudioChange { id: "a:1".into(), ops, more: 0, reverted: false }
    }

    fn set(path: &str, name: &str) -> ChangeOp {
        ChangeOp::Set { path: path.into(), name: name.into(), before: Value::Null, after: json!(1) }
    }

    #[test]
    fn a_summary_counts_by_kind_and_names_the_path_the_changes_share() {
        let built = change(vec![
            ChangeOp::Created { path: "StarterGui/Shop".into(), class: "ScreenGui".into(), count: 7 },
            set("StarterGui/Shop/Frame", "Size"),
            set("StarterGui/Shop/Frame/Title", "Text"),
        ]);
        assert_eq!(summary([&built]), "Created 7 instances, changed 2 properties in StarterGui");

        let one = change(vec![set("StarterGui/Shop/Frame", "Size"), set("StarterGui/Shop/Frame", "Position")]);
        assert_eq!(summary([&one]), "Changed 2 properties in StarterGui/Shop/Frame");
        // A "/" in a name is escaped, so it never splits the name.
        let slashed = change(vec![set("StarterGui/HP\\/MP", "Size"), set("StarterGui/HP\\/XP", "Size")]);
        assert_eq!(summary([&slashed]), "Changed 2 properties in StarterGui");

        let removed = change(vec![ChangeOp::Removed { path: "Workspace/Baseplate".into(), class: "Part".into() }]);
        let mut cut = change(vec![set("Lighting", "ClockTime")]);
        cut.more = 3;
        assert_eq!(summary([&removed, &cut]), "Changed 1 property, removed 1 instance, and 3 more changes");
        assert_eq!(summary([]), "Nothing changed");
    }

    #[test]
    fn the_bridges_record_reads_as_a_change() {
        let wire = json!({"id": "f3a9:2", "ops": [
            {"op": "created", "path": "StarterGui/Shop", "class": "ScreenGui", "count": 3},
            {"op": "set", "path": "StarterGui/Shop/Frame", "name": "Visible", "before": true, "after": false},
            {"op": "set", "path": "Workspace/Door", "name": "attribute Locked", "after": true},
            {"op": "source", "path": "ServerScriptService/Main"}]});
        let read: StudioChange = serde_json::from_value(wire).unwrap();
        assert_eq!(read.ops.len(), 4);
        assert!(matches!(&read.ops[2], ChangeOp::Set { before: Value::Null, .. }));
        assert_eq!(serde_json::to_value(&read).unwrap().get("reverted"), None, "unreverted stays off the wire");
    }
}

//! Node ids, and the diff between two builds of the tree as a [`Patch`].
//!
//! A node's id follows from its parent's id, its name and class, and how many siblings with that
//! name and class come before it. So an id stays the same while the node exists, the same project
//! gives the same ids in every run (a Studio opened from an earlier build still matches), and two
//! builds match up by comparing ids. A renamed instance is a new node.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rbx_dom_weak::types::Variant;

use crate::snapshot::Node;
use crate::{Added, Id, Patch, Updated, dom};

/// The root node's id.
pub(crate) const ROOT_ID: &str = "root";

/// The ids of `children`, in order.
pub(crate) fn child_ids(parent: &str, children: &[Arc<Node>]) -> Vec<Id> {
    let mut seen: HashMap<(&str, &str), u32> = HashMap::new();
    children
        .iter()
        .map(|child| {
            let n = seen.entry((&child.name, &child.class)).or_insert(0);
            let id = make_id(parent, &child.name, &child.class, *n);
            *n += 1;
            id
        })
        .collect()
}

/// 64-bit FNV-1a: small, and the same in every build of Hangar (std's hasher may change).
fn make_id(parent: &str, name: &str, class: &str, n: u32) -> Id {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let parts: [&[u8]; 4] = [parent.as_bytes(), name.as_bytes(), class.as_bytes(), &n.to_le_bytes()];
    for part in parts {
        for byte in part.iter().chain(&[0xff]) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Properties that travel apart from an update's model.
const APART: [&str; 2] = ["Source", "MaterialColors"];

fn same_except_apart(a: &Node, b: &Node) -> bool {
    let kept = |(k, _): &(&String, &Variant)| !APART.contains(&k.as_str());
    a.props.iter().filter(kept).eq(b.props.iter().filter(kept))
}

/// Terrain's colors for every material, when they changed: a material left out of the project
/// file is its default color.
fn material_colors(old: &Node, new: &Node) -> Option<serde_json::Value> {
    let (before, after) = (old.props.get("MaterialColors"), new.props.get("MaterialColors"));
    if before == after {
        return None;
    }
    let colors = match after {
        Some(Variant::MaterialColors(colors)) => colors.clone(),
        _ => Default::default(),
    };
    // Decoding the encoded colors names every material, defaults included.
    let full = rbx_dom_weak::types::MaterialColors::decode(&colors.encode()).ok()?;
    serde_json::to_value(full).ok()
}

/// Diffs `old` against `new`, two versions of the node `id`, into `patch`. Errors are models that
/// could not be written.
pub(crate) fn diff(old: &Node, new: &Node, id: &str, patch: &mut Patch, errors: &mut Vec<String>) {
    let source = match new.props.get("Source") {
        Some(Variant::String(s)) if old.props.get("Source") != new.props.get("Source") => Some(s.clone()),
        _ => None,
    };
    let model = if same_except_apart(old, new) {
        None
    } else {
        dom::model(new, None, false).map_err(|e| errors.push(format!("{}: {e}", new.name))).ok()
    };
    let material_colors = material_colors(old, new);
    if source.is_some() || model.is_some() || material_colors.is_some() {
        patch.updated.push(Updated { id: id.to_string(), name: None, source, model, material_colors });
    }

    let old_ids = child_ids(id, &old.children);
    let new_ids = child_ids(id, &new.children);
    let old_by_id: HashMap<&str, &Arc<Node>> = old_ids.iter().map(String::as_str).zip(&old.children).collect();
    let kept: HashSet<&str> = new_ids.iter().map(String::as_str).collect();
    patch.removed.extend(old_ids.iter().filter(|i| !kept.contains(i.as_str())).cloned());
    for (child_id, child) in new_ids.iter().zip(&new.children) {
        match old_by_id.get(child_id.as_str()) {
            Some(before) if Arc::ptr_eq(before, child) => {}
            Some(before) => diff(before, child, child_id, patch, errors),
            None => match dom::model(child, Some(child_id), true) {
                Ok(model) => {
                    let mut owned = Vec::new();
                    owned_ids(child, child_id, &mut owned);
                    patch.added.push(Added { parent: id.to_string(), model, owned });
                }
                Err(e) => errors.push(format!("{}: {e}", child.name)),
            },
        }
    }
}

/// The ids in `node`'s subtree whose Studio-only children Studio owns (`$ignoreUnknownInstances`),
/// so the bridge never sends changes from inside them.
pub(crate) fn owned_ids(node: &Node, id: &str, out: &mut Vec<Id>) {
    if node.ignore_unknown {
        out.push(id.to_string());
    }
    for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
        owned_ids(child, &child_id, out);
    }
}

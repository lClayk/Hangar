//! Node ids, and the diff between two builds of the tree as a [`Patch`].
//!
//! A node's id follows from its parent's id, its name and class, and how many siblings with that
//! name and class come before it. So an id stays the same while the node exists, the same project
//! gives the same ids in every run (a Studio opened from an earlier build still matches), and two
//! builds match up by comparing ids. A renamed instance is a new node.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use rbx_dom_weak::types::Variant;

use crate::snapshot::{Node, attribute_text};
use crate::{Added, Id, Patch, Updated, dom, value, writeback};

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

/// A service's attributes and tags, which travel on a stand-in (see `service_attributes`).
const ON_STAND_IN: [&str; 2] = ["Attributes", "Tags"];

/// A service's changed properties as JSON, a removed one as its default. Studio cannot load a
/// service from a model, so these travel instead of one; what JSON cannot hold is an error.
fn service_properties(old: &Node, new: &Node, errors: &mut Vec<String>) -> Option<serde_json::Value> {
    let mut out = serde_json::Map::new();
    let keys: std::collections::BTreeSet<&String> = old.props.keys().chain(new.props.keys()).collect();
    for key in keys {
        let after = new.props.get(key);
        if APART.contains(&key.as_str()) || ON_STAND_IN.contains(&key.as_str()) || old.props.get(key) == after {
            continue;
        }
        let json = after
            .or_else(|| writeback::default(&new.class, key))
            .and_then(|v| writeback::json_value(&new.class, key, v));
        match json {
            Some(json) => drop(out.insert(key.clone(), json)),
            None => errors.push(format!("{}: Studio cannot take {key} on a service from files", new.name)),
        }
    }
    (!out.is_empty()).then_some(serde_json::Value::Object(out))
}

/// A service's whole set of attributes and tags as an rbxm of a Folder holding them, when either
/// changed. A model carries every attribute type as it is, and the bridge copies them onto the
/// service, replacing the set as Rojo does.
fn service_attributes(old: &Node, new: &Node, errors: &mut Vec<String>) -> Option<Vec<u8>> {
    if ON_STAND_IN.iter().all(|key| old.props.get(*key) == new.props.get(*key)) {
        return None;
    }
    let mut stand_in = Node::new(&new.name, "Folder");
    for key in ON_STAND_IN {
        if let Some(value) = new.props.get(key) {
            stand_in.props.insert(key.to_string(), value.clone());
        }
    }
    dom::model(&stand_in, None, false).map_err(|e| errors.push(format!("{}: {e}", new.name))).ok()
}

/// A node's `Rojo_Target_<Property>` attributes, as (property, the `Rojo_Id` it points at). A model
/// file's own refs are left out: they go by index in the file, which a rewrite from Studio shifts.
fn targets(node: &Node) -> Vec<(&str, &str)> {
    let Some(Variant::Attributes(attributes)) = node.props.get("Attributes") else { return Vec::new() };
    attributes
        .iter()
        .filter_map(|(key, value)| Some((key.strip_prefix("Rojo_Target_")?, attribute_text(value)?)))
        .collect()
}

/// Live sync sends an updated instance alone and the bridge keeps the references it has, so it
/// cannot point one at another instance. Each it would need to is an error, never dropped silently.
fn unsynced(node: &Node, property: &str) -> String {
    format!(
        "{}.{property} is a reference, which live sync does not set in Studio; a place built from files has it",
        node.name
    )
}

/// References an update changed.
fn changed_refs(old: &Node, new: &Node, errors: &mut Vec<String>) {
    let (before, after) = (targets(old), targets(new));
    let differ = after.iter().filter(|t| !before.contains(t)).chain(before.iter().filter(|t| !after.contains(t)));
    let properties: BTreeSet<&str> = differ.map(|(property, _)| *property).collect();
    errors.extend(properties.into_iter().map(|property| unsynced(new, property)));
}

/// References from an added subtree to instances outside it; those inside travel in its model.
fn outside_refs(root: &Node, errors: &mut Vec<String>) {
    fn each<'a>(node: &'a Node, f: &mut dyn FnMut(&'a Node)) {
        f(node);
        for child in &node.children {
            each(child, f);
        }
    }
    let mut ids = HashSet::new();
    each(root, &mut |node| ids.extend(node.reference_id()));
    each(root, &mut |node| {
        for (property, id) in targets(node) {
            if !ids.contains(id) {
                errors.push(unsynced(node, property));
            }
        }
    });
}

/// Diffs `old` against `new`, two versions of the node `id`, into `patch`. Errors are models that
/// could not be written, and references live sync cannot set.
pub(crate) fn diff(old: &Node, new: &Node, id: &str, patch: &mut Patch, errors: &mut Vec<String>) {
    let source = match new.props.get("Source") {
        Some(Variant::String(s)) if old.props.get("Source") != new.props.get("Source") => Some(s.clone()),
        _ => None,
    };
    let changed = !same_except_apart(old, new);
    let service = value::is_service(&new.class);
    let properties = if changed && service { service_properties(old, new, errors) } else { None };
    let attributes = if changed && service { service_attributes(old, new, errors) } else { None };
    if changed && !service {
        changed_refs(old, new, errors);
    }
    let model = if changed && !service {
        dom::model(new, None, false).map_err(|e| errors.push(format!("{}: {e}", new.name))).ok()
    } else {
        None
    };
    let material_colors = material_colors(old, new);
    let any =
        [source.is_some(), model.is_some(), properties.is_some(), attributes.is_some(), material_colors.is_some()];
    if any.contains(&true) {
        let (id, name) = (id.to_string(), None);
        patch.updated.push(Updated { id, name, source, model, properties, attributes, material_colors });
    }

    // A model file's children come from its cached parse, so an unchanged model hands the same
    // children to every build; skip working out ids for (often thousands of) them.
    let same = |(a, b): (&Arc<Node>, &Arc<Node>)| Arc::ptr_eq(a, b);
    if old.children.len() == new.children.len() && old.children.iter().zip(&new.children).all(same) {
        return;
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
                    outside_refs(child, errors);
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

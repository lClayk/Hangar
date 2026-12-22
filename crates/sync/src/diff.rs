//! Node ids, and the diff between two builds of the tree as a [`Patch`].
//!
//! A node's id follows from its parent's id, its name and class, and how many siblings with that
//! name and class come before it. So an id stays the same while the node exists, the same project
//! gives the same ids in every run (a Studio opened from an earlier build still matches), and two
//! builds match up by comparing ids. A renamed instance is a new node.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use rbx_dom_weak::Ustr;
use rbx_dom_weak::types::Variant;

use crate::snapshot::{Node, attribute_text};
use crate::{Added, Addition, Id, Patch, SetRef, Updated, dom, value, writeback};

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
    let kept = |(k, _): &(&Ustr, &Variant)| !APART.contains(&k.as_str());
    a.props.iter().filter(kept).eq(b.props.iter().filter(kept))
}

/// Whether a shared class's changes (see `Node::shared`) travel as JSON `properties` rather than a
/// model: a service, which Studio cannot load from a model, and Terrain, which there is only one
/// of. Another shared instance's travel as a model with the `keys` Studio takes from it.
fn by_properties(class: &str) -> bool {
    value::is_service(class) || class == "Terrain"
}

/// The properties of a shared instance whose files' value changed, which Studio takes from its
/// model (a service's, from JSON) and nothing else. One the files stop setting stays as Studio has
/// it, as Rojo leaves it. References travel apart, as the patch's `refs`. One Luau cannot write
/// (`Lighting.Technology`) is an error: the place file takes it, an open Studio cannot. The bridge
/// fails a patch with a key Studio still refuses (a MeshPart's `MeshId`).
fn shared_keys(old: &Node, new: &Node, errors: &mut Vec<String>) -> Vec<String> {
    let differs = |(key, value): &(&Ustr, &Variant)| {
        !NEVER_REPLACE.contains(&key.as_str())
            && !matches!(value, Variant::Ref(_))
            && old.props.get(key) != Some(*value)
    };
    let changed = new.props.iter().filter(differs).map(|(key, _)| key.to_string());
    let (keys, unwritable): (Vec<String>, Vec<String>) = changed.partition(|key| value::scriptable(&new.class, key));
    for key in unwritable {
        errors.push(format!(
            "{}.{key} cannot be set in an open Studio; it applies when Hangar builds the place",
            new.name
        ));
    }
    keys
}

/// Saved properties Luau cannot write that still never call for a new instance, nor travel in a
/// shared instance's keys: identity and caches Studio keeps itself, streaming meshes it remakes,
/// and what travels apart (attributes, tags, Source, Terrain's colors, a pivot set from its marker).
const NEVER_REPLACE: [&str; 14] = [
    "Attributes",
    "Tags",
    "Source",
    "MaterialColors",
    "WorldPivotData",
    "UniqueId",
    "HistoryId",
    "SourceAssetId",
    "SerializedOverrides",
    "ScriptGuid",
    "SlimHash",
    "ModelMeshData",
    "ModelMeshCFrame",
    "ModelMeshSize",
];

/// Whether `old` and `new` differ in a saved property Luau cannot write (a union's geometry), which
/// only a new instance takes. A property left out is its default.
fn needs_replace(old: &Node, new: &Node) -> bool {
    fn of<'n>(node: &'n Node, key: &str) -> Option<&'n Variant> {
        node.props.get(key).or_else(|| writeback::default(&node.class, key))
    }
    let keys: BTreeSet<&Ustr> = old.props.keys().chain(new.props.keys()).collect();
    keys.into_iter().any(|key| {
        !NEVER_REPLACE.contains(&key.as_str())
            && value::saved_unwritable(&new.class, key)
            && of(old, key) != of(new, key)
    })
}

/// Terrain's colors for every material, when the files set them and they changed: a material left
/// out of the project file is its default color. Colors the files stop setting stay as Studio has
/// them, as any property of a shared instance does.
fn material_colors(old: &Node, new: &Node) -> Option<serde_json::Value> {
    let Some(Variant::MaterialColors(colors)) = new.props.get("MaterialColors") else { return None };
    if old.props.get("MaterialColors") == new.props.get("MaterialColors") {
        return None;
    }
    // Decoding the encoded colors names every material, defaults included.
    let full = rbx_dom_weak::types::MaterialColors::decode(&colors.encode()).ok()?;
    serde_json::to_value(full).ok()
}

/// A shared instance's attributes and tags, which travel on a stand-in (see `shared_attributes`).
const ON_STAND_IN: [&str; 2] = ["Attributes", "Tags"];

/// A service's (or Terrain's) changed properties as JSON (see `shared_keys`). Studio cannot load a
/// service from a model, so these travel instead of one. What JSON cannot hold is an error, as is
/// what Luau cannot set.
fn service_properties(old: &Node, new: &Node, errors: &mut Vec<String>) -> Option<serde_json::Value> {
    let mut out = serde_json::Map::new();
    for key in shared_keys(old, new, errors) {
        match new.props.get(&key).and_then(|v| writeback::json_value(&new.class, &key, v)) {
            Some(json) => drop(out.insert(key, json)),
            None => errors.push(format!("{}: Studio cannot take {key} on a {} from files", new.name, new.class)),
        }
    }
    (!out.is_empty()).then_some(serde_json::Value::Object(out))
}

/// A shared instance's whole set of attributes and tags as an rbxm of a Folder holding them, when
/// the files set either and either changed. A model carries every attribute type as it is, and the
/// bridge copies them onto the instance, replacing the set as Rojo does. Where the files set
/// neither, Studio's stay.
fn shared_attributes(old: &Node, new: &Node, errors: &mut Vec<String>) -> Option<Vec<u8>> {
    if !new.sets_attributes() || ON_STAND_IN.iter().all(|key| old.props.get(key) == new.props.get(key)) {
        return None;
    }
    let mut stand_in = Node::new(&new.name, "Folder");
    for key in ON_STAND_IN {
        if let Some(value) = new.props.get(key) {
            stand_in.props.insert(key.into(), value.clone());
        }
    }
    dom::model(&stand_in, None, false).map_err(|e| errors.push(format!("{}: {e}", new.name))).ok()
}

/// A node's `Rojo_Target_<Property>` attributes, as (property, the `Rojo_Id` it points at). A model
/// file's own refs are apart (`Node::refs`): they go by index in the file.
pub(crate) fn targets(node: &Node) -> Vec<(&str, &str)> {
    let Some(Variant::Attributes(attributes)) = node.props.get("Attributes") else { return Vec::new() };
    attributes
        .iter()
        .filter_map(|(key, value)| Some((key.strip_prefix("Rojo_Target_")?, attribute_text(value)?)))
        .collect()
}

/// A model-file instance: its file, and its index in it.
type FileKey<'a> = (&'a Path, u32);

/// What points at something: the referring node's id and the property.
type Referrers<'a> = Vec<(Id, &'a str)>;

/// Every `Rojo_Id` of the new tree with its node's id (None when two nodes share it), and what
/// points at each through `Rojo_Target_` attributes.
#[derive(Default)]
struct RojoIds<'a> {
    ids: HashMap<&'a str, Option<Id>>,
    into: HashMap<&'a str, Referrers<'a>>,
}

/// Resolves references to ids over one diff, and gathers the ones Studio must set (see
/// [`Patch::refs`]): a model holds only the instances it carries, so references out of it, and
/// those of and into an instance Studio replaces, need setting apart.
struct Refs<'a> {
    /// The new tree, for its `Rojo_Id`s.
    root: &'a Node,
    /// Each instance of the model files the diff entered by file and index, in the old tree and in
    /// the new one, and what points at each in the new one.
    old: HashMap<FileKey<'a>, Id>,
    new: HashMap<FileKey<'a>, Id>,
    into: HashMap<FileKey<'a>, Referrers<'a>>,
    files: HashSet<&'a Path>,
    /// Worked out the first time a `Rojo_Id` reference needs it.
    rojo: Option<RojoIds<'a>>,
    set: BTreeMap<(Id, String), Option<Id>>,
}

/// Indexes the model file rooted at `node`, the node `id`: each instance's id by its index in the
/// file, and what points at each.
fn index_file<'a>(
    node: &'a Node,
    id: &str,
    ids: &mut HashMap<FileKey<'a>, Id>,
    into: &mut HashMap<FileKey<'a>, Referrers<'a>>,
) {
    if let (Some(owner), Some(index)) = (node.owner.as_deref(), node.file_index) {
        ids.insert((owner, index), id.to_string());
        for (property, target) in &node.refs {
            into.entry((owner, *target)).or_default().push((id.to_string(), property.as_str()));
        }
    }
    for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
        index_file(child, &child_id, ids, into);
    }
}

impl<'a> Refs<'a> {
    fn new(root: &'a Node) -> Self {
        Refs {
            root,
            old: HashMap::new(),
            new: HashMap::new(),
            into: HashMap::new(),
            files: HashSet::new(),
            rojo: None,
            set: BTreeMap::new(),
        }
    }

    fn set(&mut self, id: &str, property: &str, target: Option<Id>) {
        self.set.insert((id.to_string(), property.to_string()), target);
    }

    /// The diff reached the node `id`, `old` and `new` versions of it; at a model file's root,
    /// index both versions of the file.
    fn enter(&mut self, old: &'a Node, new: &'a Node, id: &str) {
        let (Some(owner), Some(0)) = (new.owner.as_deref(), new.file_index) else { return };
        if self.files.insert(owner) {
            index_file(new, id, &mut self.new, &mut self.into);
            if old.owner.as_deref() == Some(owner) && old.file_index == Some(0) {
                index_file(old, id, &mut self.old, &mut HashMap::new());
            }
        }
    }

    fn rojo(&mut self) -> &RojoIds<'a> {
        fn walk<'a>(node: &'a Node, id: &str, rojo: &mut RojoIds<'a>) {
            if let Some(reference) = node.reference_id() {
                rojo.ids.entry(reference).and_modify(|slot| *slot = None).or_insert_with(|| Some(id.to_string()));
            }
            for (property, target) in targets(node) {
                rojo.into.entry(target).or_default().push((id.to_string(), property));
            }
            for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
                walk(child, &child_id, rojo);
            }
        }
        let root = self.root;
        self.rojo.get_or_insert_with(|| {
            let mut rojo = RojoIds::default();
            walk(root, ROOT_ID, &mut rojo);
            rojo
        })
    }

    /// The node `rojo_id` names, if exactly one does.
    fn rojo_target(&mut self, rojo_id: &str) -> Option<Id> {
        self.rojo().ids.get(rojo_id).cloned().flatten()
    }

    /// The references of the node `id` (versions `old` and `new`) that changed, or with `sent`
    /// (Studio got its model, and may replace the instance) all of its own and all into it.
    fn update(&mut self, old: &'a Node, new: &'a Node, id: &str, sent: bool) {
        let mut found: Vec<(&str, Option<Id>)> = Vec::new();
        if let Some(owner) = new.owner.as_deref().filter(|owner| self.files.contains(owner)) {
            let before = |index: &u32| old.owner.as_deref().and_then(|o| self.old.get(&(o, *index))).cloned();
            let properties: BTreeSet<&String> = old.refs.keys().chain(new.refs.keys()).collect();
            for property in properties {
                let target = new.refs.get(property).and_then(|index| self.new.get(&(owner, *index))).cloned();
                if sent || old.refs.get(property).and_then(before) != target {
                    found.push((property.as_str(), target));
                }
            }
            if let Some(index) = new.file_index.filter(|_| sent) {
                for (referrer, property) in self.into.get(&(owner, index)).cloned().unwrap_or_default() {
                    self.set(&referrer, property, Some(id.to_string()));
                }
            }
        }
        let (before, after) = (targets(old), targets(new));
        let properties: BTreeSet<&str> = before.iter().chain(&after).map(|(property, _)| *property).collect();
        for property in properties {
            let target = after.iter().find(|(p, _)| *p == property).map(|(_, target)| *target);
            if sent || before.iter().find(|(p, _)| *p == property).map(|(_, target)| *target) != target {
                let resolved = target.and_then(|target| self.rojo_target(target));
                found.push((property, resolved));
            }
        }
        if let Some(reference) = new.reference_id().filter(|_| sent) {
            for (referrer, property) in self.rojo().into.get(reference).cloned().unwrap_or_default() {
                self.set(&referrer, property, Some(id.to_string()));
            }
        }
        for (property, target) in found {
            self.set(id, property, target);
        }
    }

    /// The references of an added subtree (its root `root`, the node `id`) out of itself, and those
    /// into it from outside; the ones inside travel in its model.
    fn add(&mut self, root: &'a Node, id: &str) {
        fn walk<'a>(node: &'a Node, id: &str, out: &mut Vec<(&'a Node, Id)>) {
            out.push((node, id.to_string()));
            for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
                walk(child, &child_id, out);
            }
        }
        let mut nodes = Vec::new();
        walk(root, id, &mut nodes);
        let inside: HashSet<&str> = nodes.iter().map(|(_, id)| id.as_str()).collect();
        let carried: HashSet<FileKey> =
            nodes.iter().filter_map(|(node, _)| Some((node.owner.as_deref()?, node.file_index?))).collect();
        let named: HashSet<&str> = nodes.iter().filter_map(|(node, _)| node.reference_id()).collect();
        let mut found: Vec<(Id, &str, Option<Id>)> = Vec::new();
        for (node, node_id) in &nodes {
            if let Some(owner) = node.owner.as_deref().filter(|owner| self.files.contains(owner)) {
                for (property, index) in node.refs.iter().filter(|(_, index)| !carried.contains(&(owner, **index))) {
                    found.push((node_id.clone(), property.as_str(), self.new.get(&(owner, *index)).cloned()));
                }
                let referrers = node.file_index.and_then(|index| self.into.get(&(owner, index)));
                for (referrer, property) in referrers.into_iter().flatten() {
                    if !inside.contains(referrer.as_str()) {
                        found.push((referrer.clone(), *property, Some(node_id.clone())));
                    }
                }
            }
            for (property, target) in targets(node).into_iter().filter(|(_, target)| !named.contains(target)) {
                let resolved = self.rojo_target(target);
                found.push((node_id.clone(), property, resolved));
            }
            if let Some(reference) = node.reference_id() {
                for (referrer, property) in self.rojo().into.get(reference).cloned().unwrap_or_default() {
                    if !inside.contains(referrer.as_str()) {
                        found.push((referrer, property, Some(node_id.clone())));
                    }
                }
            }
        }
        for (referrer, property, target) in found {
            self.set(&referrer, property, target);
        }
    }
}

/// Diffs `old` against `new`, two versions of the node `id`, into `patch`. Errors are models that
/// could not be written, and properties Studio cannot take.
pub(crate) fn diff(old: &Node, new: &Node, id: &str, patch: &mut Patch, errors: &mut Vec<String>) {
    let mut refs = Refs::new(new);
    diff_node(old, new, id, patch, errors, &mut refs);
    patch.refs.extend(refs.set.into_iter().map(|((id, property), target)| SetRef { id, property, target }));
}

/// What a reference names before it is resolved: an instance of its own model file by index, a
/// `Rojo_Id`, or nothing (a model file's nil ref, which it holds as surely as the others).
enum Pointer<'a> {
    File(&'a Path, u32),
    Rojo(&'a str),
    Nil,
}

/// A node's id, and which of the added subtrees it is in (see [`use_files_refs`]).
type Placed = (Id, Option<usize>);

/// Every reference of the tree under `root` (the node `ROOT_ID`), as a build resolves them.
#[derive(Default)]
struct AllRefs<'a> {
    files: HashMap<FileKey<'a>, Placed>,
    rojo: HashMap<&'a str, Option<Placed>>,
    /// Each reference: its node, the property, and what it names.
    refs: Vec<(Placed, &'a str, Pointer<'a>)>,
}

impl<'a> AllRefs<'a> {
    fn walk(&mut self, node: &'a Node, id: &str, mut region: Option<usize>, added: &HashMap<&str, usize>) {
        region = added.get(id).copied().or(region);
        let placed = (id.to_string(), region);
        if let (Some(owner), Some(index)) = (node.owner.as_deref(), node.file_index) {
            self.files.insert((owner, index), placed.clone());
            for (property, target) in &node.refs {
                self.refs.push((placed.clone(), property.as_str(), Pointer::File(owner, *target)));
            }
            for (property, value) in &node.props {
                if matches!(value, Variant::Ref(target) if target.is_none()) {
                    self.refs.push((placed.clone(), property.as_str(), Pointer::Nil));
                }
            }
        }
        if let Some(reference) = node.reference_id() {
            self.rojo.entry(reference).and_modify(|slot| *slot = None).or_insert_with(|| Some(placed.clone()));
        }
        // After the file's own refs, so an attribute wins, as in a build.
        for (property, target) in targets(node) {
            self.refs.push((placed.clone(), property, Pointer::Rojo(target)));
        }
        for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
            self.walk(child, &child_id, region, added);
        }
    }

    /// What `pointer` names, as a build resolves it; None where the files leave it unresolved.
    fn target(&self, pointer: &Pointer<'a>) -> Option<&Placed> {
        match pointer {
            Pointer::File(owner, index) => self.files.get(&(*owner, *index)),
            Pointer::Rojo(reference) => self.rojo.get(reference).and_then(Option::as_ref),
            Pointer::Nil => None,
        }
    }
}

/// Every reference of the tree under `root` (the node `id`) as a build resolves it, by the
/// referring node's id: each property with the id it points at, None where the files leave it
/// unresolved or nil. A hydrate compares them with Studio's once it has matched the ids.
pub(crate) fn resolved_refs(root: &Node, id: &str) -> HashMap<Id, BTreeMap<String, Option<Id>>> {
    let mut all = AllRefs::default();
    all.walk(root, id, None, &HashMap::new());
    let mut out: HashMap<Id, BTreeMap<String, Option<Id>>> = HashMap::new();
    for ((referrer, _), property, pointer) in &all.refs {
        // In walk order, so an attribute wins over the file's own ref, as in a build.
        let target = all.target(pointer).map(|(target, _)| target.clone());
        out.entry(referrer.clone()).or_default().insert(property.to_string(), target);
    }
    out
}

/// The references Use files sets in Studio once it has given the instances `updated` the files'
/// version and added the subtrees `added`: those of each updated instance and those into it (its
/// copy has none, and Studio may replace it), and those into or out of an added subtree (one
/// between its own instances travels in its model). Each as a build resolves it; an updated
/// instance's reference the files leave nil or unresolved is set to nil.
pub(crate) fn use_files_refs(root: &Node, updated: &[Id], added: &[Id]) -> Vec<SetRef> {
    let regions: HashMap<&str, usize> = added.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut all = AllRefs::default();
    all.walk(root, ROOT_ID, None, &regions);
    let updated: HashSet<&str> = updated.iter().map(String::as_str).collect();
    let mut set: BTreeMap<(Id, String), Option<Id>> = BTreeMap::new();
    for ((referrer, region), property, pointer) in &all.refs {
        let target = all.target(pointer);
        let touches = updated.contains(referrer.as_str()) || target.is_some_and(|(t, _)| updated.contains(t.as_str()));
        let crosses = target.is_some_and(|(_, other)| other != region && (region.is_some() || other.is_some()));
        if touches || crosses {
            set.insert((referrer.clone(), property.to_string()), target.map(|(t, _)| t.clone()));
        }
    }
    set.into_iter().map(|((id, property), target)| SetRef { id, property, target }).collect()
}

fn diff_node<'a>(
    old: &'a Node,
    new: &'a Node,
    id: &str,
    patch: &mut Patch,
    errors: &mut Vec<String>,
    refs: &mut Refs<'a>,
) {
    // A project can mount an rbxm directly. Its root is rebuilt even when its parsed children
    // are shared. Avoid indexing both copies of the entire model for an edit elsewhere.
    let same = |(a, b): (&Arc<Node>, &Arc<Node>)| Arc::ptr_eq(a, b);
    let same_children = old.children.shared_with(&new.children)
        || (old.children.len() == new.children.len() && old.children.iter().zip(new.children.iter()).all(same));
    if same_children
        && new.file_index == Some(0)
        && old.file_index == Some(0)
        && old.owner == new.owner
        && old.refs == new.refs
        && old.props == new.props
    {
        return;
    }
    refs.enter(old, new, id);
    let source = match new.props.get("Source") {
        Some(Variant::String(s)) if old.props.get("Source") != new.props.get("Source") => Some(s.clone()),
        _ => None,
    };
    let changed = !same_except_apart(old, new);
    // The files set only some of a shared instance, so Studio keeps it and takes what they set.
    let shared = new.shared();
    let json = shared && by_properties(&new.class);
    let properties = if changed && json { service_properties(old, new, errors) } else { None };
    let attributes = if changed && shared { shared_attributes(old, new, errors) } else { None };
    // A saved pivot travels as the model's marker, so a changed one sends the model, keys or not.
    let keys = (changed && shared && !json)
        .then(|| shared_keys(old, new, errors))
        .filter(|keys| !keys.is_empty() || old.props.get("WorldPivotData") != new.props.get("WorldPivotData"));
    let model = if (changed && !shared) || keys.is_some() {
        dom::model(new, None, false).map_err(|e| errors.push(format!("{}: {e}", new.name))).ok()
    } else {
        None
    };
    refs.update(old, new, id, model.is_some() && !shared);
    let replace = model.is_some() && !shared && needs_replace(old, new);
    let material_colors = material_colors(old, new);
    let any =
        [source.is_some(), model.is_some(), properties.is_some(), attributes.is_some(), material_colors.is_some()];
    if any.contains(&true) {
        let (id, name) = (id.to_string(), None);
        let update = Updated { id, name, source, model, keys, properties, attributes, material_colors, replace };
        patch.updated.push(update);
    }

    if same_children {
        return;
    }
    // An edit keeps every sibling's name and class in place, so the ids line up and only the few
    // rebuilt children need theirs: hashing every sibling's id costs far more in a big folder.
    const FEW: usize = 16;
    let aligned = old.children.len() == new.children.len()
        && old
            .children
            .iter()
            .zip(new.children.iter())
            .all(|(a, b)| same((a, b)) || (a.name == b.name && a.class == b.class));
    let rebuilt = || (0..new.children.len()).filter(|&i| !same((&old.children[i], &new.children[i])));
    if aligned && rebuilt().nth(FEW).is_none() {
        for i in rebuilt() {
            let child = &new.children[i];
            let n = new.children[..i].iter().filter(|c| c.name == child.name && c.class == child.class).count();
            let child_id = make_id(id, &child.name, &child.class, n as u32);
            diff_node(&old.children[i], child, &child_id, patch, errors, refs);
        }
        return;
    }
    let old_ids = child_ids(id, &old.children);
    let new_ids = child_ids(id, &new.children);
    let old_by_id: HashMap<&str, &Arc<Node>> = old_ids.iter().map(String::as_str).zip(old.children.iter()).collect();
    let kept: HashSet<&str> = new_ids.iter().map(String::as_str).collect();
    patch.removed.extend(old_ids.iter().filter(|i| !kept.contains(i.as_str())).cloned());
    for (child_id, child) in new_ids.iter().zip(new.children.iter()) {
        match old_by_id.get(child_id.as_str()) {
            Some(before) if Arc::ptr_eq(before, child) => {}
            Some(before) => diff_node(before, child, child_id, patch, errors, refs),
            None => {
                for (root, root_id) in additions(child, child_id, id, &mut patch.added, errors) {
                    refs.add(root, &root_id);
                }
            }
        }
    }
}

/// Adds what brings the new node `id` under `parent` to Studio to `out`, in order: its whole
/// subtree as one model, or for a service under the root, which Studio cannot load from a model,
/// the service with its properties, attributes and tags and then each child the same way. Answers
/// the nodes that went as models, with their ids.
pub(crate) fn additions<'a>(
    node: &'a Node,
    id: &str,
    parent: &str,
    out: &mut Vec<Added>,
    errors: &mut Vec<String>,
) -> Vec<(&'a Node, Id)> {
    if parent != ROOT_ID || !value::is_service(&node.class) {
        return match dom::model(node, Some(id), true) {
            Ok(model) => {
                let mut owned = Vec::new();
                owned_ids(node, id, &mut owned);
                out.push(Added { parent: parent.to_string(), addition: Addition::Model(model), owned });
                vec![(node, id.to_string())]
            }
            Err(e) => {
                errors.push(format!("{}: {e}", node.name));
                Vec::new()
            }
        };
    }
    let bare = Node::new(&node.name, &node.class);
    let addition = Addition::Service {
        id: id.to_string(),
        class: node.class.clone(),
        properties: service_properties(&bare, node, errors),
        attributes: shared_attributes(&bare, node, errors),
    };
    let owned = if node.ignore_unknown { vec![id.to_string()] } else { Vec::new() };
    out.push(Added { parent: parent.to_string(), addition, owned });
    let mut models = Vec::new();
    for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
        models.extend(additions(child, &child_id, id, out, errors));
    }
    models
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

//! Turns nodes into rbx-dom instances and binary files, resolving references the way Rojo does.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use rbx_dom_weak::types::{
    Attributes, CFrame, Color3, Color3uint8, ContentType, FontStyle, Matrix3, Ref, Variant, VariantType, Vector3,
};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rbx_reflection::{DataType, Scriptability};
use serde_json::{Value, json};

use crate::Id;
use crate::diff::child_ids;
use crate::snapshot::Node;

/// The attribute that carries a node's id into Studio.
pub const ID_ATTRIBUTE: &str = "HangarId";
/// The attribute that carries a saved pivot into Studio (see `saved_pivot`); the bridge sets the
/// pivot from it and removes it. A "__" name, which every bridge treats as a marker: never sent
/// back as an edit, and writeback drops it from anything it writes.
pub const PIVOT_ATTRIBUTE: &str = "__HangarPivot";

/// Reads a binary model or place. A damaged file is an error, never a crash: one whose counts its
/// length cannot hold is refused before rbx_binary sees it (see `counts_fit`), and rbx_binary's
/// panics on others, such as a file cut short mid-save, are caught without a word on stderr.
pub fn read_binary(bytes: &[u8]) -> Result<WeakDom, String> {
    const DAMAGED: &str = "it is damaged or incomplete";
    if !counts_fit(bytes) {
        return Err(DAMAGED.into());
    }
    match quietly(|| rbx_binary::from_reader(bytes)) {
        Ok(read) => read.map_err(|e| e.to_string()),
        Err(_) => Err(DAMAGED.into()),
    }
}

/// Whether a binary file's counts fit its length. rbx_binary allocates up front from its header's
/// type and instance counts and from each chunk's sizes, and an allocation too big to make aborts
/// the process, which no catch_unwind stops. The bounds are the format's own, so no file that
/// reads is refused: each type has an INST chunk, each instance takes 4 bytes of one, and a chunk
/// decompresses to at most 255 times its LZ4 size or 32768 times its zstd size. Anything that is
/// not a binary file passes, for rbx_binary to refuse.
fn counts_fit(bytes: &[u8]) -> bool {
    let Some(header) = bytes.get(..32).filter(|header| header.starts_with(b"<roblox!")) else { return true };
    let u32_at = |data: &[u8], at: usize| u64::from(u32::from_le_bytes([0, 1, 2, 3].map(|i| data[at + i])));
    let (types, instances) = (u32_at(header, 16), u32_at(header, 20));
    let (mut inst_chunks, mut referents) = (0u64, 0u64);
    let mut rest = &bytes[32..];
    // Each chunk: a name, its compressed size (0 when stored as it is), its size, 4 reserved bytes.
    while let Some(chunk) = rest.get(..16) {
        let (name, compressed, len) = (&chunk[..4], u32_at(chunk, 4), u32_at(chunk, 8));
        let stored = if compressed == 0 { len } else { compressed };
        let end = 16 + stored as usize;
        let Some(data) = rest.get(16..end) else { return false };
        if compressed != 0 {
            let ratio = if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) { 32_768 } else { 255 };
            if data.len() < 4 || len > compressed * ratio {
                return false;
            }
        }
        match name {
            // A type id, a name's length, a format byte and a count, then a referent per instance.
            b"INST" => {
                inst_chunks += 1;
                referents += len.saturating_sub(13) / 4;
            }
            b"END\0" => break,
            _ => {}
        }
        rest = &rest[end..];
    }
    types <= inst_chunks && instances <= referents
}

/// Runs `read`, catching a panic without the panic hook seeing it: a damaged file is an error
/// (see `read_binary`), not a crash for stderr or the app's log. The hook installed first wraps
/// whatever hook was there, and stays quiet only on a thread inside this call.
fn quietly<T>(read: impl FnOnce() -> T + std::panic::UnwindSafe) -> std::thread::Result<T> {
    thread_local! {
        static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let loud = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // try_with: a panic while thread locals are torn down must still be told.
            if !QUIET.try_with(std::cell::Cell::get).unwrap_or(false) {
                loud(info);
            }
        }));
    });
    QUIET.with(|quiet| quiet.set(true));
    let result = std::panic::catch_unwind(read);
    QUIET.with(|quiet| quiet.set(false));
    result
}

/// A place file to build on with [`DomBuilder::overlay`], binary or XML, without the markers a
/// place built by Hangar and then published may still carry: ids that name nothing now, and an old
/// Studio's token. A damaged file is an error, as in `read_binary`.
pub fn read_base(bytes: &[u8]) -> Result<WeakDom, String> {
    let mut dom = match bytes.starts_with(b"<roblox!") {
        true => read_binary(bytes)?,
        false => crate::snapshot::read_xml(bytes)?,
    };
    let all: Vec<Ref> = dom.descendants().map(|i| i.referent()).collect();
    for referent in all {
        let Some(instance) = dom.get_by_ref_mut(referent) else { continue };
        if let Some(Variant::Attributes(attributes)) = instance.properties.get_mut(&"Attributes".into()) {
            for marker in [ID_ATTRIBUTE, "HangarToken", "HangarPort", "HangarBase"] {
                attributes.remove(marker);
            }
        }
    }
    Ok(dom)
}

/// A pivot a model file saved: a Model's `WorldPivotData`, or a part's `PivotOffset` when it is
/// not the identity. What Hangar sends to Studio carries each as [`PIVOT_ATTRIBUTE`] too:
/// `WorldPivotData` is a property no plugin can set, so an update copied onto a live Model could not
/// carry it otherwise, and Studios opening Hangar's place files were seen with every Model's pivot at
/// its bounding box center even with `WorldPivotData` and `NeedsPivotMigration` in the file.
fn saved_pivot(node: &Node) -> Option<CFrame> {
    let identity = CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity());
    match (node.props.get("WorldPivotData"), node.props.get("PivotOffset")) {
        (Some(Variant::OptionalCFrame(pivot)), _) => *pivot,
        (_, Some(Variant::CFrame(offset))) if *offset != identity => Some(*offset),
        _ => None,
    }
}

/// Builds instances from nodes into one dom, then resolves references between them.
pub(crate) struct DomBuilder<'a> {
    pub dom: WeakDom,
    inserted: Vec<(Ref, &'a Node)>,
    by_file_index: HashMap<(&'a Path, u32), Ref>,
    by_rojo_id: HashMap<&'a str, Option<Ref>>,
    /// Stamp saved pivots ([`PIVOT_ATTRIBUTE`]): set for what Studio loads from Hangar, never for a
    /// build written as Rojo writes it.
    pivots: bool,
}

impl<'a> DomBuilder<'a> {
    pub fn new(root: InstanceBuilder) -> Self {
        DomBuilder {
            dom: WeakDom::new(root),
            inserted: Vec::new(),
            by_file_index: HashMap::new(),
            by_rojo_id: HashMap::new(),
            pivots: false,
        }
    }

    /// A builder for what Hangar sends to Studio, saved pivots stamped.
    pub fn for_studio(root: InstanceBuilder) -> Self {
        DomBuilder { pivots: true, ..DomBuilder::new(root) }
    }

    /// `for_studio`, building into `dom`, a place read with `read_base`, by `overlay`.
    pub fn for_studio_on(dom: WeakDom) -> Self {
        DomBuilder {
            dom,
            inserted: Vec::new(),
            by_file_index: HashMap::new(),
            by_rojo_id: HashMap::new(),
            pivots: true,
        }
    }

    /// Inserts `node` under `parent`, with its descendants when `children` is set. With the node's
    /// `id`, every instance gets its id as the `HangarId` attribute.
    pub fn insert(&mut self, parent: Ref, node: &'a Node, id: Option<&str>, children: bool) -> Ref {
        let builder = InstanceBuilder::with_property_capacity(node.class.as_str(), node.props.len() + 2)
            .with_name(node.name.as_str());
        let referent = self.dom.insert(parent, builder);
        self.fill(referent, node, id, false);
        self.record(referent, node);
        if children {
            let ids = id.map(|id| child_ids(id, &node.children));
            for (i, child) in node.children.iter().enumerate() {
                self.insert(referent, child, ids.as_ref().map(|ids| ids[i].as_str()), true);
            }
        }
        referent
    }

    /// Gives the instance `referent` `node`'s properties: over its own with `keep` (an instance the
    /// files share with a place, see `overlay`), else in their place. With the node's `id`, it gets
    /// the id as the `HangarId` attribute.
    fn fill(&mut self, referent: Ref, node: &Node, id: Option<&str>, keep: bool) {
        let pivot = if self.pivots { saved_pivot(node) } else { None };
        let Some(instance) = self.dom.get_by_ref_mut(referent) else { return };
        let properties = &mut instance.properties;
        if !keep {
            properties.clear();
        } else if node.sets_attributes() {
            // The files own its attributes and tags as one set where they set either.
            properties.remove(&"Attributes".into());
            properties.remove(&"Tags".into());
        }
        for (key, value) in &node.props {
            properties.insert(key.as_str().into(), value.clone());
        }
        // Studio does not apply the saved pivot of a Model loaded without NeedsPivotMigration
        // (rojo-rbx/rojo#628), and rbx_binary writes it only where some instance of the class has
        // it. So every Model Hangar writes carries it: false, as Studio saves it.
        if crate::value::is_a(&node.class, "Model") {
            properties.entry("NeedsPivotMigration".into()).or_insert(Variant::Bool(false));
        }
        // rbx_binary also fills in what one instance of a class lacks and another has with the class
        // default. TextWrapped off after TextScaled turns TextScaled off again as Studio loads it.
        if matches!(node.props.get("TextScaled"), Some(Variant::Bool(true))) && !node.props.contains_key("TextWrapped")
        {
            properties.insert("TextWrapped".into(), Variant::Bool(true));
        }
        if id.is_none() && pivot.is_none() {
            return;
        }
        let mut attributes = match properties.remove(&"Attributes".into()) {
            Some(Variant::Attributes(attributes)) => attributes,
            _ => Attributes::new(),
        };
        if let Some(id) = id {
            attributes.insert(ID_ATTRIBUTE.to_string(), Variant::String(id.to_string()));
        }
        if let Some(pivot) = pivot {
            attributes.insert(PIVOT_ATTRIBUTE.to_string(), Variant::CFrame(pivot));
        }
        properties.insert("Attributes".into(), Variant::Attributes(attributes));
    }

    fn record(&mut self, referent: Ref, node: &'a Node) {
        self.inserted.push((referent, node));
        if let (Some(owner), Some(index)) = (node.owner.as_deref(), node.file_index) {
            self.by_file_index.insert((owner, index), referent);
        }
        if let Some(id) = node.reference_id() {
            self.by_rojo_id
                .entry(id)
                .and_modify(|slot| *slot = None) // a duplicate id resolves to nothing, as in Rojo
                .or_insert(Some(referent));
        }
    }

    /// Builds `node`'s children (ids from `id`) under `parent`, an instance of the dom the builder
    /// holds, the way Rojo serves files into an open place: each child takes the instance of its
    /// name and class there (in order, for siblings alike), its children the same way, so a
    /// reference into what the files hold still points at it. An instance the files own gets
    /// exactly the files' properties, and its other children go. One they share with the place
    /// (see `Node::shared`) keeps the properties the files do not set, and its attributes and tags
    /// where they set neither. Other children stay under a node with `$ignoreUnknownInstances`,
    /// and the DataModel keeps its other services. With an empty `parent` this is `insert` of every
    /// child.
    pub fn overlay(&mut self, parent: Ref, node: &'a Node, id: &str) {
        let at_root = parent == self.dom.root_ref();
        let mut existing: HashMap<(String, String), VecDeque<Ref>> = HashMap::new();
        for referent in children_of(&self.dom, parent) {
            if let Some(instance) = self.dom.get_by_ref(referent) {
                let key = (instance.name.clone(), instance.class.to_string());
                existing.entry(key).or_default().push_back(referent);
            }
        }
        for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
            let alike = existing.get_mut(&(child.name.clone(), child.class.clone()));
            match alike.and_then(VecDeque::pop_front) {
                Some(base) => {
                    self.fill(base, child, Some(&child_id), child.shared());
                    self.record(base, child);
                    self.overlay(base, child, &child_id);
                }
                None => {
                    self.insert(parent, child, Some(&child_id), true);
                }
            }
        }
        if at_root || node.ignore_unknown {
            return;
        }
        for left in existing.into_values().flatten() {
            // Terrain and the Camera are Workspace's own in Studio, which never removes them.
            let class = self.dom.get_by_ref(left).map(|i| i.class.as_str()).unwrap_or_default();
            if !(node.class == "Workspace" && matches!(class, "Terrain" | "Camera")) {
                self.dom.destroy(left);
            }
        }
    }

    /// Sets Ref properties: a model file's own refs, then `Rojo_Target_<Property>` attributes, which
    /// name a `Rojo_Id`/`$id`. Rojo keeps those attributes, so they stay too.
    pub fn resolve_refs(mut self) -> WeakDom {
        for (referent, node) in std::mem::take(&mut self.inserted) {
            let mut refs: Vec<(String, Ref)> = Vec::new();
            if let Some(owner) = node.owner.as_deref() {
                for (property, index) in &node.refs {
                    if let Some(target) = self.by_file_index.get(&(owner, *index)) {
                        refs.push((property.clone(), *target));
                    }
                }
            }
            for (property, id) in crate::diff::targets(node) {
                if let Some(Some(target)) = self.by_rojo_id.get(id) {
                    refs.push((property.to_string(), *target));
                }
            }
            if let Some(instance) = self.dom.get_by_ref_mut(referent) {
                for (property, target) in refs {
                    instance.properties.insert(property.as_str().into(), Variant::Ref(target));
                }
            }
        }
        self.dom
    }
}

/// The children of `of`, as they are now.
fn children_of(dom: &WeakDom, of: Ref) -> Vec<Ref> {
    dom.get_by_ref(of).map(|i| i.children().to_vec()).unwrap_or_default()
}

/// Find a service on the DataModel or add it to the generated place.
pub(crate) fn service(dom: &mut WeakDom, class: &str) -> Ref {
    let existing = dom
        .root()
        .children()
        .iter()
        .copied()
        .find(|r| dom.get_by_ref(*r).is_some_and(|instance| instance.class == class));
    existing.unwrap_or_else(|| dom.insert(dom.root_ref(), InstanceBuilder::new(class).with_name(class)))
}

pub(crate) fn write(dom: &WeakDom, roots: &[Ref]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    rbx_binary::to_writer(&mut out, dom, roots).map_err(|e| format!("could not write the model: {e}"))?;
    Ok(out)
}

/// An rbxm of `node` for Studio: its whole subtree, or the instance alone, saved pivots stamped.
/// With its `id`, stamped with ids.
pub(crate) fn model(node: &Node, id: Option<&str>, children: bool) -> Result<Vec<u8>, String> {
    let mut builder = DomBuilder::for_studio(InstanceBuilder::new("DataModel"));
    let root = builder.dom.root_ref();
    let referent = builder.insert(root, node, id, children);
    write(&builder.resolve_refs(), &[referent])
}

/// A model file of `node`'s whole subtree as the file holds it, for rewriting an `.rbxm`, or an
/// `.rbxmx` with `xml`: no ids, and no saved pivots stamped for Studio.
pub(crate) fn model_file(node: &Node, xml: bool) -> Result<Vec<u8>, String> {
    let mut builder = DomBuilder::new(InstanceBuilder::new("DataModel"));
    let root = builder.dom.root_ref();
    let referent = builder.insert(root, node, None, true);
    let dom = builder.resolve_refs();
    if !xml {
        return write(&dom, &[referent]);
    }
    write_xml(&dom, &[referent]).map_err(|e| format!("could not write the model: {e}"))
}

/// An XML model of `refs`, with the properties the reflection database does not know as they are:
/// `snapshot::read_xml` keeps them, and the file must not lose them when it is rewritten.
pub(crate) fn write_xml(dom: &WeakDom, refs: &[Ref]) -> Result<Vec<u8>, String> {
    let options = rbx_xml::EncodeOptions::new().property_behavior(rbx_xml::EncodePropertyBehavior::WriteUnknown);
    let mut out = Vec::new();
    rbx_xml::to_writer(&mut out, dom, refs, options).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The tree in Rojo's sourcemap shape, with file paths relative to `base`: scripts and what holds
/// them, or every instance with `all`. The root is always listed.
pub(crate) fn sourcemap(node: &Node, base: &Path, root: bool, all: bool) -> Option<Value> {
    let children: Vec<Value> = node.children.iter().filter_map(|c| sourcemap(c, base, false, all)).collect();
    if children.is_empty() && !crate::writeback::is_script(&node.class) && !root && !all {
        return None;
    }
    let mut map = serde_json::Map::new();
    map.insert("name".into(), json!(node.name));
    map.insert("className".into(), json!(node.class));
    let paths: Vec<String> = node.paths.iter().map(|p| relative(p, base)).collect();
    if !paths.is_empty() {
        map.insert("filePaths".into(), json!(paths));
    }
    if !children.is_empty() {
        map.insert("children".into(), Value::Array(children));
    }
    Some(Value::Object(map))
}

fn relative(path: &Path, base: &Path) -> String {
    let relative: PathBuf = match path.strip_prefix(base) {
        Ok(rel) => rel.to_path_buf(),
        Err(_) => {
            // A path outside the project folder (a `$path` with `..`): walk up to the common ancestor.
            let common = base.ancestors().find(|a| path.starts_with(a)).unwrap_or(Path::new(""));
            let ups = base.strip_prefix(common).map(|r| r.components().count()).unwrap_or(0);
            let mut out = PathBuf::new();
            (0..ups).for_each(|_| out.push(".."));
            out.push(path.strip_prefix(common).unwrap_or(path));
            out
        }
    };
    relative.to_string_lossy().replace('\\', "/")
}

/// A script Source's hash for telling a Studio's copy apart from the file's: djb2 over its UTF-8
/// bytes, modulo 2^32, which the bridge computes the same way in Luau.
pub fn source_hash(source: &str) -> u32 {
    hash_bytes(source.as_bytes())
}

fn hash_bytes(bytes: &[u8]) -> u32 {
    bytes.iter().fold(5381u32, |hash, &byte| hash.wrapping_mul(33).wrapping_add(u32::from(byte)))
}

/// `{ id, name, className, children }`, with `ignoreUnknownInstances` where it is set, `hash` (see
/// [`source_hash`]) on scripts, `state` with `keys` where the node has file-owned properties,
/// attributes or tags to compare (see [`state`]), and `refs` where its files set references Luau
/// can read: each property with the id of the node it points at, "" for none (a model file's nil
/// ref, or a reference the files leave unresolved). `keys` indexes `keySets` on the root: each set lists the properties
/// compared, "@" for attributes and tags, so nodes of a class alike share one, each key as
/// `[key, hash]` with the hash its class default has, or alone when it has none. `state` holds a
/// hash for each key in that order, a run of keys at their default as one negative number (minus
/// the run's length) and a run at the end left out (see [`runs`]): a model file holds every
/// property, most at their defaults. The bridge (21) compares each key alone, and each reference
/// once it has matched every id.
pub(crate) fn hydrate(node: &Node, id: &str) -> Value {
    let mut sets = KeySets::default();
    let refs = crate::diff::resolved_refs(node, id);
    let mut tree = hydrate_node(node, id, &mut sets, &refs);
    tree["keySets"] = Value::Array(sets.list);
    tree
}

/// Each node's references as a build resolves them (see `diff::resolved_refs`).
type Refs = HashMap<Id, BTreeMap<String, Option<Id>>>;

/// A key set's class and keys.
type SetKey = (String, Vec<String>);

#[derive(Default)]
struct KeySets {
    /// Each set as the hydrate sends it (see [`hydrate`]).
    list: Vec<Value>,
    /// Each set's index and its keys' default hashes, by class and keys.
    index: HashMap<SetKey, (usize, Vec<Option<u32>>)>,
}

impl KeySets {
    /// The index of the set of `keys` for `class`, and each key's default hash.
    fn of(&mut self, class: &str, keys: Vec<String>) -> (usize, &[Option<u32>]) {
        let KeySets { list, index } = self;
        let next = list.len();
        let (at, defaults) = index.entry((class.to_string(), keys)).or_insert_with_key(|(class, keys)| {
            let defaults: Vec<Option<u32>> = keys.iter().map(|key| default_hash(class, key)).collect();
            let set = keys.iter().zip(&defaults).map(|(key, default)| match default {
                Some(hash) => json!([key, hash]),
                None => json!(key),
            });
            list.push(Value::Array(set.collect()));
            (next, defaults)
        });
        (*at, defaults.as_slice())
    }
}

/// The hash [`state`] gives `key` of a `class` instance at its default: "@" with no attributes or
/// tags is 0. None for a property with no default it can write, and for the saved pivot.
fn default_hash(class: &str, key: &str) -> Option<u32> {
    match key {
        "@" => Some(0),
        "WorldPivot" => None,
        _ => crate::writeback::default(class, key).and_then(canonical).map(|v| source_hash(&format!("p{key}={v}"))),
    }
}

/// A state as the hydrate sends it: each hash in order, but a run of keys at their default (see
/// [`default_hash`]) is minus its length, and a run at the end is left out.
fn runs(hashes: &[u32], defaults: &[Option<u32>]) -> Vec<i64> {
    let mut out = Vec::new();
    let mut run = 0i64;
    for (hash, default) in hashes.iter().zip(defaults) {
        if *default == Some(*hash) {
            run += 1;
            continue;
        }
        if run > 0 {
            out.push(-run);
            run = 0;
        }
        out.push(i64::from(*hash));
    }
    out
}

fn hydrate_node(node: &Node, id: &str, sets: &mut KeySets, refs: &Refs) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(id));
    map.insert("name".into(), json!(node.name));
    map.insert("className".into(), json!(node.class));
    if node.ignore_unknown {
        map.insert("ignoreUnknownInstances".into(), json!(true));
    }
    if let Some(Variant::String(source)) = node.props.get("Source") {
        map.insert("hash".into(), json!(source_hash(source)));
    }
    let keys = compared(node);
    if !keys.is_empty() {
        let hashes = state(node, &keys);
        // A legacy token can still read as itself. Keep its exact hash for pairing siblings
        // first, then accept the migrated default on the matched instance.
        let mut also = serde_json::Map::new();
        for key in ["FormFactor", "BorderStrokePosition", "StrokeSizingMode"] {
            if node.legacy_default(key)
                && let Some(hash) = default_hash(&node.class, key)
            {
                also.insert(key.to_string(), json!(hash));
            }
        }
        for (key, value) in node.scaled_unwrapped() {
            also.insert((*key).into(), json!(source_hash(&format!("p{key}={value}"))));
        }
        if !also.is_empty() {
            map.insert("also".into(), Value::Object(also));
        }
        let (index, defaults) = sets.of(&node.class, keys);
        map.insert("state".into(), json!(runs(&hashes, defaults)));
        map.insert("keys".into(), json!(index));
    }
    let readable_refs: serde_json::Map<String, Value> = refs
        .get(id)
        .into_iter()
        .flatten()
        // One the database does not know (a newer Studio's) goes too, for the bridge to read: it
        // takes a Rojo_Target_ attribute with no reference here for one the files cleared.
        .filter(|(property, _)| readable(&node.class, property, true))
        .map(|(property, target)| (property.clone(), json!(target.as_deref().unwrap_or(""))))
        .collect();
    if !readable_refs.is_empty() {
        map.insert("refs".into(), Value::Object(readable_refs));
    }
    let ids = child_ids(id, &node.children);
    let children = node.children.iter().zip(&ids).map(|(c, id)| hydrate_node(c, id, sets, refs)).collect();
    map.insert("children".into(), Value::Array(children));
    Value::Object(map)
}

/// Properties the state never holds: the name, and what travels or is compared apart.
const UNCOMPARED: [&str; 4] = ["Source", "Attributes", "Tags", "MaterialColors"];

/// Rojo's reference attributes: `Rojo_Id` names an instance, `Rojo_Target_<Property>` points a
/// reference at one. They stand for references, which writeback keeps in the files as they are
/// (the Studio that made an edit never gets the ones writeback adds), so a hydrate leaves them out.
pub(crate) fn is_reference_attribute(name: &str) -> bool {
    name == "Rojo_Id" || name.starts_with("Rojo_Target_")
}

/// Properties a model file (.rbxm, .rbxmx) holds that a hydrate leaves out, since Studio sets them
/// on its own and they read apart from the file with no edit made: a part's velocities (physics
/// state), its collision group's number (the place's groups decide it), a sound's position (it
/// moves while the sound plays) and a scrolling frame's (Studio keeps it inside the canvas). The
/// ids writeback never writes are left out too (`writeback::IGNORED`), and every property of a
/// PackageLink, which Studio rewrites when it updates the package.
const STUDIO_SET: [&str; 5] = ["Velocity", "RotVelocity", "CollisionGroupId", "TimePosition", "CanvasPosition"];

/// What a hydrate compares of a node, sorted, as `hydrate`'s key sets list it: the properties its
/// files set that Luau can read and [`canonical`] writes (of a model file, which holds every
/// property, those place files save, but [`STUDIO_SET`]), a Model's saved pivot as "WorldPivot"
/// (see [`pivot`]), then "@" for its attributes and tags. A shared instance's (see `Node::shared`)
/// count only where the files set them.
pub(crate) fn compared(node: &Node) -> Vec<String> {
    let model = node.is_model_file();
    let class = node.class.as_str();
    let studio_set =
        |key: &str| STUDIO_SET.contains(&key) || crate::writeback::IGNORED.contains(&key) || class == "PackageLink";
    let mut keys: Vec<String> = node
        .props
        .iter()
        .filter(|(key, value)| {
            let key = key.as_str();
            !UNCOMPARED.contains(&key)
                && readable(class, key, false)
                && (!model || (crate::value::saved(class, key) && !studio_set(key)))
                && canonical(value).is_some()
        })
        .map(|(key, _)| key.clone())
        .collect();
    if pivot(node).is_some() {
        keys.push("WorldPivot".into());
        keys.sort();
    }
    if node.sets_attributes() || !node.shared() {
        keys.push("@".into());
    }
    keys
}

/// A Model's saved pivot (`WorldPivotData`, which Luau cannot read), as Studio's `WorldPivot` reads
/// it: only without a PrimaryPart, whose CFrame sets the pivot instead.
fn pivot(node: &Node) -> Option<CFrame> {
    let Some(Variant::OptionalCFrame(Some(pivot))) = node.props.get("WorldPivotData") else { return None };
    let target = match node.props.get("Attributes") {
        Some(Variant::Attributes(attributes)) => attributes.get("Rojo_Target_PrimaryPart").is_some(),
        _ => false,
    };
    let primary = node.refs.contains_key("PrimaryPart") || target;
    (!primary).then_some(*pivot)
}

/// Whether Luau can read `class.property`, looked up through its superclasses; `unknown` when the
/// reflection database does not know it.
pub(crate) fn readable(class: &str, property: &str, unknown: bool) -> bool {
    let found = crate::value::descriptor(class, property);
    found.map_or(unknown, |(_, prop)| matches!(prop.scriptability, Scriptability::ReadWrite | Scriptability::Read))
}

/// A node's file-owned state for the hydrate to compare: a hash per key of `keys`, so the bridge
/// compares only what Studio can read. A property's is the [`source_hash`] of "p<name>=<value>";
/// "@"'s is 0 with no attributes or tags, else the [`source_hash`] of its entries sorted (by
/// bytes, as Luau sorts strings) and joined by "\n": one "a<name>=<value>" per attribute but
/// markers and reference attributes ("?" for a type [`canonical`] skips) and one "t<tag>" per tag.
/// A sum of their hashes would let swapped values of the same width cancel out. The bridge (21)
/// hashes the instance in Studio the same way.
pub(crate) fn state(node: &Node, keys: &[String]) -> Vec<u32> {
    let mut hashes = Vec::with_capacity(keys.len());
    for key in keys {
        if key != "@" {
            let value = written(node, key).unwrap_or_else(|| "!".into());
            hashes.push(source_hash(&format!("p{key}={value}")));
            continue;
        }
        let mut entries: Vec<Vec<u8>> = Vec::new();
        if let Some(Variant::Attributes(attributes)) = node.props.get("Attributes") {
            let compared = |name: &str| !crate::writeback::is_marker(name) && !is_reference_attribute(name);
            for (name, value) in attributes.iter().filter(|(name, _)| compared(name)) {
                // rbx-dom reads string attributes back as BinaryString. Luau hashes the
                // original bytes, including embedded NULs and non-UTF-8 data.
                let mut entry = format!("a{name}=").into_bytes();
                if let Variant::BinaryString(bytes) = value {
                    let bytes: &[u8] = bytes.as_ref();
                    entry.extend_from_slice(format!("s{}:", bytes.len()).as_bytes());
                    entry.extend_from_slice(bytes);
                } else {
                    entry.extend_from_slice(canonical(value).as_deref().unwrap_or("?").as_bytes());
                }
                entries.push(entry);
            }
        }
        if let Some(Variant::Tags(tags)) = node.props.get("Tags") {
            let unique: std::collections::BTreeSet<&str> = tags.iter().collect();
            entries.extend(unique.into_iter().map(|tag| format!("t{tag}").into_bytes()));
        }
        entries.sort();
        hashes.push(if entries.is_empty() { 0 } else { hash_bytes(&entries.join(&b'\n')) });
    }
    hashes
}

/// The files' value of `key` of a node as [`state`] writes it: "WorldPivot" its saved pivot (see
/// [`pivot`]), a float color the build stores as bytes as rbx-dom turns it into them. None where
/// the files do not set it, or for a type [`canonical`] skips.
fn written(node: &Node, key: &str) -> Option<String> {
    match (key, pivot(node), node.props.get(key)) {
        ("WorldPivot", Some(pivot), _) => canonical(&Variant::CFrame(pivot)),
        (_, _, Some(Variant::Color3(c))) if stores_bytes(&node.class, key) => Some(bytes(Color3uint8::from(*c))),
        (_, _, value) => value.and_then(canonical),
    }
}

/// Whether Studio keeps `class.key` as a byte color (a part's `Color`), not a float one.
fn stores_bytes(class: &str, key: &str) -> bool {
    matches!(crate::value::property_type(class, key), Some(DataType::Value(VariantType::Color3uint8)))
}

/// A number as the state writes it: thousandths, rounded half up; "?" when not finite. Both sides
/// compute it in doubles from the same stored value, so they agree.
fn quantized(x: f64) -> String {
    match x.is_finite() {
        true => format!("{:.0}", (x * 1000.0 + 0.5).floor()),
        false => "?".into(),
    }
}

/// A color as the state writes it: "c<r>,<g>,<b>" in bytes, as a place file stores a part's Color,
/// so a float color in the files and the bytes Studio keeps of it agree.
fn bytes(color: Color3uint8) -> String {
    format!("c{},{},{}", color.r, color.g, color.b)
}

/// A float color in bytes the way the bridge works them out from what Luau reads (Sync.luau's
/// `bytes`): in doubles, clamped, rounded half up, 0 for NaN. rbx-dom rounds in single precision,
/// which can land on the other byte for a channel right between two.
fn float_bytes(color: Color3) -> Color3uint8 {
    let byte = |x: f32| match x.is_nan() {
        true => 0,
        false => (f64::from(x).clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
    };
    Color3uint8::new(byte(color.r), byte(color.g), byte(color.b))
}

/// A value as the state writes it, the way the bridge writes the same value read in Studio
/// (Sync.luau's `canonical`). None for a type it does not compare.
fn canonical(value: &Variant) -> Option<String> {
    let n = |xs: &[f64]| xs.iter().map(|x| quantized(*x)).collect::<Vec<_>>().join(",");
    Some(match value {
        Variant::Bool(b) => String::from(if *b { "t" } else { "f" }),
        Variant::Int32(x) => format!("n{}", quantized(f64::from(*x))),
        Variant::Int64(x) => format!("n{}", quantized(*x as f64)),
        Variant::Float32(x) => format!("n{}", quantized(f64::from(*x))),
        Variant::Float64(x) => format!("n{}", quantized(*x)),
        Variant::String(s) => format!("s{}:{s}", s.len()),
        Variant::ContentId(c) => format!("s{}:{}", c.as_str().len(), c.as_str()),
        // As the URI's text, "" for none, as the bridge writes a Content; an object it cannot write.
        Variant::Content(c) => match c.value() {
            ContentType::None => "s0:".into(),
            ContentType::Uri(uri) => format!("s{}:{uri}", uri.len()),
            _ => return None,
        },
        Variant::Enum(e) => format!("e{}", e.to_u32() as i32),
        Variant::EnumItem(e) => format!("e{}", e.value as i32),
        Variant::BrickColor(b) => format!("b{}", *b as u16),
        Variant::Vector2(v) => format!("v{}", n(&[v.x.into(), v.y.into()])),
        Variant::Vector2int16(v) => format!("v{}", n(&[v.x.into(), v.y.into()])),
        Variant::Vector3(v) => format!("v{}", n(&[v.x.into(), v.y.into(), v.z.into()])),
        Variant::Vector3int16(v) => format!("v{}", n(&[v.x.into(), v.y.into(), v.z.into()])),
        Variant::Color3(c) => bytes(float_bytes(*c)),
        Variant::Color3uint8(c) => bytes(*c),
        Variant::UDim(u) => format!("u{}", n(&[u.scale.into(), u.offset.into()])),
        Variant::UDim2(u) => {
            format!("u{}", n(&[u.x.scale.into(), u.x.offset.into(), u.y.scale.into(), u.y.offset.into()]))
        }
        Variant::Rect(r) => format!("r{}", n(&[r.min.x.into(), r.min.y.into(), r.max.x.into(), r.max.y.into()])),
        Variant::NumberRange(r) => format!("r{}", n(&[r.min.into(), r.max.into()])),
        Variant::CFrame(c) => {
            let (p, o) = (c.position, c.orientation);
            let mut xs: Vec<f64> = vec![p.x.into(), p.y.into(), p.z.into()];
            for row in [o.x, o.y, o.z] {
                xs.extend([f64::from(row.x), f64::from(row.y), f64::from(row.z)]);
            }
            format!("f{}", n(&xs))
        }
        Variant::NumberSequence(s) => {
            let points: Vec<String> =
                s.keypoints.iter().map(|k| n(&[k.time.into(), k.value.into(), k.envelope.into()])).collect();
            format!("q{}", points.join("/"))
        }
        Variant::ColorSequence(s) => {
            let point = |time: f32, color: Color3| format!("{}{}", quantized(time.into()), bytes(float_bytes(color)));
            let points: Vec<String> = s.keypoints.iter().map(|k| point(k.time, k.color)).collect();
            format!("k{}", points.join("/"))
        }
        Variant::Font(font) => {
            let style = u8::from(font.style == FontStyle::Italic);
            format!("F{}:{}{},{style}", font.family.len(), font.family, font.weight.as_u16())
        }
        _ => return None,
    })
}

/// A synced instance as its Studio has it while a lane closes, for checking that the files hold an
/// edit it made there (see [`crate::Tree::holds`]). Read from what its bridge reports, untrusted.
#[derive(Debug, Default, Clone)]
pub struct StudioState {
    pub name: Option<String>,
    /// Its parent's id; None where that is not synced, or it was removed.
    pub parent: Option<Id>,
    /// Studio no longer has it in the place.
    pub removed: bool,
    /// Its Source's [`source_hash`], for a script.
    pub source: Option<u32>,
    /// The hash of each property Studio could read and of its attributes and tags ("@"), the way a
    /// hydrate hashes them (see [`state`]). Empty when its bridge did not hash it.
    pub hashes: HashMap<String, u32>,
}

/// Render numeric readings in the bridge's canonical format. Never echo arbitrary text,
/// script content, URIs or attributes from either side into a status response.
fn reading(value: &str) -> Option<String> {
    if value.len() > 120 || !value.is_ascii() {
        return None;
    }
    if matches!(value, "t" | "f") {
        return Some((value == "t").to_string());
    }
    let (kind, body) = value.split_at_checked(1)?;
    match kind {
        "e" | "b" => Some(body.parse::<i32>().ok()?.to_string()),
        "c" => {
            let channels = body.split(',').map(str::parse::<u8>).collect::<Result<Vec<_>, _>>().ok()?;
            let [r, g, b] = channels.as_slice() else { return None };
            Some(format!("RGB({r}, {g}, {b})"))
        }
        "n" | "v" | "u" | "r" | "f" | "q" => {
            let mut points = Vec::new();
            for point in body.split('/') {
                let mut numbers = Vec::new();
                for n in point.split(',') {
                    numbers.push((n.parse::<f64>().ok()? / 1000.0).to_string());
                }
                points.push(numbers.join(", "));
            }
            Some(points.join(" / "))
        }
        _ => None,
    }
}

impl crate::Tree {
    /// One reason a Studio found this instance different on initial sync. The bridge
    /// supplies a property name and, for numeric values, its reading of the property.
    pub fn difference(&self, id: &str, key: &str, studio: Option<&str>) -> Option<String> {
        let node = self.node(id)?;
        if key == "@" {
            return Some("Attributes or tags".into());
        }
        if key.is_empty() || key.len() > 96 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        if key != "Source"
            && let Some(studio) = studio.and_then(reading)
            && let Some(file) = written(node, key).as_deref().and_then(reading)
        {
            return Some(format!("{key} (file {file}, Studio {studio})"));
        }
        Some(key.into())
    }

    /// Whether the files hold what `studio` has of the node `id` for the edit `key`, as the bridge
    /// keys an unwritten edit: a property by name, attributes as "@" and tags as "#" and the name,
    /// "Name", "Source" and "Parent". A property counts by what the files keep it in (`Position`
    /// in `CFrame`, see `value::saved_as`); one a shared node does not set, the files do not hold,
    /// and of any other node the files hold its default. Attributes and tags count as one set. A
    /// removal counts once the files removed it too. References, and anything Studio could not hash,
    /// never count. Closing a lane counts an edit as written only by this.
    pub fn holds(&self, id: &str, key: &str, studio: &StudioState) -> bool {
        let node = self.node(id);
        if key == "Parent" {
            let parent = studio.parent.as_deref();
            return match node {
                None => studio.removed,
                Some(_) => !studio.removed && parent.is_some() && parent == self.parent_id(id),
            };
        }
        let Some(node) = node.filter(|_| !studio.removed) else { return false };
        let hash_of = |key: &str, value: Option<String>| value.map(|value| source_hash(&format!("p{key}={value}")));
        match key {
            "Name" => studio.name.as_deref() == Some(node.name.as_str()),
            "Source" => match node.props.get("Source") {
                Some(Variant::String(source)) => studio.source == Some(source_hash(source)),
                _ => false,
            },
            _ if key.starts_with('@') || key.starts_with('#') => {
                let owned = node.sets_attributes() || !node.shared();
                owned && studio.hashes.get("@") == state(node, &["@".to_string()]).first()
            }
            _ => {
                let Some((saved, same)) = crate::value::saved_as(&node.class, key) else { return false };
                let files = |saved: &str| {
                    let set = node.props.contains_key(saved) || (saved == "WorldPivot" && pivot(node).is_some());
                    match set {
                        true => written(node, saved),
                        false if node.shared() => None,
                        false => crate::writeback::default(&node.class, saved).and_then(canonical),
                    }
                };
                saved.iter().all(|saved| match studio.hashes.get(saved.as_str()) {
                    Some(hash) => {
                        hash_of(saved, files(saved)) == Some(*hash)
                            || (node.legacy_default(saved) && default_hash(&node.class, saved) == Some(*hash))
                    }
                    // Kept under a name Luau cannot read (Health_XML): the same value as Studio's own.
                    None => same && studio.hashes.get(key).is_some_and(|h| hash_of(key, files(saved)) == Some(*h)),
                })
            }
        }
    }

    /// The update that gives a Studio instance the files' version of the node `id`, as a patch's
    /// `updated` entry: its properties, attributes, tags and source, of a shared instance only what
    /// the files set (see `Node::shared`). Use files sends it where a hydrate found Studio and the
    /// files apart. A shared instance the files set nothing of still gets one, holding only its id,
    /// so the bridge clears the references the files no longer name. None for an unknown id.
    pub fn file_update(&self, id: &str) -> Option<Value> {
        let node = self.node(id)?;
        // Diffed against a bare copy with the same children, so only the node itself travels.
        let mut bare = Node::new(&node.name, &node.class);
        bare.children = node.children.clone();
        if node.sets_attributes() || !node.shared() {
            // Never the files' own value, so the whole set of attributes and tags travels and
            // Studio's others go.
            bare.props.insert("Tags".into(), Variant::Bool(false));
        }
        let mut patch = crate::Patch::default();
        crate::diff::diff(&bare, node, id, &mut patch, &mut Vec::new());
        Some(patch.to_json()["updated"].get(0).cloned().unwrap_or_else(|| json!({ "id": id })))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rbx_dom_weak::types::{
        Axes, BrickColor, ColorSequence, ColorSequenceKeypoint, Content, ContentId, Enum, Faces, Font, FontWeight,
        NumberRange, NumberSequence, NumberSequenceKeypoint, PhysicalProperties, Rect, Tags, UDim, UDim2, Vector2,
        Vector3int16,
    };

    use super::*;

    #[test]
    fn values_are_written_the_way_the_bridge_writes_them() {
        // Sync.luau's `canonical` mirrors these, and lists the same values as Luau reads them, in
        // this order: a change here needs the same change there.
        let v3 = |x: f32, y: f32, z: f32| Vector3::new(x, y, z);
        let rows = Matrix3::new(v3(0.0, 0.0, 1.0), v3(0.0, 1.0, 0.0), v3(-1.0, 0.0, 0.0));
        let turned = CFrame::new(v3(1.0, 2.0, 3.0), rows);
        let font = Font::new("rbxasset://fonts/families/GothamSSm.json", FontWeight::Bold, FontStyle::Italic);
        let point = NumberSequenceKeypoint::new;
        let numbers = NumberSequence { keypoints: vec![point(0.0, 1.0, 0.0), point(1.0, 0.0, 0.5)] };
        let (key, white, black) = (ColorSequenceKeypoint::new, Color3::new(1.0, 1.0, 1.0), Color3::new(0.0, 0.0, 0.0));
        let colors = ColorSequence { keypoints: vec![key(0.0, white), key(1.0, black)] };
        // A channel right between two bytes, which rbx-dom rounds in single precision to 129.
        let between = Color3::new(f32::from_bits(0x3F01_0101), 0.0, 0.0);
        let size = UDim2::new(UDim::new(0.5, 10), UDim::new(0.0, -4));
        let rect = Rect::new(Vector2::new(0.0, 0.0), Vector2::new(1.0, 2.0));
        let cases = [
            (Variant::Bool(true), Some("t")),
            (Variant::Int32(-3), Some("n-3000")),
            (Variant::Int64(5), Some("n5000")),
            (Variant::Float32(0.3), Some("n300")),
            (Variant::Float64(f64::NAN), Some("n?")),
            (Variant::String("hé".into()), Some("s3:hé")),
            (Variant::ContentId(ContentId::from("rbxassetid://1")), Some("s14:rbxassetid://1")),
            (Variant::Content(Content::from_uri("rbxassetid://1")), Some("s14:rbxassetid://1")),
            (Variant::Content(Content::none()), Some("s0:")),
            (Variant::Enum(Enum::from_u32(2)), Some("e2")),
            (Variant::BrickColor(BrickColor::from_number(194).unwrap()), Some("b194")),
            (Variant::Vector2(Vector2::new(1.5, -2.0)), Some("v1500,-2000")),
            (Variant::Vector3(v3(1.0, 2.5, -0.0004)), Some("v1000,2500,0")),
            (Variant::Vector3int16(Vector3int16::new(1, -2, 3)), Some("v1000,-2000,3000")),
            (Variant::Color3(Color3::new(0.5, 0.0, 1.0)), Some("c128,0,255")),
            (Variant::Color3(between), Some("c128,0,0")),
            (Variant::Color3uint8(Color3uint8::new(10, 20, 30)), Some("c10,20,30")),
            (Variant::UDim(UDim::new(0.5, 10)), Some("u500,10000")),
            (Variant::UDim2(size), Some("u500,10000,0,-4000")),
            (Variant::Rect(rect), Some("r0,0,1000,2000")),
            (Variant::NumberRange(NumberRange::new(1.0, 2.0)), Some("r1000,2000")),
            (Variant::CFrame(turned), Some("f1000,2000,3000,0,0,1000,0,1000,0,-1000,0,0")),
            (Variant::NumberSequence(numbers), Some("q0,1000,0/1000,0,500")),
            (Variant::ColorSequence(colors), Some("k0c255,255,255/1000c0,0,0")),
            (Variant::Font(font), Some("F40:rbxasset://fonts/families/GothamSSm.json700,1")),
            // Not compared: Luau writes them "?".
            (Variant::Ref(Ref::none()), None),
            (Variant::PhysicalProperties(PhysicalProperties::Default), None),
            (Variant::Faces(Faces::TOP), None),
            (Variant::Axes(Axes::X), None),
            (Variant::OptionalCFrame(Some(turned)), None),
        ];
        for (value, written) in cases {
            assert_eq!(canonical(&value).as_deref(), written, "{value:?}");
        }
    }

    #[test]
    fn a_state_tells_apart_values_swapped_between_keys() {
        // A Frame's Position and Size offsets swapped: the sums of their hashes match, which the
        // bridge compared before 21, but each key's hash differs.
        let frame = |position: (i32, i32), size: (i32, i32)| {
            let udim2 = |(x, y): (i32, i32)| Variant::UDim2(UDim2::new(UDim::new(0.0, x), UDim::new(0.0, y)));
            let mut frame = Node::new("Panel", "Frame");
            frame.props.insert("Position".into(), udim2(position));
            frame.props.insert("Size".into(), udim2(size));
            frame
        };
        let (before, after) = (frame((100, 200), (200, 100)), frame((200, 100), (100, 200)));
        let keys = compared(&before);
        assert_eq!(keys, ["Position", "Size", "@"]);
        let (was, now) = (state(&before, &keys), state(&after, &keys));
        let sum = |hashes: &[u32]| hashes.iter().fold(0u32, |sum, hash| sum.wrapping_add(*hash));
        assert_eq!(sum(&was), sum(&now));
        assert!(was[0] != now[0] && was[1] != now[1]);

        // Attributes and tags hash as one key, so values swapped between two attributes count too.
        let mut door = Node::new("Door", "Part");
        door.attributes_mut().insert("A".into(), Variant::Float64(100.0));
        door.attributes_mut().insert("B".into(), Variant::Float64(200.0));
        let keys = compared(&door);
        let was = state(&door, &keys);
        door.attributes_mut().insert("A".into(), Variant::Float64(200.0));
        door.attributes_mut().insert("B".into(), Variant::Float64(100.0));
        assert_ne!(state(&door, &keys), was);
    }

    #[test]
    fn a_hydrate_names_where_the_files_point_each_reference() {
        let named = |name: &str, class: &str, attribute: &str, value: &str| {
            let mut node = Node::new(name, class);
            node.attributes_mut().insert(attribute.into(), Variant::String(value.into()));
            node
        };
        let door = named("Door", "Part", "Rojo_Id", "door");
        let gate = named("Gate", "Part", "Rojo_Id", "gate");
        let lost = named("Lost", "ObjectValue", "Rojo_Target_Value", "nowhere");
        // A model file's own reference, by index in the file.
        let mut cart = Node::new("Cart", "Model");
        (cart.owner, cart.file_index) = (Some(PathBuf::from("src/Cart.rbxm")), Some(0));
        cart.refs.insert("PrimaryPart".into(), 1);
        let mut seat = Node::new("Seat", "Part");
        (seat.owner, seat.file_index) = (cart.owner.clone(), Some(1));
        cart.children.push(Arc::new(seat));
        // A model file holds every reference, so one it leaves nil is the files' too.
        let mut wagon = Node::new("Wagon", "Model");
        (wagon.owner, wagon.file_index) = (Some(PathBuf::from("src/Wagon.rbxm")), Some(0));
        wagon.props.insert("PrimaryPart".into(), Variant::Ref(Ref::none()));
        let tree = |link: &Node| {
            let mut workspace = Node::new("Workspace", "Workspace");
            let children = [&door, &gate, link, &lost, &cart, &wagon];
            workspace.children = children.into_iter().map(|n| Arc::new(n.clone())).collect();
            let mut root = Node::new("Game", "DataModel");
            root.children.push(Arc::new(workspace));
            root
        };
        let build = |link: &Node| hydrate(&tree(link), crate::diff::ROOT_ID)["children"][0]["children"].clone();

        let link = named("Link", "ObjectValue", "Rojo_Target_Value", "door");
        let nodes = build(&link);
        assert_eq!(nodes[2]["refs"], json!({ "Value": nodes[0]["id"] }));
        assert_eq!(nodes[3]["refs"], json!({ "Value": "" }), "one the files leave unresolved points at nothing");
        assert_eq!(nodes[4]["refs"], json!({ "PrimaryPart": nodes[4]["children"][0]["id"] }));
        assert_eq!(nodes[5]["refs"], json!({ "PrimaryPart": "" }), "cleared in the file, so Studio's must be too");
        assert!(nodes[0].get("refs").is_none());
        // Use files clears it in Studio.
        let wagon = nodes[5]["id"].as_str().unwrap().to_string();
        let set = crate::diff::use_files_refs(&tree(&link), std::slice::from_ref(&wagon), &[]);
        assert_eq!(set, [crate::SetRef { id: wagon, property: "PrimaryPart".into(), target: None }]);
        // Only the file changed where it points: the hydrate says so, and the bridge finds Studio apart.
        let nodes = build(&named("Link", "ObjectValue", "Rojo_Target_Value", "gate"));
        assert_eq!(nodes[2]["refs"], json!({ "Value": nodes[1]["id"] }));
    }

    #[test]
    fn binary_string_attributes_match_luau_bytes_and_detect_real_changes() {
        let mut label = Node::new("Title", "TextLabel");
        let keys = ["@".to_string()];
        let mut hash = |bytes: &[u8]| {
            label.attributes_mut().insert("Label".into(), Variant::BinaryString(bytes.to_vec().into()));
            state(&label, &keys)[0]
        };
        assert_eq!(hash("hé".as_bytes()), source_hash("aLabel=s3:hé"));
        assert_eq!(hash(b"\0\xff"), hash_bytes(b"aLabel=s2:\0\xff"));
        assert_ne!(hash(b"Lobby"), hash(b"Store"));
    }

    #[test]
    fn text_scaled_without_wrapping_counts_however_studio_reads_it() {
        let also = |scaled: bool, wrapped: Option<bool>| {
            let mut label = Node::new("Mode", "TextLabel");
            label.props.insert("TextScaled".into(), Variant::Bool(scaled));
            if let Some(wrapped) = wrapped {
                label.props.insert("TextWrapped".into(), Variant::Bool(wrapped));
            }
            hydrate(&label, "label").get("also").cloned()
        };
        let (off, on) = (source_hash("pTextScaled=f"), source_hash("pTextWrapped=t"));
        assert_eq!(also(true, Some(false)), Some(json!({ "TextScaled": off, "TextWrapped": on })));
        assert_eq!(also(true, None), Some(json!({ "TextWrapped": on })));
        // States Studio can hold compare as they are.
        assert_eq!((also(true, Some(true)), also(false, Some(false))), (None, None));

        // A file that only sets TextScaled says so in what Hangar builds, beside a label that sets
        // TextWrapped, whose class default would turn it off.
        let mut scaled = Node::new("Mode", "TextLabel");
        scaled.props.insert("TextScaled".into(), Variant::Bool(true));
        let mut builder = DomBuilder::new(InstanceBuilder::new("Folder"));
        let referent = builder.insert(builder.dom.root_ref(), &scaled, None, true);
        let built = builder.dom.get_by_ref(referent).unwrap();
        assert_eq!(built.properties.get(&"TextWrapped".into()), Some(&Variant::Bool(true)));
    }

    #[test]
    fn a_state_covers_the_files_properties_attributes_and_tags_but_markers() {
        let mut part = Node::new("Door", "Part");
        part.props.insert("Anchored".into(), Variant::Bool(true));
        part.props.insert("Size".into(), Variant::Vector3(Vector3::new(4.0, 1.0, 2.0)));
        part.props.insert("Tags".into(), Variant::Tags(Tags::from(vec!["Door".to_string()])));
        part.attributes_mut().insert("Locked".into(), Variant::Bool(true));
        let keys = compared(&part);
        assert_eq!(keys, ["Anchored", "Size", "@"]);
        let before = state(&part, &keys);
        let attributes = source_hash("aLocked=t\ntDoor");
        assert_eq!(before, [source_hash("pAnchored=t"), source_hash("pSize=v4000,1000,2000"), attributes]);
        // Markers and reference attributes are never compared; anything else changes the state.
        part.attributes_mut().insert("__MCPTopologyMode".into(), Variant::Bool(true));
        part.attributes_mut().insert("Rojo_Id".into(), Variant::String("door".into()));
        assert_eq!(state(&part, &keys), before);
        part.attributes_mut().insert("Locked".into(), Variant::Bool(false));
        assert_ne!(state(&part, &keys), before);

        // A model file holds every property: those place files save count, but what Studio sets
        // on its own and what they never save. A Model's saved pivot reads as WorldPivot, unless a
        // PrimaryPart sets it.
        part.props.insert("CollisionGroupId".into(), Variant::Int32(3));
        part.props.insert("Velocity".into(), Variant::Vector3(Vector3::new(0.0, -2.0, 0.0)));
        part.props.insert("Position".into(), Variant::Vector3(Vector3::new(0.0, 5.0, 0.0)));
        part.owner = Some(PathBuf::from("src/Door.rbxm"));
        assert_eq!(compared(&part), ["Anchored", "Size", "@"]);
        let mut label = Node::new("Title", "TextLabel");
        label.owner = part.owner.clone();
        label.props.insert("Text".into(), Variant::String("Shop".into()));
        label.props.insert("Visible".into(), Variant::Bool(false));
        label.props.insert("LayoutOrder".into(), Variant::Int32(2));
        assert_eq!(compared(&label), ["LayoutOrder", "Text", "Visible", "@"]);
        let mut facade = Node::new("Facade", "Model");
        facade.owner = part.owner.clone();
        let at = CFrame::new(Vector3::new(0.0, -180.0, 1.5), Matrix3::identity());
        facade.props.insert("WorldPivotData".into(), Variant::OptionalCFrame(Some(at)));
        let keys = compared(&facade);
        assert_eq!(keys, ["WorldPivot", "@"]);
        assert_eq!(state(&facade, &keys)[0], source_hash("pWorldPivot=f0,-180000,1500,1000,0,0,0,1000,0,0,0,1000"));
        facade.refs.insert("PrimaryPart".into(), 1);
        assert_eq!(compared(&facade), ["@"]);
        // A service's attributes count where the files set them, as any shared instance's: a
        // container with $ignoreUnknownInstances keeps its own after a hydrate.
        let mut lighting = Node::new("Lighting", "Lighting");
        lighting.props.insert("ClockTime".into(), Variant::Float32(14.0));
        assert_eq!(compared(&lighting), ["ClockTime"]);
        let mut hud = Node::new("Hud", "ScreenGui");
        hud.ignore_unknown = true;
        hud.props.insert("ResetOnSpawn".into(), Variant::Bool(false));
        assert_eq!(compared(&hud), ["ResetOnSpawn"]);
        hud.props.insert("Tags".into(), Variant::Tags(Tags::from(vec!["Hud".to_string()])));
        assert_eq!(compared(&hud), ["ResetOnSpawn", "@"]);
    }

    #[test]
    fn what_studio_loads_carries_saved_pivots_and_builds_do_not() {
        let pivot = CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity());
        let offset = CFrame::new(Vector3::new(0.0, 2.0, 0.0), Matrix3::identity());
        let mut part = Node::new("Panel", "Part");
        part.props.insert("PivotOffset".into(), Variant::CFrame(offset));
        let mut plain = Node::new("Trim", "Part");
        plain.props.insert("PivotOffset".into(), Variant::CFrame(pivot));
        let mut facade = Node::new("Facade", "Model");
        facade.props.insert("WorldPivotData".into(), Variant::OptionalCFrame(Some(pivot)));
        facade.children = [Arc::new(part), Arc::new(plain)].into_iter().collect();
        let stamped = |dom: &WeakDom, referent: Ref| {
            let attributes = dom.get_by_ref(referent)?.properties.get(&"Attributes".into())?;
            match attributes {
                Variant::Attributes(attributes) => attributes.get(PIVOT_ATTRIBUTE).cloned(),
                _ => None,
            }
        };

        let dom = read_binary(&model(&facade, None, true).unwrap()).unwrap();
        let root = dom.root().children()[0];
        let [panel, trim] = dom.get_by_ref(root).unwrap().children() else { panic!("two parts") };
        // The pivot stays a property too; the attribute is what the bridge sets it from.
        let properties = &dom.get_by_ref(root).unwrap().properties;
        assert_eq!(properties.get(&"WorldPivotData".into()), Some(&Variant::OptionalCFrame(Some(pivot))));
        // Without it, Studio would not apply the pivot.
        assert_eq!(properties.get(&"NeedsPivotMigration".into()), Some(&Variant::Bool(false)));
        assert_eq!(stamped(&dom, root), Some(Variant::CFrame(pivot)));
        assert_eq!(stamped(&dom, *panel), Some(Variant::CFrame(offset)));
        assert_eq!(stamped(&dom, *trim), None, "an identity offset is no saved pivot");

        // A build is what Rojo writes: no markers.
        let mut builder = DomBuilder::new(InstanceBuilder::new("DataModel"));
        let root = builder.dom.root_ref();
        let built = builder.insert(root, &facade, None, true);
        let dom = builder.resolve_refs();
        assert_eq!(stamped(&dom, built), None);
        let properties = &dom.get_by_ref(built).unwrap().properties;
        assert_eq!(properties.get(&"NeedsPivotMigration".into()), Some(&Variant::Bool(false)));
    }

    #[test]
    fn counts_a_binary_file_cannot_hold_are_refused_before_reading() {
        let mut folder = Node::new("Folder", "Folder");
        folder.children.push(Arc::new(Node::new("Part", "Part")));
        let good = model(&folder, None, true).unwrap();
        assert!(counts_fit(&good));
        let with = |at: usize, value: u32| {
            let mut bytes = good.clone();
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            bytes
        };
        // The header's type and instance counts, which rbx_binary allocates for before reading on.
        for at in [16, 20] {
            assert_eq!(read_binary(&with(at, 0x7fff_ffff)).err().as_deref(), Some("it is damaged or incomplete"));
        }
        // The first chunk's stored size past the end, and its size past what it can decompress to.
        assert!(!counts_fit(&with(32 + 4, 0x7fff_ffff)));
        assert!(!counts_fit(&with(32 + 8, u32::MAX)));
        assert!(counts_fit(b"<roblox version=\"4\"></roblox>"), "not binary: rbx_binary says what is wrong");
    }

    #[test]
    fn nodes_alike_share_a_key_set_and_send_keys_at_their_default_as_runs() {
        let mut storage = Node::new("ReplicatedStorage", "ReplicatedStorage");
        for (name, anchored) in [("A", true), ("B", false)] {
            let mut part = Node::new(name, "Part");
            part.props.insert("Anchored".into(), Variant::Bool(anchored));
            storage.children.push(Arc::new(part));
        }
        let mut sized = Node::new("C", "Part");
        sized.props.insert("Anchored".into(), Variant::Bool(false));
        sized.props.insert("Size".into(), Variant::Vector3(Vector3::new(1.0, 1.0, 1.0)));
        storage.children.push(Arc::new(sized));
        let mut root = Node::new("Game", "DataModel");
        root.children.push(Arc::new(storage));
        let tree = hydrate(&root, "0");
        let service = &tree["children"][0];
        assert!(service.get("state").is_none(), "a service whose files set no attributes compares nothing");
        let parts = service["children"].as_array().unwrap();
        assert_eq!(parts[0]["keys"], parts[1]["keys"]);
        let set = parts[0]["keys"].as_u64().unwrap() as usize;
        let unanchored = source_hash("pAnchored=f");
        assert_eq!(tree["keySets"][set], json!([["Anchored", unanchored], ["@", 0]]));
        // Keys at their default go as a run, left out at the end.
        assert_eq!(parts[0]["state"], json!([source_hash("pAnchored=t")]));
        assert_eq!(parts[1]["state"], json!([]));
        assert_eq!(parts[2]["state"], json!([-1, source_hash("pSize=v1000,1000,1000")]));
    }
}

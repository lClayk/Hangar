//! Turns nodes into rbx-dom instances and binary files, resolving references the way Rojo does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde_json::{Value, json};

use crate::diff::child_ids;
use crate::snapshot::{Node, attribute_text};

/// The attribute that carries a node's id into Studio.
pub const ID_ATTRIBUTE: &str = "HangarId";

/// Reads a binary model or place. rbx_binary panics on some damaged files, such as one cut short
/// mid-save; that is an error here, so a bad file never takes down the thread reading it.
pub fn read_binary(bytes: &[u8]) -> Result<WeakDom, String> {
    match std::panic::catch_unwind(|| rbx_binary::from_reader(bytes)) {
        Ok(read) => read.map_err(|e| e.to_string()),
        Err(_) => Err("it is damaged or incomplete".into()),
    }
}

/// Builds instances from nodes into one dom, then resolves references between them.
pub(crate) struct DomBuilder<'a> {
    pub dom: WeakDom,
    inserted: Vec<(Ref, &'a Node)>,
    by_file_index: HashMap<(&'a Path, u32), Ref>,
    by_rojo_id: HashMap<&'a str, Option<Ref>>,
}

impl<'a> DomBuilder<'a> {
    pub fn new(root: InstanceBuilder) -> Self {
        DomBuilder {
            dom: WeakDom::new(root),
            inserted: Vec::new(),
            by_file_index: HashMap::new(),
            by_rojo_id: HashMap::new(),
        }
    }

    /// Inserts `node` under `parent`, with its descendants when `children` is set. With the node's
    /// `id`, every instance gets its id as the `HangarId` attribute.
    pub fn insert(&mut self, parent: Ref, node: &'a Node, id: Option<&str>, children: bool) -> Ref {
        let mut builder = InstanceBuilder::with_property_capacity(node.class.as_str(), node.props.len() + 1)
            .with_name(node.name.as_str());
        for (key, value) in &node.props {
            builder.add_property(key.as_str(), value.clone());
        }
        if let Some(id) = id {
            let mut attributes = match node.props.get("Attributes") {
                Some(Variant::Attributes(a)) => a.clone(),
                _ => Default::default(),
            };
            attributes.insert(ID_ATTRIBUTE.to_string(), Variant::String(id.to_string()));
            builder.add_property("Attributes", attributes);
        }
        let referent = self.dom.insert(parent, builder);
        self.record(referent, node);
        if children {
            let ids = id.map(|id| child_ids(id, &node.children));
            for (i, child) in node.children.iter().enumerate() {
                self.insert(referent, child, ids.as_ref().map(|ids| ids[i].as_str()), true);
            }
        }
        referent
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
            if let Some(Variant::Attributes(attributes)) = node.props.get("Attributes") {
                for (key, value) in attributes.iter() {
                    let Some(property) = key.strip_prefix("Rojo_Target_") else { continue };
                    if let Some(Some(target)) = attribute_text(value).and_then(|id| self.by_rojo_id.get(id)) {
                        refs.push((property.to_string(), *target));
                    }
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

pub(crate) fn write(dom: &WeakDom, roots: &[Ref]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    rbx_binary::to_writer(&mut out, dom, roots).map_err(|e| format!("could not write the model: {e}"))?;
    Ok(out)
}

/// An rbxm of `node`: its whole subtree, or the instance alone. With its `id`, stamped with ids.
pub(crate) fn model(node: &Node, id: Option<&str>, children: bool) -> Result<Vec<u8>, String> {
    let mut builder = DomBuilder::new(InstanceBuilder::new("DataModel"));
    let root = builder.dom.root_ref();
    let referent = builder.insert(root, node, id, children);
    write(&builder.resolve_refs(), &[referent])
}

/// An rbxmx (XML model) of `node`'s whole subtree, for rewriting an `.rbxmx` file.
pub(crate) fn model_xml(node: &Node) -> Result<Vec<u8>, String> {
    let mut builder = DomBuilder::new(InstanceBuilder::new("DataModel"));
    let root = builder.dom.root_ref();
    let referent = builder.insert(root, node, None, true);
    let dom = builder.resolve_refs();
    let mut out = Vec::new();
    rbx_xml::to_writer_default(&mut out, &dom, &[referent]).map_err(|e| format!("could not write the model: {e}"))?;
    Ok(out)
}

/// Which instances the sourcemap lists: scripts, and anything holding one, as Rojo does by default.
fn is_script(class: &str) -> bool {
    matches!(class, "Script" | "LocalScript" | "ModuleScript")
}

/// The tree in Rojo's sourcemap shape, with file paths relative to `base`: scripts and what holds
/// them, or every instance with `all`. The root is always listed.
pub(crate) fn sourcemap(node: &Node, base: &Path, root: bool, all: bool) -> Option<Value> {
    let children: Vec<Value> = node.children.iter().filter_map(|c| sourcemap(c, base, false, all)).collect();
    if children.is_empty() && !is_script(&node.class) && !root && !all {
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
    source.bytes().fold(5381u32, |hash, byte| hash.wrapping_mul(33).wrapping_add(u32::from(byte)))
}

/// `{ id, name, className, children }`, with `ignoreUnknownInstances` where it is set and `hash`
/// (see [`source_hash`]) on scripts.
pub(crate) fn hydrate(node: &Node, id: &str) -> Value {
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
    let ids = child_ids(id, &node.children);
    let children = node.children.iter().zip(&ids).map(|(c, id)| hydrate(c, id)).collect();
    map.insert("children".into(), Value::Array(children));
    Value::Object(map)
}

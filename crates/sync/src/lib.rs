//! Hangar's sync engine. It reads Rojo projects unchanged, builds the instance tree they describe
//! (every node knows the file that owns it), reloads only what changed and describes the change as a
//! [`Patch`] for the bridge, and builds place files, model files and sourcemaps. No networking.
//!
//! ```text
//! let mut tree = Tree::open(&project_file)?;           // *.project.json (jsonc allowed)
//! let place = tree.place_file(&[("HangarToken", token)])?;  // rbxl, HangarId on every instance
//! let watcher = Watcher::new(tree.watched_roots(), move |paths| { /* tree.refresh(&paths) */ })?;
//! if let Some(patch) = tree.refresh(&changed) {         // None when nothing changed
//!     send(patch.to_json());                            // the bridge's `sync` message
//! }
//! tree.sourcemap();  tree.hydrate();  tree.errors();  tree.owner(&id);
//! ```
//!
//! It follows Rojo 7's rules, including `emitLegacyScripts` defaulting to true (`.client.luau` is a
//! LocalScript unless a project sets it to false). See `docs/sync.md` for the design.

mod diff;
mod dom;
mod lua;
mod project;
mod snapshot;
mod value;
mod vfs;
mod watch;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use rbx_dom_weak::InstanceBuilder;
use rbx_dom_weak::types::Variant;
use serde_json::{Value, json};

use snapshot::{Builder, Node};
use vfs::{Vfs, normalize};

pub use dom::ID_ATTRIBUTE;
pub use watch::Watcher;

/// A node's id: unique within a tree, stable while the node exists, and the same for the same
/// project in every run. It follows from the node's parent, name and class (see `diff`).
pub type Id = String;

/// What changed between two revisions of a tree, in the order the bridge applies it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Patch {
    pub revision: u64,
    pub removed: Vec<Id>,
    /// Whole new subtrees, parents before children.
    pub added: Vec<Added>,
    pub updated: Vec<Updated>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub parent: Id,
    /// rbxm of the new subtree, with a `HangarId` attribute on every instance.
    pub model: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Updated {
    pub id: Id,
    /// Part of the bridge's message, but never set yet: an id includes the name, so a rename is a
    /// removal and an addition (writeback may set it later).
    pub name: Option<String>,
    pub source: Option<String>,
    /// rbxm of the instance alone (no children, no `HangarId`), when properties other than its name
    /// and source changed: attributes and tags included.
    pub model: Option<Vec<u8>>,
}

impl Patch {
    fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.added.is_empty() && self.updated.is_empty()
    }

    /// The bridge's `sync` message (see docs/sync.md); models are base64.
    pub fn to_json(&self) -> Value {
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let updated: Vec<Value> = self
            .updated
            .iter()
            .map(|u| {
                let mut map = serde_json::Map::new();
                map.insert("id".into(), json!(u.id));
                if let Some(name) = &u.name {
                    map.insert("name".into(), json!(name));
                }
                if let Some(source) = &u.source {
                    map.insert("source".into(), json!(source));
                }
                if let Some(model) = &u.model {
                    map.insert("model".into(), json!(b64(model)));
                }
                Value::Object(map)
            })
            .collect();
        json!({
            "revision": self.revision,
            "removed": self.removed,
            "added": self.added.iter().map(|a| json!({ "parent": a.parent, "model": b64(&a.model) })).collect::<Vec<_>>(),
            "updated": updated,
        })
    }
}

/// A file that failed to load (it keeps its last good content in the tree) or a problem in a
/// project or meta file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileError {
    pub path: PathBuf,
    pub message: String,
}

/// A loaded Rojo project and the instance tree it describes.
pub struct Tree {
    project_file: PathBuf,
    vfs: Vfs,
    root: Node,
    revision: u64,
    build_errors: Vec<FileError>,
    roots: Vec<PathBuf>,
    /// Each id's position (child indexes from the root), built when first asked for.
    index: OnceLock<HashMap<Id, Vec<u32>>>,
}

impl Tree {
    /// Loads a Rojo project. Fails only when the project file itself cannot be read or parsed; any
    /// other bad file is left out and listed in [`Tree::errors`].
    pub fn open(project_file: &Path) -> Result<Tree, String> {
        let project_file = normalize(project_file);
        let mut tree = Tree {
            project_file,
            vfs: Vfs::default(),
            root: Node::default(),
            revision: 0,
            build_errors: Vec::new(),
            roots: Vec::new(),
            index: OnceLock::new(),
        };
        let Some(root) = tree.build() else {
            let reason = tree
                .vfs
                .errors()
                .find(|(path, _)| *path == tree.project_file)
                .map(|(_, message)| message.to_string())
                .unwrap_or_else(|| "the file does not exist".into());
            return Err(format!("Could not load {}: {reason}", tree.project_file.display()));
        };
        tree.root = root;
        Ok(tree)
    }

    fn build(&mut self) -> Option<Node> {
        self.vfs.begin();
        let mut builder = Builder::new(&mut self.vfs);
        let root = builder.build(&self.project_file);
        let (errors, roots) = (std::mem::take(&mut builder.errors), std::mem::take(&mut builder.roots));
        // A failed root project loads nothing, so pruning would drop its own error too.
        if root.is_some() {
            self.vfs.prune();
            self.build_errors = errors.into_iter().map(|(path, message)| FileError { path, message }).collect();
            self.roots = roots;
            let mut ids: HashMap<String, Vec<PathBuf>> = HashMap::new();
            collect_reference_ids(root.as_ref()?, &mut ids);
            for (id, owners) in ids.into_iter().filter(|(_, owners)| owners.len() > 1) {
                for path in owners {
                    self.build_errors.push(FileError { path, message: format!("the id {id} is used more than once") });
                }
            }
        }
        root
    }

    fn node(&self, id: &str) -> Option<&Node> {
        fn walk(node: &Node, id: &str, at: &mut Vec<u32>, index: &mut HashMap<Id, Vec<u32>>) {
            index.insert(id.to_string(), at.clone());
            for (i, (child, child_id)) in node.children.iter().zip(diff::child_ids(id, &node.children)).enumerate() {
                at.push(i as u32);
                walk(child, &child_id, at, index);
                at.pop();
            }
        }
        let index = self.index.get_or_init(|| {
            let mut index = HashMap::new();
            walk(&self.root, diff::ROOT_ID, &mut Vec::new(), &mut index);
            index
        });
        let mut node = &self.root;
        for i in index.get(id)? {
            node = node.children.get(*i as usize)?;
        }
        Some(node)
    }

    /// Goes up by one with every patch.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Reloads what the changed paths affect (files, directories, the project file or a nested one),
    /// and returns the change, or `None` when the tree did not change.
    pub fn refresh(&mut self, changed: &[PathBuf]) -> Option<Patch> {
        let mut relevant = false;
        for path in changed {
            relevant |= self.vfs.invalidate(&normalize(path));
        }
        if !relevant {
            return None;
        }
        let new = self.build()?; // the root project failed to load: keep the last tree
        let mut patch = Patch::default();
        let mut errors = Vec::new();
        diff::diff(&self.root, &new, diff::ROOT_ID, &mut patch, &mut errors);
        self.build_errors
            .extend(errors.into_iter().map(|message| FileError { path: self.project_file.clone(), message }));
        self.root = new;
        self.index = OnceLock::new();
        if patch.is_empty() {
            return None;
        }
        self.revision += 1;
        patch.revision = self.revision;
        Some(patch)
    }

    /// An rbxl of the whole DataModel, `HangarId` on every synced instance, and the given string
    /// attributes on ServerStorage (added if the project has none and there are attributes).
    pub fn place_file(&self, server_storage_attributes: &[(&str, &str)]) -> Result<Vec<u8>, String> {
        if self.root.class != "DataModel" {
            return Err(format!("{} is not a place: its root is a {}", self.root.name, self.root.class));
        }
        let mut builder = dom::DomBuilder::new(InstanceBuilder::new("DataModel"));
        let root = builder.dom.root_ref();
        let ids = diff::child_ids(diff::ROOT_ID, &self.root.children);
        for (child, id) in self.root.children.iter().zip(&ids) {
            builder.insert(root, child, Some(id), true);
        }
        let mut dom = builder.resolve_refs();
        if server_storage_attributes.is_empty() {
            return dom::write(&dom, dom.root().children());
        }
        let existing = dom
            .root()
            .children()
            .iter()
            .copied()
            .find(|r| dom.get_by_ref(*r).is_some_and(|i| i.class == "ServerStorage"));
        let storage = existing
            .unwrap_or_else(|| dom.insert(root, InstanceBuilder::new("ServerStorage").with_name("ServerStorage")));
        let instance = dom.get_by_ref_mut(storage).expect("just found");
        let mut attributes = match instance.properties.get(&"Attributes".into()) {
            Some(Variant::Attributes(a)) => a.clone(),
            _ => Default::default(),
        };
        for (key, value) in server_storage_attributes {
            attributes.insert(key.to_string(), Variant::String(value.to_string()));
        }
        instance.properties.insert("Attributes".into(), Variant::Attributes(attributes));
        let services = dom.root().children().to_vec();
        dom::write(&dom, &services)
    }

    /// An rbxm of the root instance, for projects that are not places (plugins, models).
    pub fn model_file(&self) -> Result<Vec<u8>, String> {
        if self.root.class == "DataModel" {
            return Err(format!("{} is a place; build a place file instead", self.root.name));
        }
        dom::model(&self.root, None, true)
    }

    /// The tree in Rojo's sourcemap shape (`name`, `className`, `filePaths`, `children`) for
    /// luau-lsp: scripts and what holds them, paths relative to the project folder.
    pub fn sourcemap(&self) -> Value {
        let base = self.project_file.parent().unwrap_or(Path::new(""));
        dom::sourcemap(&self.root, base, true).unwrap_or(Value::Null)
    }

    /// The tree as `{ id, name, className, children }` (plus `ignoreUnknownInstances: true` where it
    /// applies), for matching a Studio that did not open Hangar's build.
    pub fn hydrate(&self) -> Value {
        dom::hydrate(&self.root, diff::ROOT_ID)
    }

    /// Files that failed to load, and problems in project and meta files.
    pub fn errors(&self) -> Vec<FileError> {
        let mut errors: Vec<FileError> = self
            .vfs
            .errors()
            .map(|(path, message)| FileError { path: path.to_path_buf(), message: message.to_string() })
            .chain(self.build_errors.iter().cloned())
            .collect();
        errors.sort();
        errors.dedup();
        errors
    }

    /// The file (or directory) a node comes from.
    pub fn owner(&self, id: &str) -> Option<&Path> {
        self.node(id)?.owner.as_deref()
    }

    /// Whether Studio-only children of the node are left alone (`$ignoreUnknownInstances`).
    pub fn ignores_unknown(&self, id: &str) -> bool {
        self.node(id).is_some_and(|n| n.ignore_unknown)
    }

    /// The root node's id (the DataModel for a place).
    pub fn root_id(&self) -> &str {
        diff::ROOT_ID
    }

    /// Every file and directory the tree reads from: project files and `$path` targets.
    pub fn watched_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.roots.clone();
        roots.sort();
        roots.dedup();
        roots
    }
}

fn collect_reference_ids(node: &Node, ids: &mut HashMap<String, Vec<PathBuf>>) {
    if let Some(id) = node.reference_id() {
        ids.entry(id.to_string()).or_default().push(node.owner.clone().unwrap_or_default());
    }
    node.children.iter().for_each(|c| collect_reference_ids(c, ids));
}

/// A script for [`script_model`]: its class, name and source.
pub type Script<'a> = (&'a str, &'a str, &'a str);

/// An rbxm holding one script with child scripts, used to build Hangar's own plugin file in
/// process (the bridge Script and its Sync module).
pub fn script_model(script: Script, children: &[Script]) -> Vec<u8> {
    let node = |(class, name, source): Script| {
        let mut node = Node::new(name, class);
        node.props.insert("Source".into(), Variant::String(source.to_string()));
        node
    };
    let mut root = node(script);
    root.children = children.iter().map(|child| std::sync::Arc::new(node(*child))).collect();
    dom::model(&root, None, true).expect("scripts always serialize")
}

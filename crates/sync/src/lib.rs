//! Hangar's sync engine. It reads Rojo projects unchanged, builds the instance tree they describe
//! (every node knows the file that owns it), reloads only what changed and describes the change as a
//! [`Patch`] for the bridge, and builds place files, model files and sourcemaps. No networking.
//!
//! ```text
//! let mut tree = Tree::open(&project_file)?;           // *.project.json(c), comments allowed
//! let place = tree.place_file(&[("HangarToken", token)])?;  // rbxl, HangarId on every instance
//! let watcher = Watcher::new(tree.watched_roots(), move |paths| { /* tree.refresh(&paths) */ })?;
//! if let Some(patch) = tree.refresh(&changed) {         // None when nothing changed
//!     send(patch.to_json());                            // the bridge's `sync` message
//! }
//! tree.sourcemap(true);  tree.hydrate();  tree.errors();  tree.owner(&id);
//! tree.build(Format::Rbxl)?;                            // what `rojo build` writes, without ids
//!
//! // Studio to files: write a Studio's changes where each instance's content lives.
//! let done = tree.write_back(&changes, Some(&journal_dir), &|path| watcher.ignore_next_write(path));
//! done.patch;    // the change, for the target's other Studios
//! done.remap;    // (old id, new id) of renamed and moved instances, for the Studio that made them
//! done.adopted;  // new ids of the instances an Added or Moved change brought, in its model's order
//! done.files;  done.skipped;
//!
//! // A place or model file to files the same way, without Studio (`hangar-sync syncback`).
//! let (input, place) = read_syncback_input(&path)?;
//! let report = tree.syncback(&input, place, Some(&journal_dir), dry_run)?;
//! ```
//!
//! It follows Rojo 7's rules, including `emitLegacyScripts` defaulting to true (`.client.luau` is a
//! LocalScript unless a project sets it to false), or Argon's with [`Tree::open_as`]. See
//! `docs/sync.md` for the design.

mod diff;
mod dom;
mod import;
mod journal;
mod lua;
mod project;
mod props;
mod snapshot;
mod spread;
mod syncback;
mod value;
mod vfs;
mod watch;
mod writeback;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use rbx_dom_weak::InstanceBuilder;
use rbx_dom_weak::types::{Enum, Variant};
use serde_json::{Value, json};

use snapshot::{Builder, Node};
use vfs::{Reach, Vfs, normalize};

pub use dom::{ID_ATTRIBUTE, PIVOT_ATTRIBUTE, StudioState, read_binary, source_hash};
pub use import::{ImportRoot, Imported, import};
pub use journal::{JOURNAL_BYTES, backup_size, journal_holds_deletion, keep_in_journal, stamp};
pub use project::{PlaceRules, ProjectInfo, is_project_file, project_info};
pub use snapshot::Dialect;
pub use syncback::{SyncbackReport, read_syncback_input};
pub use value::unscriptable;
pub use vfs::inside;
pub use watch::Watcher;
pub use writeback::{Change, FileAction, FileChange, RefTarget, Skipped, WriteBack};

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
    /// Reference properties to set once the rest is applied (bridge 20): those that changed, those
    /// an added subtree points at outside itself, and those of and into an instance whose model was
    /// sent, which Studio may have replaced. A model carries no references out of itself.
    pub refs: Vec<SetRef>,
}

/// One reference to set in Studio: `id`'s `property` to the instance `target`, or to nil.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SetRef {
    pub id: Id,
    pub property: String,
    pub target: Option<Id>,
}

impl SetRef {
    /// As a patch's `refs` hold it: `{ id, property, target }`, target null for nil.
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "property": self.property, "target": self.target })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub parent: Id,
    pub addition: Addition,
    /// Ids in the subtree whose Studio-only children Studio owns (`$ignoreUnknownInstances`).
    pub owned: Vec<Id>,
}

/// What an [`Added`] brings.
#[derive(Debug, Clone, PartialEq)]
pub enum Addition {
    /// rbxm of the new subtree, with a `HangarId` attribute on every instance.
    Model(Vec<u8>),
    /// A service under the root, which Studio cannot load from a model: the bridge takes it with
    /// `GetService` as the node `id` (bridge 20) and sets the files' properties (JSON, as an update's
    /// `properties`) and attributes and tags (as an update's `attributes`) on it. Its children follow
    /// as additions of their own.
    Service { id: Id, class: String, properties: Option<Value>, attributes: Option<Vec<u8>> },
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
    /// For an instance the files share with the place (`$ignoreUnknownInstances`, see
    /// `Node::shared`), the properties the bridge takes from `model`, whose files' value changed
    /// (none when only its saved pivot did, which travels on the model). It keeps the instance and
    /// the rest of it, and fails the patch when Studio does not take one (bridge 21).
    pub keys: Option<Vec<String>>,
    /// A service's or Terrain's changed properties as `{"Name": json}`, in place of `model`: Studio
    /// cannot load a service from a model. Values are written the way a project file holds them.
    pub properties: Option<Value>,
    /// A shared instance's attributes and tags, the whole set, when the files set and changed them:
    /// rbxm of a Folder holding them, which the bridge copies onto the instance (bridge 12).
    pub attributes: Option<Vec<u8>>,
    /// Terrain's `MaterialColors`, every material's color as `{"Grass": [r, g, b], ...}`, when the
    /// files set it and it changed. Studio has no property for them (only `Terrain:SetMaterialColor`), so they travel
    /// apart from `model`.
    pub material_colors: Option<Value>,
    /// The model must replace the instance rather than be copied onto it: a saved property Luau
    /// cannot write differs, such as a union's geometry (bridge 20).
    pub replace: bool,
}

impl Added {
    /// An addition as the bridge's `sync` message holds it; models are base64.
    pub fn to_json(&self) -> Value {
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        match &self.addition {
            Addition::Model(model) => json!({ "parent": self.parent, "model": b64(model), "owned": self.owned }),
            Addition::Service { id, class, properties, attributes } => {
                let mut message = json!({ "parent": self.parent, "service": class, "id": id, "owned": self.owned });
                if let Some(properties) = properties {
                    message["properties"] = properties.clone();
                }
                if let Some(attributes) = attributes {
                    message["attributes"] = json!(b64(attributes));
                }
                message
            }
        }
    }

    /// How many bytes of models it carries.
    pub fn size(&self) -> usize {
        match &self.addition {
            Addition::Model(model) => model.len(),
            Addition::Service { attributes, .. } => attributes.as_ref().map_or(0, Vec::len),
        }
    }
}

impl Patch {
    fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.added.is_empty() && self.updated.is_empty() && self.refs.is_empty()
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
                if let Some(keys) = &u.keys {
                    map.insert("keys".into(), json!(keys));
                }
                if let Some(properties) = &u.properties {
                    map.insert("properties".into(), properties.clone());
                }
                if let Some(attributes) = &u.attributes {
                    map.insert("attributes".into(), json!(b64(attributes)));
                }
                if let Some(colors) = &u.material_colors {
                    map.insert("materialColors".into(), colors.clone());
                }
                if u.replace {
                    map.insert("replace".into(), json!(true));
                }
                Value::Object(map)
            })
            .collect();
        let mut message = json!({
            "revision": self.revision,
            "removed": self.removed,
            "added": self.added.iter().map(Added::to_json).collect::<Vec<_>>(),
            "updated": updated,
        });
        if !self.refs.is_empty() {
            message["refs"] = Value::Array(self.refs.iter().map(SetRef::to_json).collect());
        }
        message
    }
}

/// A file that failed to load (it keeps its last good content in the tree) or a problem in a
/// project or meta file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileError {
    pub path: PathBuf,
    pub message: String,
}

/// Each id's position (child indexes from the root) and its parent.
type Index = HashMap<Id, (Vec<u32>, Option<Id>)>;

/// Child positions by name under wide parents, keyed by the parent's position from the root.
/// A duplicated name maps to None, even when the siblings have different classes.
type Names = HashMap<Vec<usize>, HashMap<String, Option<usize>>>;
const WIDE: usize = 32;

/// A file [`Tree::build`] writes: a binary or XML place, or a binary or XML model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Rbxl,
    Rbxlx,
    Rbxm,
    Rbxmx,
}

impl Format {
    /// The format a file's extension names.
    pub fn of(path: &Path) -> Option<Format> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "rbxl" => Some(Format::Rbxl),
            "rbxlx" => Some(Format::Rbxlx),
            "rbxm" => Some(Format::Rbxm),
            "rbxmx" => Some(Format::Rbxmx),
            _ => None,
        }
    }
}

/// A loaded Rojo project and the instance tree it describes.
pub struct Tree {
    project_file: PathBuf,
    dialect: Dialect,
    vfs: Vfs,
    root: Node,
    revision: u64,
    layout_revision: u64,
    /// Only ids with multiple owners. Reused across content edits.
    duplicate_ids: HashMap<String, Vec<PathBuf>>,
    build_errors: Vec<FileError>,
    roots: Vec<PathBuf>,
    /// The root project's `emitLegacyScripts`.
    legacy: bool,
    /// How each project node's `$path` is read (see `legacy_in` and `ignores`).
    path_rules: HashMap<PathBuf, snapshot::PathRules>,
    /// The root project's place rules (`servePlaceIds`, `blockedPlaceIds`, `placeId`, `gameId`).
    places: PlaceRules,
    /// What the root project leaves to Studio, which writeback does not write.
    syncback: Arc<project::Syncback>,
    /// The folder roblox-ts compiles the project into, when it is a roblox-ts project: writeback
    /// leaves it alone (see `project::roblox_ts_out`).
    compiled: Option<PathBuf>,
    /// Each id's position (child indexes from the root) and its parent, built when first asked for.
    index: OnceLock<Index>,
    /// Outermost instances for each file or directory, built only for selection by file.
    by_file: OnceLock<HashMap<PathBuf, Vec<Id>>>,
    by_name: OnceLock<Names>,
    /// Big files writeback wrote last, by a hash of what it wrote: one rewritten again is not
    /// journaled again, so the journal keeps it as it was before writeback first wrote it.
    rewritten: HashMap<PathBuf, u64>,
    /// How instances writeback deleted were laid out, oldest first (see `writeback::Former`).
    formers: VecDeque<writeback::Former>,
    /// Why the root project did not load at the last build, which kept the tree before it: listed
    /// in `errors` until it loads again.
    failed: Option<FileError>,
}

impl Tree {
    /// Loads a Rojo project. Fails only when the project file itself cannot be read or parsed; any
    /// other bad file is left out and listed in [`Tree::errors`].
    pub fn open(project_file: &Path) -> Result<Tree, String> {
        Tree::open_as(project_file, Dialect::Rojo)
    }

    /// Loads a project as `dialect` reads it: Argon's for a place Argon syncs, else Rojo's.
    pub fn open_as(project_file: &Path, dialect: Dialect) -> Result<Tree, String> {
        let project_file = normalize(project_file);
        let mut tree = Tree {
            project_file,
            dialect,
            vfs: Vfs::default(),
            root: Node::default(),
            revision: 0,
            layout_revision: 0,
            duplicate_ids: HashMap::new(),
            build_errors: Vec::new(),
            roots: Vec::new(),
            legacy: true,
            path_rules: HashMap::new(),
            places: PlaceRules::default(),
            syncback: Arc::default(),
            compiled: None,
            index: OnceLock::new(),
            by_file: OnceLock::new(),
            by_name: OnceLock::new(),
            rewritten: HashMap::new(),
            formers: VecDeque::new(),
            failed: None,
        };
        let Some(root) = tree.snapshot(Reach::More) else {
            let name = tree.project_file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            return Err(format!("{name} does not load: {}", tree.failure()));
        };
        tree.root = root;
        Ok(tree)
    }

    /// The `emitLegacyScripts` the files in `dir` are read with: that of the project whose `$path`
    /// holds it most closely, else the root project's.
    pub(crate) fn legacy_in(&self, dir: &Path) -> bool {
        self.path_rules_of(dir).map_or(self.legacy, |rules| rules.legacy)
    }

    /// Whether the `globIgnorePaths` of the project whose `$path` holds `path` most closely leave
    /// it out, so a file written there would not read back.
    pub(crate) fn ignores(&self, path: &Path) -> bool {
        self.path_rules_of(path).is_some_and(|rules| rules.ignores(path))
    }

    fn path_rules_of(&self, path: &Path) -> Option<&snapshot::PathRules> {
        path.ancestors().find_map(|d| self.path_rules.get(d))
    }

    /// Why the root project does not load: its error, or that it is not there.
    fn failure(&self) -> String {
        let error = self.vfs.errors().find(|(path, _)| *path == self.project_file);
        error.map_or_else(|| "the file does not exist".into(), |(_, message)| message.to_string())
    }

    /// Builds the tree over the cache, after an invalidation of `reach` (see `Reach`).
    fn snapshot(&mut self, reach: Reach) -> Option<Node> {
        self.vfs.begin(reach);
        let mut builder = Builder::new(&mut self.vfs, self.dialect);
        let root = builder.build(&self.project_file);
        let (errors, roots) = (std::mem::take(&mut builder.errors), std::mem::take(&mut builder.roots));
        let (legacy, places, syncback) =
            (builder.legacy, std::mem::take(&mut builder.places), std::mem::take(&mut builder.syncback));
        let path_rules = std::mem::take(&mut builder.path_rules);
        // A failed root project loads nothing, so pruning would drop its own error too.
        if let Some(new) = &root {
            (self.legacy, self.places, self.syncback, self.path_rules) = (legacy, places, syncback, path_rules);
            self.compiled = self.project_file.parent().and_then(project::roblox_ts_out);
            self.vfs.prune(reach);
            self.build_errors = errors.into_iter().map(|(path, message)| FileError { path, message }).collect();
            self.roots = roots;
            if !self.root.same_layout(new) {
                self.layout_revision += 1;
                self.index.take();
                self.by_file.take();
                self.by_name.take();
                let mut ids = HashMap::new();
                collect_reference_ids(new, &mut ids);
                self.duplicate_ids = ids.into_iter().filter(|(_, owners)| owners.len() > 1).collect();
            }
        }
        self.failed = root.is_none().then(|| FileError {
            path: self.project_file.clone(),
            message: format!("{}; changes wait until it loads again", self.failure()),
        });
        root
    }

    fn entry(&self, id: &str) -> Option<&(Vec<u32>, Option<Id>)> {
        fn walk(node: &Node, id: &str, parent: Option<&str>, at: &mut Vec<u32>, index: &mut Index) {
            index.insert(id.to_string(), (at.clone(), parent.map(str::to_string)));
            for (i, (child, child_id)) in node.children.iter().zip(diff::child_ids(id, &node.children)).enumerate() {
                at.push(i as u32);
                walk(child, &child_id, Some(id), at, index);
                at.pop();
            }
        }
        let index = self.index.get_or_init(|| {
            let mut index = HashMap::new();
            walk(&self.root, diff::ROOT_ID, None, &mut Vec::new(), &mut index);
            index
        });
        index.get(id)
    }

    fn node(&self, id: &str) -> Option<&Node> {
        let mut node = &self.root;
        for i in &self.entry(id)?.0 {
            node = node.children.get(*i as usize)?;
        }
        Some(node)
    }

    /// The node `id` as the tree shares it; None for the root.
    fn shared(&self, id: &str) -> Option<Arc<Node>> {
        let (at, _) = self.entry(id)?;
        let (last, path) = at.split_last()?;
        let mut node = &self.root;
        for i in path {
            node = node.children.get(*i as usize)?;
        }
        node.children.get(*last as usize).cloned()
    }

    fn parent_id(&self, id: &str) -> Option<&str> {
        self.entry(id)?.1.as_deref()
    }

    /// How deep the node is: 0 for the root.
    fn depth(&self, id: &str) -> usize {
        self.entry(id).map_or(0, |(at, _)| at.len())
    }

    /// Goes up by one with every patch.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Changes when the instance layout, file mappings or reference ids change, even if Studio
    /// needs no patch. A source or property edit alone leaves the sourcemap and indexes valid.
    pub fn layout_revision(&self) -> u64 {
        self.layout_revision
    }

    /// Reloads what the changed paths affect (files, directories, the project file or a nested one),
    /// and returns the change, or `None` when the tree did not change.
    pub fn refresh(&mut self, changed: &[PathBuf]) -> Option<Patch> {
        let changed: Vec<PathBuf> = changed.iter().map(|p| normalize(p)).collect();
        let reach = self.vfs.invalidate(&changed);
        // While the root project fails, builds stop before reading anything, so the cache no
        // longer holds what would tell a change apart: any change builds again.
        let reach = if self.failed.is_some() { Reach::More } else { reach };
        if reach == Reach::Nothing {
            return None;
        }
        let new = self.snapshot(reach)?; // the root project failed to load: keep the last tree
        let mut patch = Patch::default();
        let mut errors = Vec::new();
        diff::diff(&self.root, &new, diff::ROOT_ID, &mut patch, &mut errors);
        self.build_errors
            .extend(errors.into_iter().map(|message| FileError { path: self.project_file.clone(), message }));
        self.root = new;
        if patch.is_empty() {
            return None;
        }
        self.revision += 1;
        patch.revision = self.revision;
        Some(patch)
    }

    /// An rbxl of the whole DataModel for Studio: `HangarId` on every synced instance, saved pivots
    /// stamped, and the given string attributes on ServerStorage (added if the project has none and
    /// there are attributes).
    pub fn place_file(&self, server_storage_attributes: &[(&str, &str)]) -> Result<Vec<u8>, String> {
        self.place_file_over(None, server_storage_attributes)
    }

    /// `place_file`, built over `base`, a place file (a lane's published place), as Rojo serves into
    /// an open place: the files go into the instances they name, and the rest of the place stays as
    /// it is (see `DomBuilder::overlay`). So what Studio loads matches the tree, and needs no hydrate.
    pub fn place_file_over(
        &self,
        base: Option<&[u8]>,
        server_storage_attributes: &[(&str, &str)],
    ) -> Result<Vec<u8>, String> {
        if self.root.class != "DataModel" {
            return Err(format!("{} is not a place: its root is a {}", self.root.name, self.root.class));
        }
        let mut builder = match base {
            Some(bytes) => dom::DomBuilder::for_studio_on(dom::read_base(bytes)?),
            None => dom::DomBuilder::for_studio(InstanceBuilder::new("DataModel")),
        };
        let root = builder.dom.root_ref();
        builder.overlay(root, &self.root, diff::ROOT_ID);
        let mut dom = builder.resolve_refs();
        // Studio reads a missing Technology as Compatibility and prompts on every fresh
        // launch. Use Voxel only for generated Studios. Preserve the project's explicit
        // lighting and never change the defaults of a published base or a plain build.
        if base.is_none() {
            let lighting = dom::service(&mut dom, "Lighting");
            let properties = &mut dom.get_by_ref_mut(lighting).expect("just found").properties;
            properties.entry("Technology".into()).or_insert(Variant::Enum(Enum::from_u32(1)));
        }
        if server_storage_attributes.is_empty() {
            return dom::write(&dom, dom.root().children());
        }
        let storage = dom::service(&mut dom, "ServerStorage");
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
        self.build(Format::Rbxm)
    }

    /// The project as a file, as `rojo build` writes it: a place (.rbxl, .rbxlx) of a project whose
    /// root is a DataModel, or a model (.rbxm, .rbxmx) of any other. No `HangarId`s.
    pub fn build(&self, format: Format) -> Result<Vec<u8>, String> {
        let place = matches!(format, Format::Rbxl | Format::Rbxlx);
        match (place, self.root.class == "DataModel") {
            (true, false) => return Err(format!("{} is a model: build an .rbxm or .rbxmx", self.root.name)),
            (false, true) => return Err(format!("{} is a place: build an .rbxl or .rbxlx", self.root.name)),
            _ => {}
        }
        let mut builder = dom::DomBuilder::new(InstanceBuilder::new("DataModel"));
        let root = builder.dom.root_ref();
        let roots: Vec<_> = match place {
            true => self.root.children.iter().map(|child| builder.insert(root, child, None, true)).collect(),
            false => vec![builder.insert(root, &self.root, None, true)],
        };
        let dom = builder.resolve_refs();
        match format {
            Format::Rbxl | Format::Rbxm => dom::write(&dom, &roots),
            Format::Rbxlx | Format::Rbxmx => dom::write_xml(&dom, &roots).map_err(|e| format!("could not write: {e}")),
        }
    }

    /// The tree in Rojo's sourcemap shape (`name`, `className`, `filePaths`, `children`) for
    /// luau-lsp, paths relative to the project folder: scripts and what holds them, or with
    /// `non_scripts` every instance, as `rojo sourcemap --include-non-scripts` writes.
    pub fn sourcemap(&self, non_scripts: bool) -> Value {
        let base = self.project_file.parent().unwrap_or(Path::new(""));
        dom::sourcemap(&self.root, base, true, non_scripts).unwrap_or(Value::Null)
    }

    /// The tree as `{ id, name, className, children }` (plus `ignoreUnknownInstances: true` where it
    /// applies), for matching a Studio that did not open Hangar's build.
    pub fn hydrate(&self) -> Value {
        dom::hydrate(&self.root, diff::ROOT_ID)
    }

    /// The tree by name and class alone, each node `[name, className, [children]]`, from the
    /// services down: what a closing Studio that another tool syncs matches to tell what lives only
    /// there (`mapped` in the bridge's `unsaved`).
    pub fn shape(&self) -> Value {
        fn of(node: &Node) -> Value {
            let children = node.children.iter().map(|child| of(child)).collect();
            Value::Array(vec![json!(node.name), json!(node.class), Value::Array(children)])
        }
        Value::Array(self.root.children.iter().map(|child| of(child)).collect())
    }

    /// Visit ids in parent-first order without materializing a hydrate or hashing properties.
    /// The root's parent is the empty string.
    pub fn visit_ids(&self, mut visit: impl FnMut(&str, &str)) {
        fn walk(node: &Node, id: &str, visit: &mut impl FnMut(&str, &str)) {
            for (child, child_id) in node.children.iter().zip(diff::child_ids(id, &node.children)) {
                visit(&child_id, id);
                walk(child, &child_id, visit);
            }
        }
        visit(diff::ROOT_ID, "");
        walk(&self.root, diff::ROOT_ID, &mut visit);
    }

    /// Files that failed to load, and problems in project and meta files.
    pub fn errors(&self) -> Vec<FileError> {
        let mut errors: Vec<FileError> = self
            .vfs
            .errors()
            .map(|(path, message)| FileError { path: path.to_path_buf(), message: message.to_string() })
            .chain(self.build_errors.iter().cloned())
            .chain(self.failed.clone())
            .collect();
        for (id, owners) in &self.duplicate_ids {
            for path in owners {
                errors.push(FileError { path: path.clone(), message: format!("the id {id} is used more than once") });
            }
        }
        errors.sort();
        errors.dedup();
        errors
    }

    /// The file (or directory) behind the instance Studio names `full_name` (its GetFullName,
    /// "ServerScriptService.Shop.Buy"). Names may hold dots, so each way of splitting is tried.
    pub fn owner_of_full_name(&self, full_name: &str) -> Option<&Path> {
        fn walk<'a>(node: &'a Node, rest: &str) -> Option<&'a Node> {
            node.children.iter().find_map(|child| match rest.strip_prefix(child.name.as_str())? {
                "" => Some(child.as_ref()),
                more => walk(child, more.strip_prefix('.')?),
            })
        }
        walk(&self.root, full_name)?.owner.as_deref()
    }

    /// The file (or directory) a node comes from.
    pub fn owner(&self, id: &str) -> Option<&Path> {
        self.node(id)?.owner.as_deref()
    }

    /// The file (or directory) behind the instance at `names` from the root, for a place another
    /// tool syncs, whose instances carry no Hangar id. None where a name is shared by siblings, so
    /// it never names the wrong one.
    pub fn owner_of_names(&self, names: &[String]) -> Option<&Path> {
        fn index(node: &Node, at: &mut Vec<usize>, out: &mut Names) {
            if node.children.len() >= WIDE {
                let names = out.entry(at.clone()).or_default();
                for (i, child) in node.children.iter().enumerate() {
                    names.entry(child.name.clone()).and_modify(|n| *n = None).or_insert(Some(i));
                }
            }
            for (i, child) in node.children.iter().enumerate().filter(|(_, c)| !c.children.is_empty()) {
                at.push(i);
                index(child, at, out);
                at.pop();
            }
        }
        let mut at = Vec::with_capacity(names.len());
        let mut node = &self.root;
        for name in names {
            let i = if node.children.len() >= WIDE {
                let lookup = self.by_name.get_or_init(|| {
                    let mut lookup = Names::new();
                    index(&self.root, &mut Vec::new(), &mut lookup);
                    lookup
                });
                lookup.get(&at)?.get(name).copied().flatten()?
            } else {
                let mut found = node.children.iter().enumerate().filter(|(_, child)| child.name == *name);
                let (i, _) = found.next()?;
                if found.next().is_some() {
                    return None;
                }
                i
            };
            at.push(i);
            node = &node.children[i];
        }
        node.owner.as_deref()
    }

    /// The instances `path` makes (a script or model file, or a directory), outermost only: a
    /// model file's root, not everything inside it. A directory with an init file counts as that
    /// file's.
    pub fn made_from(&self, path: &Path) -> Vec<Id> {
        fn walk<'a>(node: &'a Node, id: &str, ancestors: &mut HashSet<&'a Path>, out: &mut HashMap<PathBuf, Vec<Id>>) {
            let file = node.owner.as_deref();
            let dir = file.filter(|_| node.init).and_then(Path::parent);
            let here = [file, dir].map(|path| path.filter(|p| ancestors.insert(p)));
            for path in here.into_iter().flatten() {
                out.entry(path.to_path_buf()).or_default().push(id.to_string());
            }
            for (child, child_id) in node.children.iter().zip(diff::child_ids(id, &node.children)) {
                walk(child, &child_id, ancestors, out);
            }
            for path in here.into_iter().flatten() {
                ancestors.remove(path);
            }
        }
        let files = self.by_file.get_or_init(|| {
            let mut files = HashMap::new();
            walk(&self.root, diff::ROOT_ID, &mut HashSet::new(), &mut files);
            files
        });
        files.get(&normalize(path)).cloned().unwrap_or_default()
    }

    /// A node's path in the place, names joined by `/` from below the root:
    /// "ReplicatedStorage/Shared/Util". A "/" or "\" in a name is escaped by "\", as the Studio
    /// tools write paths (hangar_core::path_name).
    pub fn instance_path(&self, id: &str) -> Option<String> {
        let mut node = &self.root;
        let mut path = String::new();
        for (depth, &index) in self.entry(id)?.0.iter().enumerate() {
            node = node.children.get(index as usize)?;
            if depth != 0 {
                path.push('/');
            }
            for ch in node.name.chars() {
                if matches!(ch, '/' | '\\') {
                    path.push('\\');
                }
                path.push(ch);
            }
        }
        Some(path)
    }

    /// A script's Source as the files have it.
    pub fn source(&self, id: &str) -> Option<&str> {
        match self.node(id)?.props.get("Source")? {
            Variant::String(source) => Some(source),
            _ => None,
        }
    }

    /// The ids whose Studio-only children Studio owns (`$ignoreUnknownInstances`), so the bridge
    /// never sends changes from inside them.
    pub fn owned(&self) -> Vec<Id> {
        let mut out = Vec::new();
        diff::owned_ids(&self.root, diff::ROOT_ID, &mut out);
        out
    }

    /// A node's subtree as the bridge adds it, in order: an rbxm with `HangarId` on every instance
    /// and the owned ids in it (see [`Tree::owned`]), or for a service, the service and then its
    /// children (see [`Addition::Service`]). Nothing for the root.
    pub fn subtree(&self, id: &str) -> Vec<Added> {
        let mut out = Vec::new();
        if let (Some(parent), Some(node)) = (self.parent_id(id), self.node(id)) {
            diff::additions(node, id, parent, &mut out, &mut Vec::new());
        }
        out
    }

    /// The references Use files sets in Studio after giving the nodes `updated` the files' version
    /// and adding the subtrees `added` (see [`Tree::subtree`]): those of and into what it updated,
    /// and those into and out of what it added, each as a build resolves it.
    pub fn use_files_refs(&self, updated: &[Id], added: &[Id]) -> Vec<SetRef> {
        diff::use_files_refs(&self.root, updated, added)
    }

    /// The root project's place rules: which Studios may sync it.
    pub fn places(&self) -> &PlaceRules {
        &self.places
    }

    /// The properties the files set that scripts can neither read nor set (see `value::unscriptable`),
    /// with the files' value where the Properties window shows one (`value::shown`), as
    /// `Workspace.RejectCharacterDeletions (Enabled)`, on the instances they share with the place
    /// (`Node::shared`) down from the services: a Studio that did not open a build of the files
    /// keeps its own value of each, which no sync reaches. An instance the files own whole comes as
    /// a model, which carries them.
    pub fn unscriptable(&self) -> Vec<String> {
        fn walk(node: &Node, path: &str, found: &mut Vec<String>) {
            for child in node.children.iter().filter(|child| child.shared()) {
                let path = if path.is_empty() { child.name.clone() } else { format!("{path}.{}", child.name) };
                let props = child.props.iter().filter(|(key, _)| value::unscriptable(&child.class, key));
                found.extend(props.map(|(key, set)| match value::shown(&child.class, key, set) {
                    Some(shown) => format!("{path}.{key} ({shown})"),
                    None => format!("{path}.{key}"),
                }));
                walk(child, &path, found);
            }
        }
        let mut found = Vec::new();
        walk(&self.root, "", &mut found);
        found
    }

    /// Whether `path` is roblox-ts output, which rbxtsc overwrites: writeback leaves it alone, and
    /// agents are not pointed at it.
    pub fn is_compiled(&self, path: &Path) -> bool {
        self.compiled.as_deref().is_some_and(|out| path.starts_with(out))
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
        ids.entry(id.to_string()).or_default().push(node.owner.as_deref().map(Path::to_path_buf).unwrap_or_default());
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
    root.children = children.iter().map(|child| Arc::new(node(*child))).collect();
    dom::model(&root, None, true).expect("scripts always serialize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_save_reuses_a_direct_model_mount_until_edited() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("default.project.json");
        let script = dir.path().join("Code.luau");
        std::fs::write(
            &project,
            r#"{"name":"Game","tree":{"$className":"Folder",
            "Map":{"$path":"Map.model.json"},"Code":{"$path":"Code.luau"}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Map.model.json"),
            r#"{"className":"Model","children":[{"name":"Door","className":"Part"}]}"#,
        )
        .unwrap();
        std::fs::write(&script, "return 1").unwrap();
        let mut tree = Tree::open(&project).unwrap();
        let model = |tree: &Tree| tree.root.children.iter().find(|c| c.name == "Map").unwrap().clone();
        let original = model(&tree);
        std::fs::write(&script, "return 2").unwrap();
        assert_eq!(tree.refresh(&[script]).unwrap().updated.len(), 1);
        let mut edited = model(&tree);
        assert!(original.children.shared_with(&edited.children));
        let children = Arc::make_mut(&mut edited).children.edit();
        Arc::make_mut(&mut children[0]).name = "Gate".into();
        assert_eq!(model(&tree).children[0].name, "Door");
        assert_eq!(edited.children[0].name, "Gate");
    }
}

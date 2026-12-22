//! Studio to files (docs/sync.md, "Ownership"): writes changes made in Studio where each instance's
//! content lives. A script's Source goes to its file; properties, attributes and tags of a script,
//! data file or directory go to its `.meta.json` (`init.meta.json` for a directory); anything inside
//! a `.model.json`, `.rbxm` or `.rbxmx` rewrites that file; a new instance under a directory becomes
//! new files; removals delete or rewrite what owned the instance; renames and moves move files.
//! References go as Rojo keeps them (see `Plan::refs`). The properties of a project node without
//! `$path` are edited in its project file in place (see `Plan::project_node`); what else a project
//! file declares, and roblox-ts output, are left alone and reported as not written.
//!
//! Changes are planned against the tree as it is, then done in an order that keeps every planned
//! path valid: file contents, additions, moves (before removals, so what moves out of a removed
//! folder, as an undo of "make a folder and move into it" does, moves first), removals, then
//! renames (deepest first), then model
//! files. Each overwritten or deleted file is copied to the journal first. Afterwards the tree is
//! refreshed from what was written, which gives the patch for the target's other Studios.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstObject, CstObjectProp, CstRootNode};
use rbx_dom_weak::WeakDom;
use rbx_dom_weak::types::{Attributes, Color3, Ref, UniqueId, Variant, VariantType};
use rbx_reflection::{DataType, PropertyKind, PropertySerialization, Scriptability};
use serde_json::{Map, Value, json};

use crate::diff::child_ids;
use crate::dom::is_reference_attribute;
use crate::journal::Journal;
use crate::project::parse_json;
use crate::props::Props;
use crate::snapshot::{Dialect, Node, built_in, built_in_init, enum_item, from_dom};
use crate::watch::fingerprint;
use crate::{ID_ATTRIBUTE, Id, Patch, Tree, dom, value};

/// One change a Studio made to a synced instance (the bridge's `changes`, see docs/sync.md).
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// A script's new Source.
    Source {
        id: Id,
        source: String,
    },
    Name {
        id: Id,
        name: String,
    },
    /// An rbxm of a copy of the instance alone, holding its properties, attributes and tags; None
    /// when Studio could not copy it.
    Properties {
        id: Id,
        model: Option<Vec<u8>>,
    },
    /// A service's own properties Studio changed, as a project file writes them (bridge 25): Studio
    /// cannot copy a service, so they come as the JSON a patch's `properties` carries, read against
    /// the service's class. Its attributes and tags come apart, as `Properties` on a stand-in.
    ServiceProperties {
        id: Id,
        properties: Map<String, Value>,
    },
    /// A new subtree under `parent`, as an rbxm with one root. `holds` when synced instances moved
    /// into it (Ctrl+G) and move on their own once it has an id: it becomes a directory they can
    /// move into.
    Added {
        parent: Id,
        model: Vec<u8>,
        holds: bool,
    },
    Removed {
        id: Id,
    },
    /// The instance now under `parent`; `model` is its subtree, written new when its files cannot
    /// simply move.
    Moved {
        id: Id,
        parent: Id,
        model: Vec<u8>,
    },
    /// Reference properties Studio changed (PrimaryPart, WeldConstraint.Part0, ObjectValue.Value)
    /// and what each points at now. Studio's copy of an instance alone loses its references, so they
    /// come apart (bridge 20). A binary model file keeps those between its own instances; any other
    /// goes as Rojo's `Rojo_Target_<Property>` and `Rojo_Id` attributes (see `Plan::refs`).
    Refs {
        id: Id,
        refs: Vec<(String, RefTarget)>,
    },
    /// The instance moved where the files do not own new instances (under `$ignoreUnknownInstances`,
    /// or under an instance that is not synced): it left sync, and its files stay.
    Left {
        id: Id,
    },
}

/// What a reference property points at, as the bridge sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefTarget {
    Nil,
    Synced(Id),
    /// An instance the files do not hold.
    Unsynced,
}

impl Change {
    /// A change as the bridge sends it: `{ "kind", "id" | "parent", ... }`, models base64.
    pub fn from_json(value: &Value) -> Result<Change, String> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("a change needs \"{key}\""))
        };
        let model = |key: &str| -> Result<Option<Vec<u8>>, String> {
            match value.get(key).and_then(Value::as_str) {
                Some(b64) => base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map(Some)
                    .map_err(|e| format!("\"{key}\" is not base64: {e}")),
                None => Ok(None),
            }
        };
        let needed = |key: &str| model(key)?.ok_or_else(|| format!("a change needs \"{key}\""));
        // `{ "name", "target": id }`, `{ "name", "unsynced": true }`, or `{ "name" }` for nil.
        let refs = || -> Result<Vec<(String, RefTarget)>, String> {
            let refs = value.get("refs").and_then(Value::as_array).ok_or("a change needs \"refs\"")?;
            let one = |r: &Value| -> Result<(String, RefTarget), String> {
                let name = r.get("name").and_then(Value::as_str).ok_or("each ref needs a \"name\"")?;
                let target = match (r.get("target").and_then(Value::as_str), r.get("unsynced")) {
                    (Some(id), _) => RefTarget::Synced(id.to_string()),
                    (None, Some(Value::Bool(true))) => RefTarget::Unsynced,
                    _ => RefTarget::Nil,
                };
                Ok((name.to_string(), target))
            };
            refs.iter().map(one).collect()
        };
        let holds = value.get("holds").and_then(Value::as_bool).unwrap_or(false);
        Ok(match value.get("kind").and_then(Value::as_str) {
            Some("source") => Change::Source { id: text("id")?, source: text("source")? },
            Some("name") => Change::Name { id: text("id")?, name: text("name")? },
            // Luau encodes an empty table as [], so an empty list is no properties.
            Some("properties") if value.get("properties").is_some() => {
                let properties = match value.get("properties") {
                    Some(Value::Object(properties)) => properties.clone(),
                    Some(Value::Array(empty)) if empty.is_empty() => Map::new(),
                    _ => return Err("\"properties\" must be an object".into()),
                };
                Change::ServiceProperties { id: text("id")?, properties }
            }
            Some("properties") => Change::Properties { id: text("id")?, model: model("model")? },
            Some("added") => Change::Added { parent: text("parent")?, model: needed("model")?, holds },
            Some("removed") => Change::Removed { id: text("id")? },
            Some("moved") => Change::Moved { id: text("id")?, parent: text("parent")?, model: needed("model")? },
            Some("refs") => Change::Refs { id: text("id")?, refs: refs()? },
            Some("left") => Change::Left { id: text("id")? },
            other => return Err(format!("unknown change kind {other:?}")),
        })
    }

    /// The instance the change is about; for an addition, its new parent.
    pub fn id(&self) -> &str {
        match self {
            Change::Source { id, .. }
            | Change::Name { id, .. }
            | Change::Properties { id, .. }
            | Change::ServiceProperties { id, .. }
            | Change::Removed { id }
            | Change::Moved { id, .. }
            | Change::Refs { id, .. }
            | Change::Left { id } => id,
            Change::Added { parent, .. } => parent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    Wrote,
    Created,
    Deleted,
    Moved { from: PathBuf },
}

/// A file or directory writeback changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    pub action: FileAction,
}

/// A change, or part of one, that was not written, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The instance's path in the place ("Workspace/Baseplate"), or the file that failed.
    pub instance: String,
    pub reason: String,
}

/// New ids per change (by index), in the order of its model's instances.
pub type Adopted = Vec<(usize, Vec<Option<Id>>)>;

/// What [`Tree::write_back`] did.
#[derive(Debug, Default)]
pub struct WriteBack {
    /// The tree's change, for the target's other Studios; None when no file changed.
    pub patch: Option<Patch>,
    /// (old id, new id) for renamed and moved instances and everything in them, so the Studio
    /// that made the change keeps its map.
    pub remap: Vec<(Id, Id)>,
    /// For each Added or Moved change (by index) that brought new instances: their ids, in the
    /// order of its model's instances (depth first, parents before children); None for one that
    /// is not synced.
    pub adopted: Adopted,
    pub files: Vec<FileChange>,
    pub skipped: Vec<Skipped>,
    /// Changes refused because a project file declares the instance or the property, or it is
    /// roblox-ts output, which come back with every edit there (a lighting plugin, a script's
    /// loop): the host logs each once per Studio session, but tells an agent's call every time.
    pub declared: Vec<Skipped>,
    /// Unwritten changes that can only stay in Studio. Retrying them cannot help.
    pub studio_only: Vec<usize>,
    /// The changes (by index) not written whole: refused, or with something left out. A file that
    /// failed belongs to no one change, so then every change counts. Studio keeps such an edit
    /// until its files write that instance (see `opened` in Sync.luau), so closing never loses it.
    pub unwritten: Vec<usize>,
}

impl WriteBack {
    /// The answer to the bridge that sent the changes: `{ revision, remap, adopted, skipped,
    /// unwritten, studioOnly }`, changes counted from 1.
    pub fn reply(&self) -> Value {
        let skipped = self.skipped.iter().chain(&self.declared);
        json!({
            "revision": self.patch.as_ref().map(|p| p.revision),
            "remap": self.remap.iter().map(|(old, new)| json!([old, new])).collect::<Vec<_>>(),
            "adopted": self.adopted.iter().map(|(change, ids)| json!({ "change": change + 1, "ids": ids })).collect::<Vec<_>>(),
            "skipped": skipped.map(|s| format!("{}: {}", s.instance, s.reason)).collect::<Vec<_>>(),
            "unwritten": self.unwritten.iter().map(|change| change + 1).collect::<Vec<_>>(),
            "studioOnly": self.studio_only.iter().map(|change| change + 1).collect::<Vec<_>>(),
        })
    }
}

impl Tree {
    /// Write a Studio's changes to files, journaling what they overwrite or delete in `journal`
    /// (a folder for this target), calling `before_write` with each path just before it changes,
    /// then refresh the tree from them. Changes that cannot be written are listed in `skipped`.
    pub fn write_back(
        &mut self,
        changes: &[Change],
        journal: Option<&Path>,
        before_write: &dyn Fn(&Path),
    ) -> WriteBack {
        self.back(changes, journal, before_write, false)
    }

    /// What [`Tree::write_back`] would do with `changes`, writing nothing: the files it would
    /// change and what it would leave out, and why. The tree stays as it is, so `patch`, `remap`
    /// and `adopted` stay empty.
    pub fn plan_back(&mut self, changes: &[Change]) -> WriteBack {
        self.back(changes, None, &|_| {}, true)
    }

    /// `write_back`, or with `dry` its plan alone (see `plan_back`).
    fn back(
        &mut self,
        changes: &[Change],
        journal: Option<&Path>,
        before_write: &dyn Fn(&Path),
        dry: bool,
    ) -> WriteBack {
        let mut plan = Plan::new(self);
        let mut unwritten = Vec::new();
        let mut studio_only = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            let before = plan.skipped.len() + plan.in_project.len();
            plan.retry = false;
            plan.change(index, change);
            if plan.skipped.len() + plan.in_project.len() > before {
                unwritten.push(index);
                if !plan.retry {
                    studio_only.push(index);
                }
            }
        }
        let refused = plan.skipped.len();
        plan.retry = false;
        let ops = plan.finish();
        let Plan { follows, siblings, mut skipped, in_project: declared, forgotten, mut retry, .. } = plan;
        let base = self.project_file.parent().unwrap_or(Path::new("")).to_path_buf();
        let mut run = Run {
            journal: journal.filter(|_| !dry).map(|root| Journal::new(root, &base)),
            base,
            before: before_write,
            vfs: &self.vfs,
            dry,
            written_text: HashMap::new(),
            moves: Vec::new(),
            files: Vec::new(),
            touched: Vec::new(),
            rewritten: std::mem::take(&mut self.rewritten),
        };
        for op in ops {
            if let Err((path, error)) = run.run(op) {
                retry = true;
                skipped.push(Skipped { instance: shown(&run.base, &path), reason: error });
            }
        }
        if skipped.len() > refused {
            // Model serialization and disk errors have no single change index. A format
            // omission alone cannot make a retryable change succeed, or the reverse.
            if retry {
                studio_only.clear();
            } else {
                studio_only.extend((0..changes.len()).filter(|i| unwritten.binary_search(i).is_err()));
                studio_only.sort_unstable();
            }
            unwritten = (0..changes.len()).collect();
        }
        let Run { journal, files, touched, rewritten, .. } = run;
        self.rewritten = rewritten;
        if dry {
            let (patch, remap, adopted) = (None, Vec::new(), Vec::new());
            return WriteBack { patch, remap, adopted, files, skipped, declared, studio_only, unwritten };
        }
        self.formers.extend(forgotten);
        let past = self.formers.len().saturating_sub(FORMERS_KEPT);
        self.formers.drain(..past);
        if let Some(journal) = journal {
            journal.finish();
        }
        let patch = if touched.is_empty() { None } else { self.refresh(&touched) };
        let (remap, adopted) = self.follow(follows, siblings);
        WriteBack { patch, remap, adopted, files, skipped, declared, studio_only, unwritten }
    }

    /// Find where renamed, moved and added instances ended up in the refreshed tree, and where the
    /// siblings they left or joined did: an id counts same-named siblings before it, so renaming,
    /// removing or moving one `Part` renumbers the `Part`s after it, and the Studio that made the
    /// change gets their new ids too.
    fn follow(&self, follows: Vec<Follow>, siblings: BTreeMap<Id, Siblings>) -> (Vec<(Id, Id)>, Adopted) {
        let (mut moved, added): (Vec<Follow>, Vec<Follow>) =
            follows.into_iter().partition(|f| matches!(f, Follow::Moved { .. }));
        moved.sort_by_key(|f| match f {
            Follow::Moved { depth, .. } => *depth,
            Follow::Added { .. } => 0,
        });
        let mut remap: HashMap<Id, Id> = HashMap::new();
        let mut pairs = Vec::new();
        // New ids of what arrived under a parent, which no sibling there had before.
        let mut arrived: HashSet<Id> = HashSet::new();
        let translate = |remap: &HashMap<Id, Id>, id: &Id| remap.get(id).cloned().unwrap_or_else(|| id.clone());
        // Consume each arrival once, even when several siblings have the same name and class.
        let mut arrivals = HashMap::new();
        let mut take_new = |parent: Id, name: &str, class: &str, before: &HashSet<Id>| {
            let node = self.node(&parent)?;
            let children = arrivals.entry(parent).or_insert_with_key(|id| Children::new(node, id, before));
            children.take(name, class)
        };
        for follow in moved {
            let Follow::Moved { old, old_id, parent, name, class, before, .. } = follow else { continue };
            let parent = translate(&remap, &parent);
            let Some((new, new_id)) = take_new(parent, &name, &class, &before) else { continue };
            arrived.insert(new_id.clone());
            let mut found = Vec::new();
            match_nodes(&old, &old_id, new, &new_id, &mut found);
            for (old, new) in found {
                remap.insert(old.clone(), new.clone());
                pairs.push((old, new));
            }
        }
        let mut adopted = Vec::new();
        for follow in added {
            let Follow::Added { change, parent, shape, before } = follow else { continue };
            let parent = translate(&remap, &parent);
            let found = take_new(parent, &shape.name, &shape.class, &before);
            arrived.extend(found.as_ref().map(|(_, id)| id.clone()));
            let mut ids = Vec::new();
            adopt(&shape, found, &mut ids);
            adopted.push((change, ids));
        }
        for (parent, Siblings { old, gone }) in siblings {
            let now = translate(&remap, &parent);
            let Some(new) = self.node(&now) else { continue };
            let mut stayed = Children::new(new, &now, &arrived);
            for (child, id) in old.children.iter().zip(child_ids(&parent, &old.children)) {
                if gone.contains(&id) || remap.contains_key(&id) {
                    continue;
                }
                let Some((after, new_id)) = stayed.take(&child.name, &child.class) else { continue };
                // The same id: its subtree's ids did not change either.
                if id == new_id {
                    continue;
                }
                let mut found = Vec::new();
                match_nodes(child, &id, after, &new_id, &mut found);
                for (old, new) in found {
                    if !remap.contains_key(&old) {
                        remap.insert(old.clone(), new.clone());
                        pairs.push((old, new));
                    }
                }
            }
        }
        (pairs, adopted)
    }
}

type ByName<'a> = HashMap<&'a str, VecDeque<(&'a Node, Id)>>;

/// Match siblings in file order without rescanning a whole model for each child.
#[derive(Default)]
struct Children<'a> {
    by_class: HashMap<&'a str, ByName<'a>>,
}

impl<'a> Children<'a> {
    fn new(node: &'a Node, id: &str, skip: &HashSet<Id>) -> Self {
        let mut children = Self::default();
        for (child, id) in node.children.iter().zip(child_ids(id, &node.children)) {
            if !skip.contains(&id) {
                let names = children.by_class.entry(&child.class).or_default();
                names.entry(&child.name).or_default().push_back((child, id));
            }
        }
        children
    }

    fn take(&mut self, name: &str, class: &str) -> Option<(&'a Node, Id)> {
        self.by_class.get_mut(class)?.get_mut(name)?.pop_front()
    }
}

/// The ids of `node` (the instance `id`) and everything in it.
fn replaced(node: &Node, id: &str, out: &mut HashSet<Id>) {
    out.insert(id.to_string());
    for (child, child_id) in node.children.iter().zip(child_ids(id, &node.children)) {
        replaced(child, &child_id, out);
    }
}

/// Pairs the ids of an instance before and after a rename or move, children matched by name and
/// class in order.
fn match_nodes(old: &Node, old_id: &str, new: &Node, new_id: &str, out: &mut Vec<(Id, Id)>) {
    if old_id != new_id {
        out.push((old_id.to_string(), new_id.to_string()));
    }
    let mut children = Children::new(new, new_id, &HashSet::new());
    for (child, child_id) in old.children.iter().zip(child_ids(old_id, &old.children)) {
        if let Some((new_child, id)) = children.take(&child.name, &child.class) {
            match_nodes(child, &child_id, new_child, &id, out);
        }
    }
}

/// A Studio model's instances by name and class, as the bridge lists them.
struct Shape {
    name: String,
    class: String,
    children: Vec<Shape>,
}

fn shape(dom: &WeakDom, r: Ref) -> Shape {
    let instance = dom.get_by_ref(r).expect("children exist");
    Shape {
        name: instance.name.clone(),
        class: instance.class.to_string(),
        children: instance.children().iter().map(|c| shape(dom, *c)).collect(),
    }
}

/// The ids of a shape's instances, depth first, matched to the node children by name and class.
fn adopt(shape: &Shape, found: Option<(&Node, Id)>, out: &mut Vec<Option<Id>>) {
    let mut children = found.as_ref().map(|(node, id)| Children::new(node, id, &HashSet::new())).unwrap_or_default();
    out.push(found.map(|(_, id)| id));
    for child in &shape.children {
        adopt(child, children.take(&child.name, &child.class), out);
    }
}

/// How many deleted layouts writeback remembers (see `Former`).
pub(crate) const FORMERS_KEPT: usize = 4096;

/// How a deleted instance was laid out when that differs from what writeback makes by default, so
/// an instance added back with the same name and class (an undo, a cut and paste) gets it again.
pub(crate) struct Former {
    dir: PathBuf,
    name: String,
    class: String,
    form: Form,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// A script in a `.lua` file.
    Lua,
    /// A directory.
    Dir,
    /// An XML model file.
    Xml,
}

/// The `Former` of `node`, deleted from `path` (a directory when `dir`), if it needs one.
fn former_of(node: &Node, path: &Path, dir: bool) -> Option<Former> {
    let ext = path.extension().and_then(|ext| ext.to_str());
    let form = match (dir, ext) {
        (true, _) => Form::Dir,
        (false, Some("lua")) => Form::Lua,
        (false, Some("rbxmx")) => Form::Xml,
        _ => return None,
    };
    let (name, class) = (node.name.clone(), node.class.clone());
    Some(Former { dir: path.parent()?.to_path_buf(), name, class, form })
}

/// Where an instance's content lives.
enum Where {
    /// A file that is the whole instance: a script or a data file.
    File(PathBuf),
    /// A directory: a Folder, or a script or table with an init file (the node's owner).
    Dir(PathBuf),
    /// Inside a model file (or its root), which is rewritten whole.
    Model { file: PathBuf, root: Id },
    /// Declared by a project file with no `$path`: its properties live there.
    Project,
}

enum Op {
    Write {
        path: PathBuf,
        bytes: Vec<u8>,
    },
    MakeDir {
        path: PathBuf,
    },
    Delete {
        path: PathBuf,
    },
    /// Move `from` to `dir/name`, both seen through the moves done before it; without `dir`, a
    /// rename in the folder `from` is in by then, which a move of this batch may have changed.
    Move {
        from: PathBuf,
        dir: Option<PathBuf>,
        name: String,
    },
}

/// Edits to one model file, applied to its tree when it is rewritten.
#[derive(Default)]
struct ModelEdit {
    root: Id,
    props: HashMap<Id, Vec<(String, Option<Variant>)>>,
    /// Reference properties set to another instance of the file (by its file index), or to nil.
    refs: HashMap<Id, Vec<(String, Option<u32>)>>,
    /// Rojo's reference attributes set (or with None removed), after `props`.
    attributes: HashMap<Id, Vec<(String, Option<String>)>>,
    sources: HashMap<Id, String>,
    names: HashMap<Id, String>,
    removed: HashSet<Id>,
    /// New children by parent, each with the id it had when it moved here from elsewhere in the
    /// file: the batch's edits to it and what is in it name those ids.
    added: HashMap<Id, Vec<(Node, Option<Id>)>>,
    /// The first file index no instance of the file has, once one was handed out.
    next: Option<u32>,
}

/// A parent a change takes children from or gives children to, as it was, and the ids of the
/// children taken: the ids of the same-named siblings after one taken shift.
struct Siblings {
    old: Arc<Node>,
    gone: HashSet<Id>,
}

/// What to look up in the refreshed tree.
enum Follow {
    /// A renamed or moved instance: its node before, and where to find it now.
    Moved { old: Arc<Node>, old_id: Id, parent: Id, name: String, class: String, before: Rc<HashSet<Id>>, depth: usize },
    /// The instances an Added (or Moved) change brought, under `parent`.
    Added { change: usize, parent: Id, shape: Shape, before: Rc<HashSet<Id>> },
}

/// Why nothing is written to roblox-ts output (`Tree::is_compiled`), shown beside its folder.
const COMPILED: &str = "roblox-ts compiles this folder from the .ts sources, and rbxtsc overwrites what is written \
                        there; edit the .ts sources instead";

/// Why a reference of an instance written new where it moved is not written.
const REPLACED: &str = "it moved where its files are written new from Studio's copy, which keeps no references to \
                        other instances; set them again";

/// Why a `Left` change is not written.
const LEFT: &str = "it moved where the files do not own new instances (under $ignoreUnknownInstances, or under an \
                    instance that is not synced), so it stays in Studio only, as in Rojo, and its files stay";

const CONTENT: usize = 0;
const ADD: usize = 1;
const MOVE: usize = 2;
const REMOVE: usize = 3;

/// Keep Studio must retry a failed write, but can finish when the file format or
/// project cannot represent an edit. Keep that distinction independent of the warning.
enum Refusal {
    Retry(String),
    StudioOnly(String),
    Declared(String),
}

impl From<String> for Refusal {
    fn from(reason: String) -> Self {
        Self::Retry(reason)
    }
}

impl From<&str> for Refusal {
    fn from(reason: &str) -> Self {
        Self::Retry(reason.into())
    }
}

impl Refusal {
    fn context(self, prefix: String) -> Self {
        match self {
            Self::Retry(reason) => Self::Retry(prefix + &reason),
            Self::StudioOnly(reason) => Self::StudioOnly(prefix + &reason),
            Self::Declared(reason) => Self::Declared(prefix + &reason),
        }
    }
}

struct Plan<'a> {
    tree: &'a Tree,
    base: PathBuf,
    phases: [Vec<Op>; 4],
    /// Renames, with the depth of what they rename, done deepest first.
    renames: Vec<(usize, Op)>,
    models: BTreeMap<PathBuf, ModelEdit>,
    deleted: HashSet<PathBuf>,
    /// New paths this batch makes (lowercase), so two new siblings cannot take the same file.
    claimed: HashSet<String>,
    written: HashSet<PathBuf>,
    converted: HashMap<Id, PathBuf>,
    follows: Vec<Follow>,
    siblings: BTreeMap<Id, Siblings>,
    skipped: Vec<Skipped>,
    /// At least one part of the current change failed for a reason a retry could fix.
    retry: bool,
    /// Refusals that come back with every edit there (see `WriteBack::declared`): a project file
    /// declares it, or it is roblox-ts output.
    in_project: Vec<Skipped>,
    /// How what this batch deletes was laid out (see `Former`).
    forgotten: Vec<Former>,
    /// Instances written new from Studio's copy where they moved, and what is in them.
    replaced: HashSet<Id>,
    /// Meta files moved with their instance's file. Whether one is there to move is known only
    /// once the batch is planned: a later change may write it new, or delete it.
    metas: HashSet<PathBuf>,
    /// The `Rojo_Id`s this batch gives instances, by id.
    new_ids: HashMap<Id, String>,
    /// Each parent's child ids in the tree as it is (see `Plan::child_set`).
    child_sets: HashMap<Id, Rc<HashSet<Id>>>,
    /// What went into `claimed`, `written` and `converted`, in order, so `back_to` can take an
    /// addition's out without a copy of them for each.
    inserted: Vec<Inserted>,
    /// Whether each folder looked at holds scripts, all `.lua` (see `Plan::lua_in`).
    lua_dirs: HashMap<PathBuf, Option<bool>>,
}

enum Inserted {
    Claimed(String),
    Written(PathBuf),
    Converted(Id),
}

/// How far a [`Plan`] had got, to take back an addition that fails halfway: a change is written
/// whole or not at all.
struct Mark {
    phases: [usize; 4],
    inserted: usize,
    skipped: usize,
}

impl<'a> Plan<'a> {
    fn new(tree: &'a Tree) -> Plan<'a> {
        Plan {
            tree,
            base: tree.project_file.parent().unwrap_or(Path::new("")).to_path_buf(),
            phases: Default::default(),
            renames: Vec::new(),
            models: BTreeMap::new(),
            deleted: HashSet::new(),
            claimed: HashSet::new(),
            written: HashSet::new(),
            converted: HashMap::new(),
            follows: Vec::new(),
            siblings: BTreeMap::new(),
            skipped: Vec::new(),
            retry: false,
            in_project: Vec::new(),
            forgotten: Vec::new(),
            metas: HashSet::new(),
            replaced: HashSet::new(),
            new_ids: HashMap::new(),
            child_sets: HashMap::new(),
            inserted: Vec::new(),
            lua_dirs: HashMap::new(),
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            phases: std::array::from_fn(|i| self.phases[i].len()),
            inserted: self.inserted.len(),
            skipped: self.skipped.len(),
        }
    }

    fn back_to(&mut self, mark: Mark) {
        for (phase, len) in self.phases.iter_mut().zip(mark.phases) {
            phase.truncate(len);
        }
        for inserted in self.inserted.drain(mark.inserted..) {
            match inserted {
                Inserted::Claimed(key) => drop(self.claimed.remove(&key)),
                Inserted::Written(path) => drop(self.written.remove(&path)),
                Inserted::Converted(id) => drop(self.converted.remove(&id)),
            }
        }
        self.skipped.truncate(mark.skipped);
    }

    /// The ids of `parent`'s children in the tree as it is, worked out once per parent: a paste of
    /// many instances notes them for each.
    fn child_set(&mut self, parent: &str) -> Rc<HashSet<Id>> {
        let tree = self.tree;
        let set = self.child_sets.entry(parent.to_string()).or_insert_with(|| {
            let ids = tree.node(parent).map(|n| child_ids(parent, &n.children)).unwrap_or_default();
            Rc::new(ids.into_iter().collect())
        });
        set.clone()
    }

    /// Note that a change takes `gone` from `parent`'s children, or gives it one (`gone` None).
    fn shifts(&mut self, parent: &str, gone: Option<&str>) {
        let Some(old) = self.tree.shared(parent) else { return };
        let siblings =
            self.siblings.entry(parent.to_string()).or_insert_with(|| Siblings { old, gone: HashSet::new() });
        siblings.gone.extend(gone.map(str::to_string));
    }

    fn shown(&self, path: &Path) -> String {
        shown(&self.base, path)
    }

    fn push(&mut self, phase: usize, op: Op) {
        match &op {
            Op::Write { path, .. } => self.wrote(path.clone()),
            Op::Delete { path } => drop(self.deleted.insert(path.clone())),
            _ => {}
        }
        self.phases[phase].push(op);
    }

    fn wrote(&mut self, path: PathBuf) {
        if !self.written.contains(&path) {
            self.written.insert(path.clone());
            self.inserted.push(Inserted::Written(path));
        }
    }

    fn skip(&mut self, instance: String, reason: String) {
        self.skipped.push(Skipped { instance, reason });
    }

    fn refuse(&mut self, instance: String, refusal: Refusal) {
        match refusal {
            Refusal::Retry(reason) => {
                self.retry = true;
                self.skip(instance, reason);
            }
            Refusal::StudioOnly(reason) => self.skip(instance, reason),
            Refusal::Declared(reason) => {
                // One line for the compiled folder, however many instances an edit touches.
                let out = self.tree.compiled.as_deref().filter(|_| reason == COMPILED);
                let instance = out.map_or(instance, |out| self.shown(out));
                self.in_project.push(Skipped { instance, reason });
            }
        }
    }

    /// Plan one change, recording refusals in `skipped` or `in_project`.
    fn change(&mut self, index: usize, change: &Change) {
        // An addition is checked for what it adds (see `added`).
        let left = match change {
            Change::Added { .. } | Change::Left { .. } => Ok(()),
            _ => self.left(change.id()),
        };
        let result = left.and_then(|()| match change {
            // Written new from Studio's copy where it moved, which holds these as Studio has them.
            Change::Source { id, .. } | Change::Name { id, .. } | Change::Properties { id, .. }
                if self.replaced.contains(id) =>
            {
                Ok(())
            }
            Change::Refs { id, .. } if self.replaced.contains(id) => Err(REPLACED.into()),
            Change::Source { id, source } => self.source(id, source),
            Change::Name { id, name } => self.name(id, name),
            Change::Properties { id, model } => self.properties(id, model.as_deref()),
            Change::ServiceProperties { id, properties } => self.service_properties(id, properties),
            Change::Added { parent, model, holds } => self.added(index, parent, model, *holds),
            Change::Removed { id } => self.removed(id),
            Change::Moved { id, parent, model } => self.moved(index, id, parent, model),
            Change::Refs { id, refs } => self.refs(id, refs),
            Change::Left { .. } => Err(Refusal::StudioOnly(LEFT.into())),
        });
        if let Err(reason) = result {
            let at = match self.tree.instance_path(change.id()) {
                // The root has no path below itself, so it goes by its name.
                Some(path) if path.is_empty() => self.tree.root.name.clone(),
                Some(path) => path,
                None => change.id().to_string(),
            };
            let instance = match change {
                Change::Added { model, .. } => match read_model(model) {
                    Ok(dom) => format!("{at}/{}", dom.get_by_ref(dom.root().children()[0]).map_or("", |i| &i.name)),
                    Err(_) => at,
                },
                _ => at,
            };
            self.refuse(instance, reason);
        }
    }

    /// The node and where its content lives.
    fn locate(&self, id: &str) -> Result<(&'a Node, Where), Refusal> {
        let tree = self.tree;
        let node = tree.node(id).ok_or("Hangar no longer has this instance")?;
        let owner = node.owner.as_deref().ok_or("it comes from no file")?.to_path_buf();
        if tree.is_compiled(&owner) {
            return Err(Refusal::Declared(COMPILED.into()));
        }
        let name = file_name(&owner);
        let place = if crate::is_project_file(&name) {
            Where::Project
        } else if !owner.exists() {
            let shown = self.shown(&owner);
            return Err(Refusal::Retry(match node.declared {
                true => format!(
                    "the folder {shown} does not exist; create it ({} maps {} there)",
                    self.shown(&tree.project_file),
                    node.name
                ),
                false => format!("{shown} no longer exists"),
            }));
        } else if owner.is_dir() {
            Where::Dir(owner)
        } else if node.init {
            Where::Dir(owner.parent().unwrap_or(Path::new("")).to_path_buf())
        } else if is_model_file(&name) {
            let mut root = id.to_string();
            while let Some(parent) = tree.parent_id(&root)
                && tree.node(parent).is_some_and(|p| p.owner.as_deref() == Some(owner.as_path()))
            {
                root = parent.to_string();
            }
            Where::Model { file: owner, root }
        } else {
            Where::File(owner)
        };
        Ok((node, place))
    }

    /// Refused when the project leaves the instance `id` to Studio (see `Syncback`): by its path,
    /// name or class, or by the file or directory it comes from.
    fn left(&self, id: &str) -> Result<(), Refusal> {
        let tree = self.tree;
        let Some(node) = tree.node(id).filter(|_| !tree.syncback.is_empty()) else { return Ok(()) };
        let path = tree.instance_path(id).unwrap_or_default();
        self.left_at(&path, &node.name, &node.class)?;
        match node.owner.as_deref().and_then(|file| self.file_left(file)) {
            Some(why) => Err(Refusal::Declared(why)),
            None => Ok(()),
        }
    }

    /// Refused when the project leaves an instance at `path` in the place, named `name`, of
    /// `class`, to Studio.
    fn left_at(&self, path: &str, name: &str, class: &str) -> Result<(), Refusal> {
        match self.tree.syncback.instance(path, name, class) {
            Some(why) => Err(Refusal::Declared(why)),
            None => Ok(()),
        }
    }

    /// Why the project leaves the file or directory `path` as it is, if it does.
    fn file_left(&self, path: &Path) -> Option<String> {
        self.tree.syncback.file(path.strip_prefix(&self.base).unwrap_or(path))
    }

    /// The place path of a child named `name` of the instance `parent`.
    fn child_path(&self, parent: &str, name: &str) -> String {
        match self.tree.instance_path(parent).unwrap_or_default() {
            path if path.is_empty() => path_name(name),
            path => format!("{path}/{}", path_name(name)),
        }
    }

    /// Takes what the project leaves to Studio out of a new subtree from `r` (at `path` in the
    /// place): instances it leaves, with what is in them, and properties.
    fn prune(&self, dom: &mut WeakDom, r: Ref, path: &str) {
        let rules = &self.tree.syncback;
        if rules.is_empty() {
            return;
        }
        let Some(instance) = dom.get_by_ref_mut(r) else { return };
        let class = instance.class.to_string();
        instance.properties.retain(|key, _| !rules.property(&class, key));
        for child in dom.get_by_ref(r).map(|i| i.children().to_vec()).unwrap_or_default() {
            let Some(instance) = dom.get_by_ref(child) else { continue };
            let at = format!("{path}/{}", path_name(&instance.name));
            match rules.instance(&at, &instance.name, &instance.class) {
                Some(_) => dom.destroy(child),
                None => self.prune(dom, child, &at),
            }
        }
    }

    /// Refused when the project's `globIgnorePaths` leave out `path`, where this batch would put a
    /// file or folder: it would not read back, and its instance would drop out of the tree.
    fn read_back(&self, path: &Path) -> Result<(), Refusal> {
        match self.tree.ignores(path) {
            true => Err(Refusal::StudioOnly(format!(
                "{} would match the project's globIgnorePaths, so it would not read back; it stays in Studio",
                self.shown(path)
            ))),
            false => Ok(()),
        }
    }

    /// Claims the path a new instance is written at (see `claim`). Where the project leaves that
    /// path to Studio, the addition is refused when the instance is its root, and the instance is
    /// left out (false) when it is inside it. A path `globIgnorePaths` leave out refuses the
    /// addition (see `read_back`).
    fn claim_new(&mut self, path: &Path, root: bool) -> Result<bool, Refusal> {
        self.read_back(path)?;
        match self.file_left(path) {
            Some(why) if root => Err(Refusal::Declared(why)),
            Some(_) => Ok(false),
            None => {
                self.claim(path)?;
                Ok(true)
            }
        }
    }

    fn model(&mut self, file: &Path, root: &str) -> &mut ModelEdit {
        self.models
            .entry(file.to_path_buf())
            .or_insert_with(|| ModelEdit { root: root.to_string(), ..Default::default() })
    }

    fn declared(&self) -> Refusal {
        Refusal::Declared(format!("it is declared in {}; change it there", self.shown(&self.tree.project_file)))
    }

    fn set_there(&self, key: &str) -> Refusal {
        Refusal::Declared(format!("its {key} is set in {}; change it there", self.shown(&self.tree.project_file)))
    }

    fn source(&mut self, id: &str, source: &str) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        if !is_script(&node.class) {
            return Err("it is not a script".into());
        }
        if self.tree.syncback.property(&node.class, "Source") {
            return Err(ignored("Source"));
        }
        match place {
            Where::Model { file, root } => drop(self.model(&file, &root).sources.insert(id.into(), source.into())),
            Where::Project => return Err(self.declared()),
            Where::File(_) | Where::Dir(_) => {
                let file = node.owner.as_deref().expect("located").to_path_buf();
                if !is_lua(&file) {
                    return Err(Refusal::StudioOnly(format!(
                        "its source is made from {}, which is not a script file",
                        self.shown(&file)
                    )));
                }
                self.push(CONTENT, Op::Write { path: file, bytes: source.as_bytes().to_vec() });
            }
        }
        Ok(())
    }

    fn properties(&mut self, id: &str, model: Option<&[u8]>) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        // A service's own properties without their values: a bridge older than 25, or values it
        // cannot write as JSON.
        let Some(model) = model else {
            return Err(match &place {
                Where::Project => self.declared(),
                Where::Dir(dir) if value::is_service(&node.class) => Refusal::StudioOnly(format!(
                    "Studio did not send this service's properties (Hangar bridge 25 sends those it can); \
                     set them in {}",
                    self.shown(&dir_meta(node, dir))
                )),
                _ => "Studio could not copy its properties".into(),
            });
        };
        let dom = read_model(model)?;
        let copy = dom.get_by_ref(dom.root().children()[0]).expect("read_model checks");
        // A service's attributes and tags come on a stand-in Folder: Studio cannot copy a service.
        let stand_in = value::is_service(&node.class) && copy.class == "Folder";
        if copy.class != node.class.as_str() && !stand_in {
            return Err(Refusal::Retry(format!("it is a {} in Studio but a {} in files", copy.class, node.class)));
        }
        let props = copy.properties.iter().map(|(k, v)| (k.as_str(), v));
        let changes = changed(node, props.filter(|(k, _)| !stand_in || matches!(*k, "Attributes" | "Tags")));
        self.write_properties(id, node, place, changes)
    }

    /// A service's own properties, as the bridge sends them (see `Change::ServiceProperties`): read
    /// as a project file's, then written where its properties live, as an instance's are: its
    /// `$path` folder's `init.meta.json`, or its node's `$properties` without one.
    fn service_properties(&mut self, id: &str, properties: &Map<String, Value>) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        if !value::is_service(&node.class) {
            return Err(Refusal::Retry(format!(
                "only a service's properties come as values; this is a {}",
                node.class
            )));
        }
        let at = self.tree.instance_path(id).unwrap_or_else(|| node.name.clone());
        let mut values = Vec::new();
        for (key, json) in properties {
            match value::property(&node.class, key, json) {
                Ok(value) => values.push((key.as_str(), value)),
                Err(error) => self.refuse(at.clone(), Refusal::StudioOnly(error)),
            }
        }
        let mut changes = changed(node, values.iter().map(|(key, value)| (*key, value)));
        // One with no known default counts once Studio has it and the files do not.
        for (key, value) in &values {
            let unknown = default(&node.class, key).is_none() && !node.props.contains_key(key);
            if unknown && written(&node.class, key, false) && !changes.iter().any(|(k, _)| k == key) {
                changes.push((key.to_string(), Some(value.clone())));
            }
        }
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        self.write_properties(id, node, place, changes)
    }

    /// Write `changes` of the instance `id` (`node`, its content at `place`), leaving out what the
    /// project's syncback rules leave to Studio and what its project file sets itself.
    fn write_properties(
        &mut self,
        id: &str,
        node: &Node,
        place: Where,
        mut changes: Vec<(String, Option<Variant>)>,
    ) -> Result<(), Refusal> {
        // Properties the project leaves to Studio are refused, the copy's others still written.
        let rules = &self.tree.syncback;
        let left: Vec<&str> =
            changes.iter().map(|(key, _)| key.as_str()).filter(|k| rules.property(&node.class, k)).collect();
        if !left.is_empty() {
            let refusal = ignored(&left.join(", "));
            changes.retain(|(key, _)| !rules.property(&node.class, key));
            if changes.is_empty() {
                return Err(refusal);
            }
            self.refuse(self.tree.instance_path(id).unwrap_or_else(|| node.name.clone()), refusal);
        }
        // A project override must not prevent the same copy's other properties reaching its $path.
        // A node without one keeps them all in the project file, which is edited (`project_node`).
        let in_project = matches!(place, Where::Project);
        if let Some((key, _)) = changes.iter().find(|(key, _)| !in_project && node.project_props.contains(key)) {
            let refusal = self.set_there(key);
            changes.retain(|(key, _)| !node.project_props.contains(key));
            if changes.is_empty() {
                return Err(refusal);
            }
            self.refuse(self.tree.instance_path(id).unwrap_or_else(|| node.name.clone()), refusal);
        }
        if changes.is_empty() {
            return Ok(());
        }
        match place {
            // After any earlier change of the batch to it: a service's properties and its stand-in.
            Where::Model { file, root } => self.model(&file, &root).props.entry(id.into()).or_default().extend(changes),
            Where::Project => self.project_node(id, node, changes)?,
            Where::File(path) if file_name(&path).ends_with(".txt") && changes.iter().all(|(k, _)| k == "Value") => {
                let text = match changes.into_iter().next() {
                    Some((_, Some(Variant::String(text)))) => text,
                    _ => String::new(),
                };
                self.push(CONTENT, Op::Write { path, bytes: text.into_bytes() });
            }
            Where::File(path) => {
                self.meta(id, meta_for(self.tree.dialect, node, &path), &node.class, false, changes)?
            }
            Where::Dir(dir) => {
                // A directory without an init script reads its init.meta.json as a Folder's unless
                // it names its class, as in Rojo, so a service's `$path` folder gets "className".
                let names_class = node.class != "Folder" && node.owner.as_deref() == Some(dir.as_path());
                self.meta(id, dir_meta(node, &dir), &node.class, names_class, changes)?
            }
        }
        Ok(())
    }

    /// Apply property changes to a meta file, keeping its other keys. `names_class` adds the
    /// class as "className" when the file holds properties and does not name one yet.
    fn meta(
        &mut self,
        id: &str,
        path: PathBuf,
        class: &str,
        names_class: bool,
        changes: Vec<(String, Option<Variant>)>,
    ) -> Result<(), String> {
        let mut map = self.read_meta(&path)?;
        let at = self.tree.instance_path(id).unwrap_or_default();
        for (key, value) in changes {
            if key == "Attributes" {
                let attributes = match &value {
                    Some(Variant::Attributes(a)) => self.attributes_json(&at, a),
                    _ => Map::new(),
                };
                put_attributes(&mut map, "properties", attributes);
                continue;
            }
            if key == "Tags" {
                map.remove("tags");
            }
            let properties = map.entry("properties").or_insert_with(|| json!({}));
            if !properties.is_object() {
                *properties = json!({});
            }
            let properties = properties.as_object_mut().expect("just made an object");
            properties.retain(|other, _| !holds_as(class, other, &key));
            match value.as_ref().map(|v| (v, json_value(class, &key, v))) {
                None => drop(properties.remove(&key)),
                Some((_, Some(json))) => drop(properties.insert(key, json)),
                Some((_, None)) => self
                    .skipped
                    .push(Skipped { instance: at.clone(), reason: format!("{key} cannot be written to a .meta.json") }),
            }
        }
        if map.get("properties").and_then(Value::as_object).is_some_and(Map::is_empty) {
            map.remove("properties");
        }
        if names_class && map.contains_key("properties") && !map.contains_key("className") {
            map.insert("className".into(), json!(class));
        }
        self.write_meta(path, map);
        Ok(())
    }

    /// Apply property changes to the project node that declares the instance `id` without `$path`:
    /// its `$properties`, its `$attributes` (where Rojo's reference attributes stay as the file
    /// has them) and Argon's `$tags` where it has them. The project file is edited in place, so
    /// its other keys, their order, its comments and its layout stay; each value written goes on
    /// one line. The root of a project another one mounts with `$path` is refused, as its node
    /// there sets it.
    fn project_node(&mut self, id: &str, node: &Node, changes: Vec<(String, Option<Variant>)>) -> Result<(), Refusal> {
        let file = node.owner.as_deref().expect("located").to_path_buf();
        let keys = self.project_keys(id, &file).ok_or_else(|| self.declared())?;
        let shown = self.shown(&file);
        let bytes = self.planned_bytes(&file).ok_or_else(|| format!("{shown} no longer exists"))?;
        let text = String::from_utf8(bytes).map_err(|_| format!("{shown} is not UTF-8"))?;
        let root = CstRootNode::parse(&text, &ParseOptions::default()).map_err(|e| format!("{shown}: {e}"))?;
        let mut found = root.object_value().and_then(|project| project.object_value("tree"));
        for key in &keys {
            found = found.and_then(|object| object.object_value(key));
        }
        let object = found.ok_or_else(|| format!("{shown} no longer declares it"))?;
        let at = self.tree.instance_path(id).unwrap_or_default();
        for (key, value) in changes {
            if key == "Attributes" {
                let mut attributes = match &value {
                    Some(Variant::Attributes(a)) => self.attributes_json(&at, a),
                    _ => Map::new(),
                };
                // Argon keeps them as a property too; folded in and gone, as in a meta file.
                let nested = object.object_value("$properties").and_then(|p| p.get("Attributes"));
                let mut old = match cst_json(nested.clone()) {
                    Some(Value::Object(old)) => old,
                    _ => Map::new(),
                };
                if let Some(Value::Object(top)) = cst_json(object.get("$attributes")) {
                    old.extend(top);
                }
                nested.into_iter().for_each(CstObjectProp::remove);
                keep_references(Some(&Value::Object(old)), &mut attributes);
                cst_entries(&object, "$attributes", &attributes);
                continue;
            }
            if key == "Tags" && object.get("$tags").is_some() {
                match value.as_ref().and_then(|v| json_value(&node.class, &key, v)) {
                    Some(tags) => cst_set(&object, "$tags", &tags),
                    None => object.get("$tags").into_iter().for_each(CstObjectProp::remove),
                }
                continue;
            }
            let json = match &value {
                Some(v) => match json_value(&node.class, &key, v) {
                    Some(json) => Some(json),
                    None => {
                        let why = format!("{key} cannot be written to {shown}");
                        self.refuse(at.clone(), Refusal::Declared(why));
                        continue;
                    }
                },
                None => None,
            };
            let properties = match &json {
                Some(_) => Some(cst_object(&object, "$properties")),
                None => object.object_value("$properties"),
            };
            let Some(properties) = properties else { continue };
            for other in properties.properties() {
                let name = other.decoded_name().unwrap_or_default();
                if (name == key && json.is_none()) || holds_as(&node.class, &name, &key) {
                    other.remove();
                }
            }
            if let Some(json) = &json {
                cst_set(&properties, &key, json);
            }
        }
        if let Some(properties) = object.get("$properties")
            && properties.object_value().is_some_and(|p| p.properties().is_empty())
        {
            properties.remove();
        }
        self.replan(file.clone(), Op::Write { path: file, bytes: root.to_string().into_bytes() });
        Ok(())
    }

    /// The keys from the `tree` of the project file `file` down to the node declaring the instance
    /// `id`. None when that node is the root of a project another one mounts with `$path`.
    fn project_keys(&self, id: &str, file: &Path) -> Option<Vec<String>> {
        let tree = self.tree;
        let mut keys = Vec::new();
        let mut at = id;
        loop {
            let node = tree.node(at)?;
            let parent = tree.parent_id(at);
            // A project's root lists its project file among the files that describe it.
            if node.paths.iter().any(|path| path == file) {
                keys.reverse();
                return (!keys.is_empty() || parent.is_none()).then_some(keys);
            }
            keys.push(node.name.clone());
            at = parent?;
        }
    }

    /// A text file's bytes as this batch leaves it so far: what an earlier change planned for it,
    /// else the file's; None when there is none.
    fn planned_bytes(&self, path: &Path) -> Option<Vec<u8>> {
        let planned = self.phases[CONTENT].iter().rev().find_map(|op| match op {
            Op::Write { path: at, bytes } if at == path => Some(Some(bytes.clone())),
            Op::Delete { path: at } if at == path => Some(None),
            _ => None,
        });
        planned.unwrap_or_else(|| std::fs::read(path).ok())
    }

    /// A meta file's JSON as this batch leaves it so far (see `planned_bytes`), empty when there
    /// is none.
    fn read_meta(&self, path: &Path) -> Result<Map<String, Value>, String> {
        let Some(bytes) = self.planned_bytes(path) else { return Ok(Map::new()) };
        let text = String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8", self.shown(path)))?;
        match parse_json(&text).map_err(|e| format!("{}: {e}", self.shown(path)))? {
            Value::Object(map) => Ok(map),
            _ => Err(format!("{} is not a JSON object", self.shown(path))),
        }
    }

    /// Plan writing a meta file, deleting it when empty, in place of what an earlier change of this
    /// batch planned for it (see `read_meta`).
    fn write_meta(&mut self, path: PathBuf, map: Map<String, Value>) {
        let op = match map.is_empty() {
            true => Op::Delete { path: path.clone() },
            false => Op::Write { path: path.clone(), bytes: pretty(&Value::Object(map)) },
        };
        self.replan(path, op);
    }

    /// Plan `op` for `path` in place of what an earlier change of this batch planned for it.
    fn replan(&mut self, path: PathBuf, op: Op) {
        let planned = self.phases[CONTENT].iter().position(|op| match op {
            Op::Write { path: at, .. } | Op::Delete { path: at } => *at == path,
            _ => false,
        });
        match planned {
            Some(index) => {
                match &op {
                    Op::Delete { .. } => drop(self.deleted.insert(path)),
                    _ => self.wrote(path),
                }
                self.phases[CONTENT][index] = op;
            }
            None if matches!(op, Op::Delete { .. }) && !path.is_file() => {}
            None => self.push(CONTENT, op),
        }
    }

    fn attributes_json(&mut self, at: &str, attributes: &Attributes) -> Map<String, Value> {
        let mut out = Map::new();
        for (key, value) in clean_attributes(attributes) {
            match attribute_json(&value) {
                Some(json) => drop(out.insert(key, json)),
                None => self.skip(at.to_string(), format!("the attribute {key} cannot be written to JSON")),
            }
        }
        out
    }

    fn name(&mut self, id: &str, new: &str) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        if node.declared {
            return Err(self.declared());
        }
        if new == node.name {
            return Ok(());
        }
        let dialect = self.tree.dialect;
        // The name its files carry, and the one they will (see `stem_for`).
        let stem = node.stem.as_deref().unwrap_or(&node.name);
        let new_stem = stem_for(dialect, new)?;
        // Argon's `originalName`, in the meta file, where the files' name differs from the new one.
        let original = match (new_stem != new, node.stem.is_some()) {
            (true, _) => Some(Some(new)),
            (false, true) => Some(None),
            (false, false) => None,
        };
        let parent = self.tree.parent_id(id).unwrap_or_default();
        self.left_at(&self.child_path(parent, new), new, &node.class)?;
        match place {
            Where::Model { file, root } if root != id => {
                drop(self.model(&file, &root).names.insert(id.into(), new.into()))
            }
            Where::Model { .. } if new_stem != new => {
                return Err(Refusal::StudioOnly(format!(
                    "\"{new}\" cannot be a file name, and a model file has no meta file to keep it in"
                )));
            }
            Where::Model { file, .. } | Where::File(file) => {
                let file_name = file_name(&file);
                let suffix = file_name.strip_prefix(stem).ok_or("its file name does not start with its name")?;
                // The new name must read back as this instance: a ModuleScript named "Main.server"
                // would come back as a Script named "Main". (Files a custom sync rule names are
                // left to that rule.)
                if file_for(dialect, stem, suffix).is_ok() {
                    file_for(dialect, &new_stem, suffix)?;
                }
                let meta = meta_for(dialect, node, &file);
                let ending = meta.file_name().and_then(|n| n.to_str()?.strip_prefix(stem));
                let meta_name = format!("{new_stem}{}", ending.unwrap_or(".meta.json"));
                if meta.is_file() {
                    self.free(&meta, &meta_name)?;
                }
                self.read_back(&file.with_file_name(format!("{new_stem}{suffix}")))?;
                self.rename(id, &file, format!("{new_stem}{suffix}"))?;
                if let Some(original) = original {
                    self.original_name(meta.clone(), original)?;
                }
                self.rename_meta(id, meta, meta_name);
            }
            Where::Dir(dir) => {
                self.read_back(&dir.with_file_name(&new_stem))?;
                self.rename(id, &dir, new_stem.clone())?;
                if let Some(original) = original {
                    self.original_name(dir_meta(node, &dir), original)?;
                }
            }
            Where::Project => return Err(self.declared()),
        }
        let parent = self.tree.parent_id(id).unwrap_or_default().to_string();
        self.shifts(&parent, Some(id));
        self.follow_move(id, node, parent, new);
        Ok(())
    }

    /// Set (or with None remove) Argon's `originalName` in the meta file `path` (see `stem_for`).
    /// Written before renames run, so it moves with a meta file or folder the batch renames.
    fn original_name(&mut self, path: PathBuf, name: Option<&str>) -> Result<(), String> {
        let mut map = self.read_meta(&path)?;
        match name {
            Some(name) => drop(map.insert("originalName".into(), json!(name))),
            None => drop(map.remove("originalName")),
        }
        self.write_meta(path, map);
        Ok(())
    }

    fn rename(&mut self, id: &str, from: &Path, name: String) -> Result<(), String> {
        self.free(from, &name)?;
        self.renames.push((self.tree.depth(id), Op::Move { from: from.to_path_buf(), dir: None, name }));
        Ok(())
    }

    /// Whether `from` can be renamed `name`: nothing else is there.
    fn free(&self, from: &Path, name: &str) -> Result<(), String> {
        let to = from.with_file_name(name);
        match taken(from, &to) {
            true => Err(format!("{} already exists", self.shown(&to))),
            false => Ok(()),
        }
    }

    /// Rename the meta file of an instance renamed in this batch, if the batch leaves one there
    /// (see `metas`): a change after the rename may write it first.
    fn rename_meta(&mut self, id: &str, meta: PathBuf, name: String) {
        self.metas.insert(meta.clone());
        self.renames.push((self.tree.depth(id), Op::Move { from: meta, dir: None, name }));
    }

    /// Look for the instance `id` under `parent` named `name` once written. Moved and renamed in
    /// one batch, it is looked for where it went, by its new name.
    fn follow_move(&mut self, id: &str, node: &Node, parent: Id, name: &str) {
        let Some(old) = self.tree.shared(id) else { return };
        let before = self.child_set(&parent);
        let moved = self.tree.parent_id(id) != Some(parent.as_str());
        for follow in &mut self.follows {
            if let Follow::Moved { old_id, parent: to, name: called, before: was, .. } = follow
                && old_id == id
            {
                match moved {
                    true => (*to, *was) = (parent, before),
                    false => *called = name.to_string(),
                }
                return;
            }
        }
        let depth = self.tree.depth(id);
        let (old_id, class, name) = (id.to_string(), node.class.clone(), name.to_string());
        self.follows.push(Follow::Moved { old, old_id, parent, name, class, before, depth });
    }

    fn removed(&mut self, id: &str) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        if node.declared {
            return Err(self.declared());
        }
        match place {
            Where::Model { file, root } if root != id => drop(self.model(&file, &root).removed.insert(id.into())),
            Where::Model { file, .. } | Where::File(file) => {
                let meta = meta_for(self.tree.dialect, node, &file);
                self.forgotten.extend(former_of(node, &file, false));
                self.push(REMOVE, Op::Delete { path: file });
                if meta.is_file() {
                    self.push(REMOVE, Op::Delete { path: meta });
                }
            }
            Where::Dir(dir) => {
                self.forgotten.extend(former_of(node, &dir, true));
                self.push(REMOVE, Op::Delete { path: dir });
            }
            Where::Project => return Err(self.declared()),
        }
        let tree = self.tree;
        self.shifts(tree.parent_id(id).unwrap_or_default(), Some(id));
        Ok(())
    }

    /// How the instance named `name` of `class` in `dir` was laid out before writeback deleted it,
    /// in this batch or earlier (see `Former`).
    fn former(&self, dir: &Path, name: &str, class: &str) -> Option<Form> {
        let same = |former: &&Former| former.dir == dir && former.name == name && former.class == class;
        let found = self.forgotten.iter().rev().find(same).or_else(|| self.tree.formers.iter().rev().find(same));
        found.map(|former| former.form)
    }

    fn added(&mut self, index: usize, parent: &str, model: &[u8], holds: bool) -> Result<(), Refusal> {
        let mut dom = read_model(model)?;
        strip_markers(&mut dom);
        let root = dom.root().children()[0];
        // Of the whole model, as the bridge lists its instances.
        let shape = shape(&dom, root);
        let (parent_node, place) = self.locate(parent)?;
        let instance = dom.get_by_ref(root).expect("read_model checks");
        let path = self.child_path(parent, &instance.name);
        self.left_at(&path, &instance.name, &instance.class)?;
        self.prune(&mut dom, root, &path);
        let mark = self.mark();
        let made = match place {
            Where::Dir(dir) => self.create(&dir, &dom, root, holds),
            Where::File(file) if is_lua(&file) && is_script(&parent_node.class) => {
                let dir = self.convert(parent, parent_node, &file)?;
                self.create(&dir, &dom, root, holds)
            }
            Where::Model { file, root: model_root } => {
                if let Some(why) = self.file_left(&file) {
                    return Err(Refusal::Declared(why));
                }
                let binary = !file_name(&file).ends_with(".model.json");
                let mut node = from_dom(dom)?;
                clean(&mut node, binary);
                // Refs between the new instances stay: they get file indexes no instance has yet.
                if binary {
                    let count = max_index(&node).map_or(0, |last| last + 1);
                    let first = self.next_index(&file, &model_root, count);
                    reindex(&mut node, &file, first);
                }
                self.model(&file, &model_root).added.entry(parent.into()).or_default().push((node, None));
                Ok(())
            }
            Where::Project => {
                return Err(Refusal::StudioOnly(format!(
                    "its parent is declared in {}",
                    self.shown(&self.tree.project_file)
                )));
            }
            Where::File(file) => {
                return Err(Refusal::StudioOnly(format!(
                    "its parent comes from {}, which holds no children",
                    self.shown(&file)
                )));
            }
        };
        if let Err(error) = made {
            self.back_to(mark);
            return Err(error);
        }
        self.shifts(parent, None);
        let before = self.child_set(parent);
        self.follows.push(Follow::Added { change: index, parent: parent.into(), shape, before });
        Ok(())
    }

    /// `count` file indexes no instance of a model file has, for instances added to it.
    fn next_index(&mut self, file: &Path, root: &str, count: u32) -> u32 {
        let tree = self.tree;
        let edit = self.model(file, root);
        let first = *edit.next.get_or_insert_with(|| tree.node(root).and_then(max_index).map_or(0, |last| last + 1));
        edit.next = Some(first + count);
        first
    }

    /// Point reference properties of an instance at what Studio has them point at now, the way
    /// Rojo keeps references: between instances of one binary model file, the file's own; any
    /// other as a `Rojo_Target_<Property>` attribute naming the target's id (see `rojo_id`). What
    /// cannot be written is skipped with why.
    fn refs(&mut self, id: &str, refs: &[(String, RefTarget)]) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        let at = self.tree.instance_path(id).unwrap_or_else(|| id.to_string());
        let binary = match place {
            Where::Model { file, root } if !file_name(&file).ends_with(".model.json") => Some((file, root)),
            _ => None,
        };
        for (name, target) in refs {
            if self.tree.syncback.property(&node.class, name) {
                self.refuse(at.clone(), ignored(name));
                continue;
            }
            if let Err(reason) = self.reference(id, node, binary.as_ref(), name, target) {
                self.refuse(at.clone(), reason);
            }
        }
        Ok(())
    }

    /// One reference of `refs`; `binary` is the binary model file the instance is in, with its root.
    fn reference(
        &mut self,
        id: &str,
        node: &Node,
        binary: Option<&(PathBuf, Id)>,
        name: &str,
        target: &RefTarget,
    ) -> Result<(), Refusal> {
        let target = match target {
            RefTarget::Unsynced => {
                return Err(Refusal::StudioOnly(format!("{name} points at an instance that is not synced")));
            }
            RefTarget::Nil => None,
            RefTarget::Synced(target) => Some(target.as_str()),
        };
        let attribute = format!("Rojo_Target_{name}");
        let has = attribute_of(node, &attribute).map(str::to_string);
        if let Some((file, root)) = binary {
            let index = match target {
                None => Some(None),
                Some(target) => {
                    let inside = self.tree.node(target).filter(|t| t.owner.as_deref() == Some(file.as_path()));
                    inside.and_then(|t| t.file_index).map(Some)
                }
            };
            // Nil, or another instance of the file: the file keeps it, and an attribute would win.
            if let Some(index) = index {
                self.model(file, root).refs.entry(id.into()).or_default().push((name.to_string(), index));
                return match has {
                    Some(_) => self.set_attributes(id, vec![(attribute, None)]),
                    None => Ok(()),
                };
            }
        }
        let value = match target {
            Some(target) => {
                let shown = self.tree.instance_path(target).unwrap_or_else(|| target.to_string());
                Some(self.rojo_id(target).map_err(|why| why.context(format!("{name} points at {shown}, ")))?)
            }
            None => None,
        };
        if let Some((file, root)) = binary {
            // The attribute holds it now, so the file's own ref goes.
            self.model(file, root).refs.entry(id.into()).or_default().push((name.to_string(), None));
        }
        match value == has {
            true => Ok(()),
            false => self.set_attributes(id, vec![(attribute, value)]),
        }
    }

    /// The id a reference to the node `target` names, as Rojo resolves it: its own (`$id`, a meta
    /// `id` or a `Rojo_Id` attribute), else a new `Rojo_Id` written to its files, made as Rojo's
    /// syncback makes one. The error ends a sentence naming the target.
    fn rojo_id(&mut self, target: &str) -> Result<String, Refusal> {
        if let Some(id) = self.new_ids.get(target) {
            return Ok(id.clone());
        }
        let tree = self.tree;
        let node = tree.node(target).ok_or("which Hangar no longer has")?;
        if let Some(reference) = node.reference_id() {
            if tree.duplicate_ids.contains_key(reference) {
                return Err(Refusal::Retry(format!("whose id {reference} other instances have too")));
            }
            return Ok(reference.to_string());
        }
        let id = UniqueId::now().map_err(|e| format!("which could not get an id: {e}"))?.to_string();
        self.set_attributes(target, vec![("Rojo_Id".into(), Some(id.clone()))])
            .map_err(|why| why.context("which cannot take a Rojo_Id: ".into()))?;
        self.new_ids.insert(target.into(), id.clone());
        Ok(id)
    }

    /// Set (or with None remove) Rojo's reference attributes in the files of the instance `id`: its
    /// model file, or its meta file.
    fn set_attributes(&mut self, id: &str, edits: Vec<(String, Option<String>)>) -> Result<(), Refusal> {
        let (node, place) = self.locate(id)?;
        if node.project_props.iter().any(|key| key == "Attributes") {
            return Err(self.set_there("$attributes"));
        }
        let meta = match place {
            Where::Model { file, root } => {
                self.model(&file, &root).attributes.entry(id.into()).or_default().extend(edits);
                return Ok(());
            }
            Where::Project => return Err(self.declared()),
            Where::File(path) => meta_for(self.tree.dialect, node, &path),
            Where::Dir(dir) => dir_meta(node, &dir),
        };
        let mut map = self.read_meta(&meta)?;
        edit_attributes(&mut map, &edits);
        self.write_meta(meta, map);
        Ok(())
    }

    /// Turn a script file into a directory with an init file, so it can hold children:
    /// `Door.server.luau` becomes `Door/init.server.luau` (its meta file `Door/init.meta.json`).
    fn convert(&mut self, id: &str, node: &Node, file: &Path) -> Result<PathBuf, Refusal> {
        if let Some(dir) = self.converted.get(id) {
            return Ok(dir.clone());
        }
        let stem = node.stem.as_deref().unwrap_or(&node.name);
        let dir = file.with_file_name(stem);
        let suffix = file_name(file).strip_prefix(stem).map(str::to_string);
        let suffix = suffix.ok_or_else(|| Refusal::StudioOnly("its file name does not start with its name".into()))?;
        if dir.exists() {
            return Err(Refusal::Retry(format!("{} already exists", self.shown(&dir))));
        }
        let to = Some(dir.clone());
        self.push(ADD, Op::Move { from: file.to_path_buf(), dir: to.clone(), name: format!("init{suffix}") });
        // A change after this one may write it first (see `metas`).
        let meta = meta_for(self.tree.dialect, node, file);
        self.metas.insert(meta.clone());
        self.push(ADD, Op::Move { from: meta, dir: to, name: "init.meta.json".into() });
        self.converted.insert(id.into(), dir.clone());
        self.inserted.push(Inserted::Converted(id.into()));
        Ok(dir)
    }

    fn claim(&mut self, path: &Path) -> Result<(), String> {
        let key = path.to_string_lossy().to_lowercase();
        if path.exists() || !self.claimed.insert(key.clone()) {
            let shown = self.shown(path);
            return Err(format!("{shown} already exists: two instances there would share it; rename one to write it"));
        }
        self.inserted.push(Inserted::Claimed(key));
        Ok(())
    }

    /// Plan the files for a new instance in `dir`, named by the tree's dialect: a script file (a
    /// directory with an init file when it has children), a directory for a Folder, a directory
    /// with `className` in its `init.meta.json` for anything else that holds scripts or `holds`
    /// synced instances moving in, else a `.model.json`, or an `.rbxm` when JSON cannot hold it.
    /// Children whose names would share a file keep their parent in one model file, as Rojo's
    /// syncback does, and so does a script no script file reads back as (see `script_suffix`).
    /// A path the project leaves to Studio refuses the addition at its root, and leaves the
    /// instance out below it (see `claim_new`).
    fn create(&mut self, dir: &Path, dom: &WeakDom, r: Ref, holds: bool) -> Result<(), Refusal> {
        let instance = dom.get_by_ref(r).expect("children exist");
        let root = dom.root().children().first() == Some(&r);
        let name = instance.name.as_str();
        let dialect = self.tree.dialect;
        // The name its files carry, and its own where that differs (see `stem_for`).
        let stem = stem_for(dialect, name)?;
        let original = (stem != name).then_some(name);
        let class = instance.class.as_str();
        let mut props = kept(class, instance.properties.iter().map(|(k, v)| (k.as_str(), v)), false);
        let children = instance.children().to_vec();
        let apart = !shared_names(dom, &children);
        let former = self.former(dir, name, class);
        let context = props.get("RunContext").and_then(|v| enum_name("RunContext", v));
        let script = is_script(class).then(|| script_suffix(class, context, self.tree.legacy_in(dir), dialect));
        // A script no script file reads back as goes into a model file.
        if let Some((suffix, implied)) = script.flatten().filter(|_| children.is_empty() || apart) {
            let source = match props.remove("Source") {
                Some(Variant::String(source)) => source,
                Some(Variant::BinaryString(bytes)) => String::from_utf8_lossy(bytes.as_ref()).into_owned(),
                _ => String::new(),
            };
            // A RunContext the suffix does not give stays in the meta file, Legacy (the default,
            // which `kept` leaves out) included.
            if implied == context {
                props.remove("RunContext");
            } else if context.is_none() {
                props.insert("RunContext".into(), enum_item("RunContext", "Legacy"));
            }
            let suffix = match former == Some(Form::Lua) || self.lua_in(dir) {
                true => suffix.strip_suffix('u').unwrap_or(suffix),
                false => suffix,
            };
            let (folder, file, meta) = match children.is_empty() && former != Some(Form::Dir) {
                true => (None, dir.join(file_for(dialect, &stem, suffix)?), dir.join(format!("{stem}.meta.json"))),
                false => {
                    let folder = dir.join(&stem);
                    (Some(folder.clone()), folder.join(format!("init{suffix}")), folder.join("init.meta.json"))
                }
            };
            if !self.claim_new(folder.as_deref().unwrap_or(&file), root)? {
                return Ok(());
            }
            self.push(ADD, Op::Write { path: file, bytes: source.into_bytes() });
            self.new_meta(name, meta, class, props, false, original)?;
            for child in children {
                self.create(folder.as_deref().expect("children make a folder"), dom, child, false)?;
            }
        } else if apart
            && !is_script(class)
            && (class == "Folder"
                || ((holds || former == Some(Form::Dir) || holds_script(dom, r) || original.is_some())
                    && fits_json(class, &props)))
        {
            // A directory without an init script is a Folder unless its init.meta.json names a class.
            // One whose name a file can't hold is one too, its init.meta.json keeping that name.
            let folder = dir.join(&stem);
            if !self.claim_new(&folder, root)? {
                return Ok(());
            }
            self.push(ADD, Op::MakeDir { path: folder.clone() });
            self.new_meta(name, folder.join("init.meta.json"), class, props, class != "Folder", original)?;
            for child in children {
                self.create(&folder, dom, child, false)?;
            }
        } else if original.is_some() {
            return Err(Refusal::StudioOnly(format!(
                "\"{name}\" cannot be a file name, and the model file it needs has no meta file to keep it in"
            )));
        } else {
            let mut inside = HashSet::new();
            collect_refs(dom, r, &mut inside);
            match dom_json(dom, r, true, &inside).filter(|_| former != Some(Form::Xml)) {
                None if former == Some(Form::Xml) => {
                    let path = dir.join(file_for(dialect, name, ".rbxmx")?);
                    if !self.claim_new(&path, root)? {
                        return Ok(());
                    }
                    let bytes = dom::write_xml(dom, &[r]).map_err(|e| format!("could not write: {e}"))?;
                    self.push(ADD, Op::Write { path, bytes });
                }
                Some(json) => {
                    let path = dir.join(file_for(dialect, name, ".model.json")?);
                    if !self.claim_new(&path, root)? {
                        return Ok(());
                    }
                    self.push(ADD, Op::Write { path, bytes: pretty(&json) });
                }
                None => {
                    let path = dir.join(file_for(dialect, name, ".rbxm")?);
                    if !self.claim_new(&path, root)? {
                        return Ok(());
                    }
                    self.push(ADD, Op::Write { path, bytes: dom::write(dom, &[r])? });
                }
            }
        }
        Ok(())
    }

    /// Whether a new script in `dir` is written as `.lua`: the scripts beside it are all `.lua`, or,
    /// where there are none (a new folder), those of the nearest folder above it in the project
    /// that has some. Anything else gets `.luau`.
    fn lua_in(&mut self, dir: &Path) -> bool {
        let base = self.base.clone();
        for at in dir.ancestors().take_while(|at| at.starts_with(&base)) {
            let found = self.lua_dirs.entry(at.to_path_buf()).or_insert_with(|| {
                let names = std::fs::read_dir(at).into_iter().flatten().flatten().map(|entry| entry.file_name());
                let mut lua = None;
                for name in names {
                    match Path::new(&name).extension().and_then(|ext| ext.to_str()) {
                        Some("luau") => return Some(false),
                        Some("lua") => lua = Some(true),
                        _ => {}
                    }
                }
                lua
            });
            if let Some(lua) = *found {
                return lua;
            }
        }
        false
    }

    /// A meta file for the new instance `at` (a script or directory), when it has properties or
    /// attributes to hold, `names_class` (a directory of another class than Folder), or an
    /// `original` name its file's can't hold (Argon's `originalName`, see `stem_for`).
    fn new_meta(
        &mut self,
        at: &str,
        path: PathBuf,
        class: &str,
        mut props: Props,
        names_class: bool,
        original: Option<&str>,
    ) -> Result<(), String> {
        let mut map = Map::new();
        if names_class {
            map.insert("className".into(), json!(class));
        }
        if let Some(name) = original {
            map.insert("originalName".into(), json!(name));
        }
        if let Some(Variant::Attributes(attributes)) = props.remove("Attributes") {
            let attributes = self.attributes_json(at, &attributes);
            if !attributes.is_empty() {
                map.insert("attributes".into(), Value::Object(attributes));
            }
        }
        let mut properties = Map::new();
        for (key, value) in props {
            match json_value(class, &key, &value) {
                Some(json) => drop(properties.insert(key.to_string(), json)),
                None => self.skip(at.to_string(), format!("{key} cannot be written to a .meta.json")),
            }
        }
        if !properties.is_empty() {
            map.insert("properties".into(), Value::Object(properties));
        }
        if !map.is_empty() {
            self.claim(&path)?;
            self.push(ADD, Op::Write { path, bytes: pretty(&Value::Object(map)) });
        }
        Ok(())
    }

    fn moved(&mut self, index: usize, id: &str, parent: &str, model: &[u8]) -> Result<(), Refusal> {
        let (node, from) = self.locate(id)?;
        if node.declared {
            return Err(self.declared());
        }
        // Studio never sends one, but written, it would delete the copy it made inside itself.
        let mut above = Some(parent);
        while let Some(at) = above {
            if at == id {
                return Err("it cannot move into itself or anything inside it".into());
            }
            above = self.tree.parent_id(at);
        }
        let (_, to) = self.locate(parent)?;
        self.left_at(&self.child_path(parent, &node.name), &node.name, &node.class)?;
        let whole = match &from {
            Where::File(file) => Some(file.clone()),
            Where::Dir(dir) => Some(dir.clone()),
            Where::Model { file, root } if root == id => Some(file.clone()),
            _ => None,
        };
        let tree = self.tree;
        let old_parent = tree.parent_id(id).unwrap_or_default();
        // Into a project with another `emitLegacyScripts`, a `.server` or `.client` file would read
        // back as another class. One alone is written new there; a folder holding some is left, as
        // writing it new would drop the files in it that do not sync.
        let crosses = match (&whole, &to) {
            (Some(path), Where::Dir(dir)) => {
                path.parent().is_some_and(|from| tree.legacy_in(from) != tree.legacy_in(dir)) && suffixed(node)
            }
            _ => false,
        };
        if crosses && !matches!(from, Where::File(_)) {
            return Err("its .server and .client scripts would read back as other classes in a project with another \
                        emitLegacyScripts; move them one at a time"
                .into());
        }
        if let (Some(path), Where::Dir(dir)) = (whole, &to)
            && !crosses
        {
            let name = file_name(&path);
            if let Some(why) = self.file_left(&dir.join(&name)) {
                return Err(Refusal::Declared(why));
            }
            self.read_back(&dir.join(&name))?;
            let meta = meta_for(self.tree.dialect, node, &path);
            let file = matches!(from, Where::File(_));
            // Claimed, so another move or a new instance of this batch cannot land on it: a move
            // replaces what is there.
            let mark = self.mark();
            let claimed = self.claim(&dir.join(&name));
            if let Err(error) = claimed.and_then(|()| match file && meta.is_file() {
                true => self.claim(&dir.join(file_name(&meta))),
                false => Ok(()),
            }) {
                self.back_to(mark);
                return Err(error.into());
            }
            self.push(MOVE, Op::Move { from: path, dir: Some(dir.clone()), name });
            if file {
                // A change after the move may write it first (see `metas`).
                self.metas.insert(meta.clone());
                self.push(MOVE, Op::Move { name: file_name(&meta), from: meta, dir: Some(dir.clone()) });
            }
            self.shifts(old_parent, Some(id));
            self.shifts(parent, None);
            self.follow_move(id, node, parent.into(), &node.name.clone());
            return Ok(());
        }
        // Within one model file it moves as it is, so it keeps its refs, and refs to it stay.
        if let (Where::Model { file, root }, Where::Model { file: into, .. }) = (&from, &to)
            && file == into
            && root != id
            && let Some(shared) = self.tree.shared(id)
        {
            let edit = self.model(file, root);
            edit.removed.insert(id.into());
            edit.added.entry(parent.into()).or_default().push((Node::clone(&shared), Some(id.into())));
            self.shifts(old_parent, Some(id));
            self.shifts(parent, None);
            self.follow_move(id, node, parent.into(), &node.name.clone());
            return Ok(());
        }
        if matches!(from, Where::Project) {
            return Err(self.declared());
        }
        // Its files cannot simply move: write it new where it went, then remove it where it was,
        // so it is not removed when it cannot be written.
        self.added(index, parent, model, false)?;
        self.removed(id)?;
        // The batch's later edits to it and what is in it are in Studio's copy.
        if let Some(node) = self.tree.shared(id) {
            replaced(&node, id, &mut self.replaced);
        }
        Ok(())
    }

    /// Every operation in order, with model files rewritten last.
    fn finish(&mut self) -> Vec<Op> {
        let mut models = Vec::new();
        for (file, edit) in std::mem::take(&mut self.models) {
            if self.deleted.contains(&file) {
                continue;
            }
            let Some(original) = self.tree.node(&edit.root) else { continue };
            let mut own = original.clone();
            if original.declared {
                own_content(&mut own, &file);
            }
            let name = file_name(&file);
            let argon = self.tree.dialect == Dialect::Argon;
            let bytes = if name.ends_with(".model.json") {
                // The file's own JSON is edited in place, so keys Hangar does not read stay.
                let mut lost = Vec::new();
                let read = std::fs::read(&file).ok().and_then(|b| String::from_utf8(b).ok());
                let json = match read.and_then(|text| parse_json(&text).ok()) {
                    Some(mut json) if same_shape(&json, &own) => {
                        patch_json(&mut json, &own, &edit.root, &edit, argon, &mut lost);
                        json
                    }
                    _ => {
                        apply(&mut own, &edit.root, &edit);
                        node_json(&own, true, &mut lost)
                    }
                };
                for (instance, key) in lost {
                    self.skip(instance, format!("{key} cannot be written to {name}"));
                }
                Ok(pretty(&json))
            } else {
                // Written as the file holds it, with nothing Hangar adds for Studio (ids, pivots).
                apply(&mut own, &edit.root, &edit);
                dom::model_file(&own, name.ends_with(".rbxmx"))
            };
            match bytes {
                Ok(bytes) => models.push(Op::Write { path: file, bytes }),
                Err(error) => self.refuse(self.shown(&file), Refusal::Retry(error)),
            }
        }
        self.renames.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
        let mut ops: Vec<Op> = std::mem::take(&mut self.phases).into_iter().flatten().collect();
        ops.extend(self.renames.drain(..).map(|(_, op)| op));
        // A meta file moves only if the batch leaves one: written, or there and not deleted.
        let left: HashMap<PathBuf, bool> = ops
            .iter()
            .filter_map(|op| match op {
                Op::Write { path, .. } if self.metas.contains(path) => Some((path.clone(), true)),
                Op::Delete { path } if self.metas.contains(path) => Some((path.clone(), false)),
                _ => None,
            })
            .collect();
        ops.retain(|op| match op {
            Op::Move { from, .. } if self.metas.contains(from) => {
                left.get(from).copied().unwrap_or_else(|| from.is_file())
            }
            _ => true,
        });
        ops.extend(models);
        ops
    }
}

/// A model file's own content for a root a project declares (`"Map": { "$path": "map.rbxm", ... }`):
/// without the children the project adds, and with the file's own values for the keys its
/// `$properties` and `$attributes` set, so a rewrite never bakes the project's in.
fn own_content(root: &mut Node, file: &Path) {
    if root.children.iter().any(|child| child.declared) {
        root.children.edit().retain(|child| !child.declared);
    }
    if root.project_props.is_empty() {
        return;
    }
    let read = |bytes: Vec<u8>| match file_name(file).ends_with(".rbxmx") {
        // As the loader reads it, keeping properties the reflection database does not know.
        true => crate::snapshot::read_xml(&bytes),
        false => dom::read_binary(&bytes),
    };
    let own = std::fs::read(file).ok().and_then(|bytes| read(bytes).ok()).and_then(|dom| from_dom(dom).ok());
    for key in std::mem::take(&mut root.project_props) {
        match own.as_ref().and_then(|own| own.props.get(&key)) {
            Some(value) => drop(root.props.insert(key.into(), value.clone())),
            None => drop(root.props.remove(&key)),
        }
    }
}

/// Apply a model file's edits to its tree, `node` being the instance `id`.
fn apply(node: &mut Node, id: &str, edit: &ModelEdit) {
    for (key, value) in edit.props.get(id).into_iter().flatten() {
        let value = match key.as_str() {
            "Attributes" => with_references(node.props.get(key), value.as_ref()),
            _ => value.clone(),
        };
        match value {
            Some(value) => drop(node.props.insert(key.into(), value)),
            None => drop(node.props.remove(key)),
        }
    }
    for (key, value) in edit.attributes.get(id).into_iter().flatten() {
        match value {
            Some(value) => drop(node.attributes_mut().insert(key.clone(), Variant::String(value.clone()))),
            None => {
                if let Some(Variant::Attributes(attributes)) = node.props.get_mut("Attributes") {
                    attributes.remove(key.as_str());
                }
            }
        }
    }
    for (key, index) in edit.refs.get(id).into_iter().flatten() {
        // A nil ref read from the file is kept as a property.
        node.props.remove(key);
        match index {
            Some(index) => drop(node.refs.insert(key.clone(), *index)),
            None => drop(node.refs.remove(key)),
        }
    }
    if let Some(source) = edit.sources.get(id) {
        node.props.insert("Source".into(), Variant::String(source.clone()));
    }
    if let Some(name) = edit.names.get(id) {
        node.name = name.clone();
    }
    // Ids come from the names before this edit, so they are taken first.
    let ids = child_ids(id, &node.children);
    for (mut child, child_id) in node.children.take().into_iter().zip(ids) {
        if !edit.removed.contains(&child_id) {
            apply(Arc::make_mut(&mut child), &child_id, edit);
            node.children.push(child);
        }
    }
    if let Some(added) = edit.added.get(id) {
        node.children.edit().extend(added.iter().map(|added| Arc::new(arrived(added, edit))));
    }
}

/// A child added by a model file's edits, with the edits to it applied when it moved there.
fn arrived((node, moved): &(Node, Option<Id>), edit: &ModelEdit) -> Node {
    let mut node = node.clone();
    if let Some(id) = moved {
        apply(&mut node, id, edit);
    }
    node
}

fn children_of(json: &Value) -> Option<&Vec<Value>> {
    json.get("children").or_else(|| json.get("Children")).and_then(Value::as_array)
}

/// Whether a `.model.json` file's instances line up with the node's, child for child.
fn same_shape(json: &Value, node: &Node) -> bool {
    let children = children_of(json).map_or(&[][..], Vec::as_slice);
    children.len() == node.children.len() && children.iter().zip(node.children.iter()).all(|(j, n)| same_shape(j, n))
}

/// The key a `.model.json` object uses: camelCase, or the older PascalCase when only that is there.
fn key<'k>(map: &Map<String, Value>, camel: &'k str, pascal: &'k str) -> &'k str {
    if !map.contains_key(camel) && map.contains_key(pascal) { pascal } else { camel }
}

/// Apply a model file's edits to its JSON, `json` being the instance `id` (see [`same_shape`]).
/// Values JSON cannot hold are left out and listed in `lost`. Under Argon's rules (`argon`) the
/// file may hold `tags` and `Attributes`, which go once Studio's tags or attributes are written.
fn patch_json(
    json: &mut Value,
    node: &Node,
    id: &str,
    edit: &ModelEdit,
    argon: bool,
    lost: &mut Vec<(String, String)>,
) {
    let Some(map) = json.as_object_mut() else { return };
    let mut changes = edit.props.get(id).cloned().unwrap_or_default();
    if let Some(source) = edit.sources.get(id) {
        changes.push(("Source".into(), Some(Variant::String(source.clone()))));
    }
    for (property, value) in changes {
        if property == "Attributes" {
            let mut attributes = Map::new();
            if let Some(Variant::Attributes(a)) = &value {
                for (k, v) in clean_attributes(a) {
                    match attribute_json(&v) {
                        Some(json) => drop(attributes.insert(k, json)),
                        None => lost.push((node.name.clone(), format!("the attribute {k}"))),
                    }
                }
            }
            if argon && let Some(pascal) = map.remove("Attributes") {
                map.entry("attributes").or_insert(pascal);
            }
            let properties_key = key(map, "properties", "Properties");
            put_attributes(map, properties_key, attributes);
            continue;
        }
        if argon && property == "Tags" {
            map.remove("tags");
        }
        let properties_key = key(map, "properties", "Properties");
        let properties = map.entry(properties_key).or_insert_with(|| json!({}));
        let Some(properties) = properties.as_object_mut() else { continue };
        properties.retain(|other, _| !holds_as(&node.class, other, &property));
        match value.map(|v| json_value(&node.class, &property, &v)) {
            None => drop(properties.remove(&property)),
            Some(Some(json)) => drop(properties.insert(property, json)),
            Some(None) => lost.push((node.name.clone(), property)),
        }
        if properties.is_empty() {
            map.remove(properties_key);
        }
    }
    if let Some(edits) = edit.attributes.get(id) {
        edit_attributes(map, edits);
    }
    if let Some(name) = edit.names.get(id) {
        map.insert(key(map, "name", "Name").into(), json!(name));
    }
    let children_key = key(map, "children", "Children");
    let ids = child_ids(id, &node.children);
    if let Some(Value::Array(children)) = map.get_mut(children_key) {
        for ((mut child, child_node), child_id) in
            std::mem::take(children).into_iter().zip(node.children.iter()).zip(&ids)
        {
            if !edit.removed.contains(child_id) {
                patch_json(&mut child, child_node, child_id, edit, argon, lost);
                children.push(child);
            }
        }
    }
    if let Some(added) = edit.added.get(id).filter(|added| !added.is_empty()) {
        let children = map.entry(children_key).or_insert_with(|| json!([]));
        if let Some(children) = children.as_array_mut() {
            children.extend(added.iter().map(|added| node_json(&arrived(added, edit), false, lost)));
        }
    }
}

/// Does the operations, journaling what they overwrite or delete.
struct Run<'a> {
    journal: Option<Journal>,
    base: PathBuf,
    before: &'a dyn Fn(&Path),
    vfs: &'a crate::vfs::Vfs,
    /// Only note what each operation would change (see `Tree::plan_back`).
    dry: bool,
    /// Repeated changes to one script see this batch's earlier write, not the cached source.
    written_text: HashMap<PathBuf, u64>,
    moves: Vec<(PathBuf, PathBuf)>,
    files: Vec<FileChange>,
    touched: Vec<PathBuf>,
    /// See `Tree::rewritten`.
    rewritten: HashMap<PathBuf, u64>,
}

/// Files this size or larger that writeback itself wrote last are not journaled again when it
/// rewrites them (see `Tree::rewritten`).
const BIG: usize = 1024 * 1024;

/// `bytes` for the text file at `path`, with the line endings its `old` content had: Studio and
/// serde write LF, so a file checked out with CRLF keeps CRLF. Binary files and new files are
/// written as they are, and so is a `.txt` StringValue's text, which is its Value as it is.
fn keep_line_endings(path: &Path, old: &[u8], bytes: Vec<u8>) -> Vec<u8> {
    let text = matches!(path.extension().and_then(|e| e.to_str()), Some("lua" | "luau" | "json" | "rbxmx"));
    if !text || !old.windows(2).any(|w| w == b"\r\n") {
        return bytes;
    }
    match String::from_utf8(bytes) {
        Ok(text) => text.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes(),
        Err(not_text) => not_text.into_bytes(),
    }
}

impl Run<'_> {
    /// Where a planned path is now, after the moves done so far.
    fn now(&self, path: &Path) -> PathBuf {
        let mut path = path.to_path_buf();
        for (from, to) in &self.moves {
            if let Ok(rest) = path.strip_prefix(from) {
                path = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) };
            }
        }
        path
    }

    fn save(&mut self, path: &Path) -> Result<(), (PathBuf, String)> {
        if let Some(journal) = &mut self.journal {
            journal
                .save(path)
                .map_err(|e| (path.to_path_buf(), format!("could not keep a copy in the journal: {e}")))?;
        }
        Ok(())
    }

    fn note(&mut self, line: String) {
        if let Some(journal) = &mut self.journal {
            journal.note(line);
        }
    }

    fn run(&mut self, op: Op) -> Result<(), (PathBuf, String)> {
        let failed = |path: &Path| {
            let path = path.to_path_buf();
            move |e: std::io::Error| (path, e.to_string())
        };
        match op {
            Op::Write { path, bytes } => {
                let path = self.now(&path);
                let old = std::fs::read(&path);
                // An editor save may already be on disk while its watcher event is still in
                // flight. The pending patch check cannot see it yet. Leave that save intact.
                let expected = self.vfs.cached_text(&path);
                let check_text = expected.is_some();
                if let Some(text) = expected {
                    let same = match &old {
                        Ok(bytes) => match self.written_text.get(&path) {
                            Some(hash) => fingerprint(bytes) == *hash,
                            None => bytes.as_slice() == text.as_bytes(),
                        },
                        Err(error) => return Err((path, error.to_string())),
                    };
                    if !same {
                        return Err((
                            path,
                            "the file changed on disk before the Studio edit arrived; sync it first".into(),
                        ));
                    }
                }
                let bytes = match &old {
                    Ok(old) => keep_line_endings(&path, old, bytes),
                    Err(_) => bytes,
                };
                if self.dry {
                    let action = match old {
                        Ok(old) if old == bytes => return Ok(()),
                        Ok(_) => FileAction::Wrote,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => FileAction::Created,
                        Err(error) => return Err(failed(&path)(error)),
                    };
                    self.files.push(FileChange { path, action });
                    return Ok(());
                }
                let action = match old {
                    Ok(old) if old == bytes => return Ok(()),
                    Ok(old) => {
                        // A big model file Studio edits rewrite again and again is journaled as
                        // it was before writeback first wrote it, not once per rewrite.
                        let own = old.len() >= BIG && self.rewritten.get(&path) == Some(&fingerprint(&old));
                        if !own && !self.written_text.contains_key(&path) {
                            self.save(&path)?;
                        }
                        FileAction::Wrote
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => FileAction::Created,
                    // A locked or unreadable file may still be writable. Never overwrite it
                    // without first reading and journaling its old contents.
                    Err(error) => return Err(failed(&path)(error)),
                };
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(failed(&path))?;
                }
                (self.before)(&path);
                let hash = fingerprint(&bytes);
                crate::watch::wrote(&path, Some(hash));
                std::fs::write(&path, &bytes).map_err(failed(&path))?;
                if check_text {
                    self.written_text.insert(path.clone(), hash);
                }
                if bytes.len() >= BIG {
                    self.rewritten.insert(path.clone(), hash);
                } else {
                    self.rewritten.remove(&path);
                }
                let verb = if action == FileAction::Wrote { "wrote" } else { "created" };
                self.note(format!("{verb} {}", shown(&self.base, &path)));
                self.done(path, action);
            }
            Op::MakeDir { path } => {
                let path = self.now(&path);
                if path.is_dir() {
                    return Ok(());
                }
                if self.dry {
                    self.files.push(FileChange { path, action: FileAction::Created });
                    return Ok(());
                }
                (self.before)(&path);
                std::fs::create_dir_all(&path).map_err(failed(&path))?;
                self.note(format!("created {}", shown(&self.base, &path)));
                self.done(path, FileAction::Created);
            }
            Op::Delete { path } => {
                let path = self.now(&path);
                if !path.exists() {
                    return Ok(());
                }
                if self.dry {
                    self.files.push(FileChange { path, action: FileAction::Deleted });
                    return Ok(());
                }
                self.save(&path)?;
                (self.before)(&path);
                crate::watch::wrote(&path, None);
                match path.is_dir() {
                    true => std::fs::remove_dir_all(&path),
                    false => std::fs::remove_file(&path),
                }
                .map_err(failed(&path))?;
                self.note(format!("deleted {}", shown(&self.base, &path)));
                self.done(path, FileAction::Deleted);
            }
            Op::Move { from, dir, name } => {
                let from = self.now(&from);
                let to = match dir {
                    Some(dir) => self.now(&dir).join(&name),
                    None => from.with_file_name(&name),
                };
                if taken(&from, &to) {
                    return Err((to, "already exists".into()));
                }
                if self.dry {
                    // Later operations name paths inside it as the move leaves them.
                    self.moves.push((from.clone(), to.clone()));
                    self.files.push(FileChange { path: to, action: FileAction::Moved { from } });
                    return Ok(());
                }
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(failed(&to))?;
                }
                (self.before)(&from);
                (self.before)(&to);
                std::fs::rename(&from, &to).map_err(failed(&from))?;
                self.note(format!("moved {} to {}", shown(&self.base, &from), shown(&self.base, &to)));
                self.moves.push((from.clone(), to.clone()));
                self.touched.push(from.clone());
                self.done(to, FileAction::Moved { from });
            }
        }
        Ok(())
    }

    fn done(&mut self, path: PathBuf, action: FileAction) {
        self.touched.push(path.clone());
        self.files.push(FileChange { path, action });
    }
}

// ------------------------------------------------------------- values

/// Properties never written: unique to each instance, or set by Studio itself.
pub(crate) const IGNORED: &[&str] =
    &["UniqueId", "HistoryId", "ScriptGuid", "SourceAssetId", "Capabilities", "DefinesCapabilities"];

/// Whether files hold the property: saved, and not unique to the instance. One the reflection
/// database does not know (newer than Hangar's) counts only with `unknown`: a binary model writes
/// it as it is.
fn written(class: &str, property: &str, unknown: bool) -> bool {
    if IGNORED.contains(&property) || property == "Name" {
        return false;
    }
    match value::descriptor(class, property).map(|(_, d)| &d.kind) {
        Some(PropertyKind::Canonical { serialization }) => {
            !matches!(serialization, PropertySerialization::DoesNotSerialize)
        }
        Some(_) => false,
        None => unknown,
    }
}

/// Whether Studio's copy of an instance carries the property as the instance has it. One Luau can
/// neither read nor write may be at its default in the copy only because the bridge made a new
/// instance to copy onto (see Sync.luau's `propertyModel`), so that copy never says it went back
/// to its default.
fn carried(class: &str, property: &str) -> bool {
    matches!(property, "Attributes" | "Tags" | "WorldPivotData" | "Scale")
        || value::descriptor(class, property)
            .is_some_and(|(_, d)| matches!(d.scriptability, Scriptability::ReadWrite | Scriptability::Read))
}

/// Whether a file's key `other` is kept as `property`: a key the reflection database migrated
/// (`BrickColor` for `Color`), an alias, or one place files never save (`Enabled` as `Disabled`,
/// `Position` in `CFrame`). A file must not keep it beside `property`, or it reads back over it.
fn holds_as(class: &str, other: &str, property: &str) -> bool {
    other != property && value::saved_as(class, other).is_some_and(|(names, _)| names.iter().any(|n| n == property))
}

pub(crate) fn default(class: &str, property: &str) -> Option<&'static Variant> {
    let db = value::database();
    let mut current = db.classes.get(class);
    while let Some(descriptor) = current {
        if let Some(found) = descriptor.default_properties.get(property) {
            return Some(found);
        }
        current = descriptor.superclass.and_then(|s| db.classes.get(s));
    }
    None
}

/// Attributes the bridge keeps on ServerStorage, which files never hold.
const BRIDGE_MARKERS: [&str; 6] =
    [ID_ATTRIBUTE, "HangarToken", "HangarActive", "HangarPort", "HangarPlace", "HangarBase"];

/// Whether an attribute is a marker, not part of what files hold, as the bridge's `isMarker` has it:
/// the bridge's own, and `__` names other tools set (robloxstudio-mcp's `__MCPTopologyMode`).
pub(crate) fn is_marker(name: &str) -> bool {
    BRIDGE_MARKERS.contains(&name) || name.starts_with("__")
}

/// Drops marker attributes from every instance of a model Studio sent, so no file writeback writes
/// from it (a binary or XML model file included) holds them.
fn strip_markers(dom: &mut WeakDom) {
    let mut stack = vec![dom.root_ref()];
    while let Some(r) = stack.pop() {
        let Some(instance) = dom.get_by_ref_mut(r) else { continue };
        stack.extend(instance.children().iter().copied());
        let Some(Variant::Attributes(attributes)) = instance.properties.get_mut(&"Attributes".into()) else {
            continue;
        };
        if attributes.iter().any(|(key, _)| is_marker(key)) {
            let mut kept = Attributes::new();
            for (key, value) in attributes.iter().filter(|(key, _)| !is_marker(key)) {
                kept.insert(key.clone(), value.clone());
            }
            *attributes = kept;
        }
    }
}

/// Attributes without markers, strings as text.
fn clean_attributes(attributes: &Attributes) -> BTreeMap<String, Variant> {
    attributes.iter().filter(|(key, _)| !is_marker(key)).map(|(key, value)| (key.clone(), text(value))).collect()
}

/// Attributes as Studio's copy decides them: without markers or Rojo's reference attributes, which
/// writeback keeps in files as they are (see `Plan::refs`).
fn own_attributes(attributes: &Attributes) -> Attributes {
    let mut out = Attributes::new();
    for (key, value) in clean_attributes(attributes).into_iter().filter(|(key, _)| !is_reference_attribute(key)) {
        out.insert(key, value);
    }
    out
}

/// Studio's attributes `new` (None: none) with Rojo's reference attributes as `old` holds them.
/// None when that leaves none.
fn with_references(old: Option<&Variant>, new: Option<&Variant>) -> Option<Variant> {
    let mut out = Attributes::new();
    if let Some(Variant::Attributes(new)) = new {
        for (key, value) in new.iter().filter(|(key, _)| !is_reference_attribute(key)) {
            out.insert(key.clone(), value.clone());
        }
    }
    if let Some(Variant::Attributes(old)) = old {
        for (key, value) in old.iter().filter(|(key, _)| is_reference_attribute(key)) {
            out.insert(key.clone(), value.clone());
        }
    }
    (!out.is_empty()).then_some(Variant::Attributes(out))
}

/// A JSON "attributes" object (`new`) with Rojo's reference attributes as `old` holds them.
fn keep_references(old: Option<&Value>, new: &mut Map<String, Value>) {
    new.retain(|key, _| !is_reference_attribute(key));
    if let Some(Value::Object(old)) = old {
        let kept = old.iter().filter(|(key, _)| is_reference_attribute(key));
        new.extend(kept.map(|(key, value)| (key.clone(), value.clone())));
    }
}

/// Put Studio's `attributes` in a meta or model JSON object `map`, under "attributes", with Rojo's
/// reference attributes as the file held them. Argon keeps attributes as a property ("Attributes"
/// in `properties_key`), which is folded in and goes: left there, one Studio removed would read
/// back.
fn put_attributes(map: &mut Map<String, Value>, properties_key: &str, mut attributes: Map<String, Value>) {
    let properties = map.get_mut(properties_key).and_then(Value::as_object_mut);
    let mut old = match properties.and_then(|properties| properties.remove("Attributes")) {
        Some(Value::Object(nested)) => nested,
        _ => Map::new(),
    };
    if let Some(Value::Object(top)) = map.get("attributes") {
        old.extend(top.clone());
    }
    keep_references(Some(&Value::Object(old)), &mut attributes);
    match attributes.is_empty() {
        true => drop(map.remove("attributes")),
        false => drop(map.insert("attributes".into(), Value::Object(attributes))),
    }
    if map.get(properties_key).and_then(Value::as_object).is_some_and(Map::is_empty) {
        map.remove(properties_key);
    }
}

/// Set (or with None remove) string attributes in a meta or model JSON object.
fn edit_attributes(map: &mut Map<String, Value>, edits: &[(String, Option<String>)]) {
    let mut attributes = match map.remove("attributes") {
        Some(Value::Object(attributes)) => attributes,
        _ => Map::new(),
    };
    for (key, value) in edits {
        match value {
            Some(value) => drop(attributes.insert(key.clone(), json!(value))),
            None => drop(attributes.remove(key)),
        }
    }
    if !attributes.is_empty() {
        map.insert("attributes".into(), Value::Object(attributes));
    }
}

/// A string attribute the files give a node.
fn attribute_of<'n>(node: &'n Node, key: &str) -> Option<&'n str> {
    match node.props.get("Attributes")? {
        Variant::Attributes(attributes) => crate::snapshot::attribute_text(attributes.get(key)?),
        _ => None,
    }
}

/// A string read back from a binary file as a BinaryString, as text.
fn text(value: &Variant) -> Variant {
    match value {
        Variant::BinaryString(bytes) => match std::str::from_utf8(bytes.as_ref()) {
            Ok(text) => Variant::String(text.to_string()),
            Err(_) => value.clone(),
        },
        other => other.clone(),
    }
}

fn quantize(color: &Color3) -> [u8; 3] {
    let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    [q(color.r), q(color.g), q(color.b)]
}

/// Whether two values are the same once their spelling is set aside: a Color3 and the
/// Color3uint8 Studio keeps it as, text and binary strings, attributes in any order.
fn same(a: &Variant, b: &Variant) -> bool {
    use Variant as V;
    match (a, b) {
        (V::Color3(c), V::Color3uint8(u)) | (V::Color3uint8(u), V::Color3(c)) => quantize(c) == [u.r, u.g, u.b],
        (V::String(_), V::BinaryString(_)) | (V::BinaryString(_), V::String(_)) => text(a) == text(b),
        (V::Attributes(x), V::Attributes(y)) => {
            let (x, y) = (clean_attributes(x), clean_attributes(y));
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        (V::Content(c), V::ContentId(id)) | (V::ContentId(id), V::Content(c)) => {
            c.as_uri().unwrap_or("") == AsRef::<str>::as_ref(id)
        }
        (V::Content(x), V::Content(y)) => x == y || (x.as_uri().unwrap_or("") == y.as_uri().unwrap_or("")),
        (V::Float32(x), V::Float64(y)) | (V::Float64(y), V::Float32(x)) => *x == *y as f32,
        (V::Int32(x), V::Int64(y)) | (V::Int64(y), V::Int32(x)) => i64::from(*x) == *y,
        (V::Enum(e), V::EnumItem(item)) | (V::EnumItem(item), V::Enum(e)) => e.to_u32() == item.value,
        (V::Float32(x), V::Float32(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => a == b,
    }
}

/// The properties Studio's copy of an instance changed against its files: (name, value), None
/// when it went back to the class default. Source, refs and properties files do not hold are left
/// out. One newer than the reflection database counts where the files hold it.
pub(crate) fn changed<'v>(
    node: &Node,
    copy: impl Iterator<Item = (&'v str, &'v Variant)>,
) -> Vec<(String, Option<Variant>)> {
    let class = node.class.as_str();
    let mut out = Vec::new();
    for (key, studio) in copy {
        if key == "Source" || matches!(studio, Variant::Ref(_)) || !written(class, key, true) {
            continue;
        }
        // Rojo's reference attributes stay as the files have them (see `Plan::refs`).
        let own = |value: &Variant| match value {
            Variant::Attributes(a) => Variant::Attributes(own_attributes(a)),
            other => text(other),
        };
        let studio = own(studio);
        let fallback = default(class, key);
        let Some(files) = node.props.get(key).or(fallback).map(own) else { continue };
        if same(&studio, &files) {
            continue;
        }
        // RunContext may come from a script's file name, so it is written even when default.
        let back = fallback.is_some_and(|d| same(&studio, d)) && key != "RunContext";
        if back && (!carried(class, key) || node.legacy_default(key)) {
            continue;
        }
        out.push((key.to_string(), (!back).then_some(studio)));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The properties files hold for a Studio instance: those written that differ from the class
/// default, attributes without markers. Refs are left out. `binary` keeps the ones newer than the
/// reflection database too.
fn kept<'v>(class: &str, props: impl Iterator<Item = (&'v str, &'v Variant)>, binary: bool) -> Props {
    let mut out = Props::default();
    for (key, value) in props {
        if matches!(value, Variant::Ref(_)) || !written(class, key, binary) {
            continue;
        }
        let value = match value {
            Variant::Attributes(a) => {
                let cleaned = clean_attributes(a);
                if cleaned.is_empty() {
                    continue;
                }
                let mut attributes = Attributes::new();
                for (k, v) in cleaned {
                    attributes.insert(k, v);
                }
                Variant::Attributes(attributes)
            }
            Variant::Tags(tags) if tags.is_empty() => continue,
            other => text(other),
        };
        // Without a known default, an empty string is taken as one (Studio's SerializedOverrides).
        let empty = matches!(&value, Variant::String(s) if s.is_empty());
        if default(class, key).map_or(empty, |d| same(d, &value)) {
            continue;
        }
        out.insert(key.into(), value);
    }
    out
}

/// A node from a Studio model, its properties trimmed to what a model file holds (`binary`, see
/// [`kept`]). Its refs, between its own instances, stay for [`reindex`].
fn clean(node: &mut Node, binary: bool) {
    let props = std::mem::take(&mut node.props);
    node.props = kept(&node.class, props.iter().map(|(k, v)| (k.as_str(), v)), binary);
    for child in node.children.iter_mut() {
        clean(Arc::make_mut(child), binary);
    }
}

/// The highest file index in a model file's subtree.
fn max_index(node: &Node) -> Option<u32> {
    node.children.iter().map(|child| max_index(child)).fold(node.file_index, Option::max)
}

/// Give instances from a Studio model the file indexes of a model file, from `first` on, so the
/// refs between them hold there.
fn reindex(node: &mut Node, file: &Path, first: u32) {
    node.owner = Some(file.into());
    node.file_index = node.file_index.map(|index| index + first);
    for index in node.refs.values_mut() {
        *index += first;
    }
    for child in node.children.iter_mut() {
        reindex(Arc::make_mut(child), file, first);
    }
}

/// A float as JSON in its shortest form (0.2, not 0.20000000298023224).
fn number(x: f32) -> Option<Value> {
    serde_json::from_str(&x.to_string()).ok()
}

/// A double as JSON, whole numbers without a fraction (12, not 12.0).
fn float64(x: f64) -> Option<Value> {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        return Some(json!(x as i64));
    }
    x.is_finite().then(|| json!(x))
}

fn numbers(xs: &[f32]) -> Option<Value> {
    xs.iter().map(|x| number(*x)).collect::<Option<Vec<_>>>().map(Value::Array)
}

/// A value fully qualified, `{"Vector3": [1, 2, 3]}`, as Rojo and Hangar read it. None for the
/// opaque types only a binary model keeps (an `AssetContentMap`, such as Terrain's voxel grid).
fn qualified(value: &Variant) -> Option<Value> {
    if matches!(
        value.ty(),
        VariantType::Ref
            | VariantType::SharedString
            | VariantType::UniqueId
            | VariantType::NetAssetRef
            | VariantType::SecurityCapabilities
            | VariantType::MaterialColors
            | VariantType::BinaryString
            | VariantType::AssetContentMap
    ) {
        return None;
    }
    serde_json::from_str(&serde_json::to_string(value).ok()?).ok()
}

/// The name of an Enum value, if the reflection database knows it.
fn enum_name(enum_name: &str, value: &Variant) -> Option<&'static str> {
    let number = match value {
        Variant::Enum(e) => e.to_u32(),
        Variant::EnumItem(item) => item.value,
        _ => return None,
    };
    let items = &value::database().enums.get(enum_name)?.items;
    items.iter().find(|(_, v)| **v == number).map(|(name, _)| name.as_ref())
}

/// A property value as a project file holds it, the way Rojo reads it back as the same value:
/// implicit where Rojo 7 reads that form (`[1, 2, 3]` for a Vector3, not a UDim2), else fully
/// qualified.
/// None when JSON cannot hold it.
pub(crate) fn json_value(class: &str, property: &str, value: &Variant) -> Option<Value> {
    use Variant as V;
    let ty = value::property_type(class, property);
    let value = match (value, &ty) {
        (V::Color3uint8(u), Some(DataType::Value(VariantType::Color3))) => {
            V::Color3(Color3::new(f32::from(u.r) / 255.0, f32::from(u.g) / 255.0, f32::from(u.b) / 255.0))
        }
        (other, _) => text(other),
    };
    let implicit = match (&ty, &value) {
        (Some(DataType::Enum(name)), V::Enum(_) | V::EnumItem(_)) => enum_name(name, &value).map(|n| json!(n)),
        (Some(DataType::Value(t)), _) if *t == value.ty() => match &value {
            V::Bool(b) => Some(json!(b)),
            V::String(s) => Some(json!(s)),
            V::Int32(n) => Some(json!(n)),
            V::Int64(n) => Some(json!(n)),
            V::Float32(x) => number(*x),
            V::Float64(x) => float64(*x),
            V::Vector2(v) => numbers(&[v.x, v.y]),
            V::Vector3(v) => numbers(&[v.x, v.y, v.z]),
            V::Color3(c) => numbers(&[c.r, c.g, c.b]),
            V::CFrame(c) | V::OptionalCFrame(Some(c)) => {
                let (p, o) = (c.position, c.orientation);
                numbers(&[p.x, p.y, p.z, o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z])
            }
            V::Tags(tags) => Some(json!(tags.iter().collect::<Vec<_>>())),
            V::ContentId(id) => Some(json!(AsRef::<str>::as_ref(id))),
            V::Content(c) => c.as_uri().map(|uri| json!(uri)),
            V::Font(font) => Some(json!({
                "family": font.family,
                "weight": serde_json::to_value(font.weight).ok()?,
                "style": serde_json::to_value(font.style).ok()?,
            })),
            _ => None,
        },
        _ => None,
    };
    let json = implicit.or_else(|| qualified(&value))?;
    // Only what reads back as the same value.
    value::property(class, property, &json).ok().filter(|back| same(back, &value)).map(|_| json)
}

/// An attribute value as JSON: booleans, numbers and strings plain, anything else fully
/// qualified. None when JSON cannot hold it.
fn attribute_json(value: &Variant) -> Option<Value> {
    let value = text(value);
    let json = match &value {
        Variant::Bool(b) => json!(b),
        Variant::String(s) => json!(s),
        Variant::Float64(x) => float64(*x)?,
        other => qualified(other)?,
    };
    value::attribute(&json).ok().filter(|back| same(back, &value)).map(|_| json)
}

/// A node as a `.model.json` instance. Properties JSON cannot hold are left out and listed in
/// `lost` as (instance name, property).
fn node_json(node: &Node, root: bool, lost: &mut Vec<(String, String)>) -> Value {
    let mut out = Map::new();
    if !root {
        out.insert("name".into(), json!(node.name));
    }
    out.insert("className".into(), json!(node.class));
    let mut properties = Map::new();
    let mut attributes = Map::new();
    for (key, value) in &node.props {
        if let Variant::Attributes(a) = value {
            for (k, v) in clean_attributes(a) {
                match attribute_json(&v) {
                    Some(json) => drop(attributes.insert(k, json)),
                    None => lost.push((node.name.clone(), format!("the attribute {k}"))),
                }
            }
            continue;
        }
        if matches!(value, Variant::Ref(_)) {
            continue;
        }
        match json_value(&node.class, key, value) {
            Some(json) => drop(properties.insert(key.to_string(), json)),
            None => lost.push((node.name.clone(), key.to_string())),
        }
    }
    // Refs between instances of a Studio model; JSON holds them only as Rojo_Target attributes.
    lost.extend(node.refs.keys().map(|key| (node.name.clone(), key.clone())));
    if !properties.is_empty() {
        out.insert("properties".into(), Value::Object(properties));
    }
    if !attributes.is_empty() {
        out.insert("attributes".into(), Value::Object(attributes));
    }
    let children: Vec<Value> = node.children.iter().map(|c| node_json(c, false, lost)).collect();
    if !children.is_empty() {
        out.insert("children".into(), Value::Array(children));
    }
    Value::Object(out)
}

fn collect_refs(dom: &WeakDom, r: Ref, out: &mut HashSet<Ref>) {
    out.insert(r);
    for child in dom.get_by_ref(r).map(|i| i.children().to_vec()).unwrap_or_default() {
        collect_refs(dom, child, out);
    }
}

/// A Studio subtree as a `.model.json` instance, or None when JSON cannot hold it: a property
/// with no JSON form, or refs between its instances (welds, a model's PrimaryPart), which only a
/// binary model keeps.
fn dom_json(dom: &WeakDom, r: Ref, root: bool, inside: &HashSet<Ref>) -> Option<Value> {
    let instance = dom.get_by_ref(r)?;
    if instance.properties.values().any(|v| matches!(v, Variant::Ref(target) if inside.contains(target))) {
        return None;
    }
    let class = instance.class.as_str();
    let mut props = kept(class, instance.properties.iter().map(|(k, v)| (k.as_str(), v)), false);
    let mut out = Map::new();
    if !root {
        out.insert("name".into(), json!(instance.name));
    }
    out.insert("className".into(), json!(class));
    if let Some(Variant::Attributes(a)) = props.remove("Attributes") {
        let attributes = clean_attributes(&a)
            .into_iter()
            .map(|(k, v)| Some((k, attribute_json(&v)?)))
            .collect::<Option<Map<_, _>>>()?;
        out.insert("attributes".into(), Value::Object(attributes));
    }
    let properties = props
        .into_iter()
        .map(|(k, v)| Some((k.to_string(), json_value(class, &k, &v)?)))
        .collect::<Option<Map<_, _>>>()?;
    if !properties.is_empty() {
        out.insert("properties".into(), Value::Object(properties));
    }
    let children =
        instance.children().iter().map(|c| dom_json(dom, *c, false, inside)).collect::<Option<Vec<Value>>>()?;
    if !children.is_empty() {
        out.insert("children".into(), Value::Array(children));
    }
    Some(Value::Object(out))
}

// ------------------------------------------------------------- files

// A project file is edited in place (see `Plan::project_node`) through jsonc-parser's CST, which
// keeps what Hangar does not change byte for byte. Values go in as Hangar writes them inline.

/// A property's value in a project file as JSON; None when it is missing or does not parse.
fn cst_json(prop: Option<CstObjectProp>) -> Option<Value> {
    parse_json(&prop?.value()?.to_string()).ok()
}

/// Whether two JSON values are the same, numbers by value (`1` and `1.0` alike).
fn same_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_json(x, y)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same_json(v, w)))
        }
        _ => a == b,
    }
}

/// Set `key` of `object` to `value`, written on one line, appended when the object lacks it. A
/// value already the same stays as it is written.
fn cst_set(object: &CstObject, key: &str, value: &Value) {
    let prop = match object.get(key) {
        Some(prop) if cst_json(Some(prop.clone())).is_some_and(|old| same_json(&old, value)) => return,
        Some(prop) => {
            prop.set_value(CstInputValue::String(String::new()));
            prop
        }
        None => object.append(key, CstInputValue::String(String::new())),
    };
    // The placeholder string's raw text is the value, as `inline` writes it.
    if let Some(text) = prop.value().and_then(|value| value.as_string_lit()) {
        text.set_raw_value(inline(value));
    }
}

/// The object `key` of a project node `object` holds, made after the node's `$` keys, before its
/// children, when it has none (or holds something else).
fn cst_object(object: &CstObject, key: &str) -> CstObject {
    if let Some(found) = object.object_value(key) {
        return found;
    }
    if let Some(prop) = object.get(key) {
        prop.remove();
    }
    let props = object.properties();
    let index = props.iter().take_while(|p| p.decoded_name().is_some_and(|n| n.starts_with('$'))).count();
    object.insert(index, key, CstInputValue::Object(Vec::new()));
    object.object_value(key).expect("just inserted")
}

/// Make the object `key` of a project node hold `entries`: keys it lacks go, the rest are set
/// (see `cst_set`). Without entries the key goes.
fn cst_entries(object: &CstObject, key: &str, entries: &Map<String, Value>) {
    if entries.is_empty() {
        object.get(key).into_iter().for_each(CstObjectProp::remove);
        return;
    }
    let target = cst_object(object, key);
    for prop in target.properties() {
        if !prop.decoded_name().is_some_and(|name| entries.contains_key(&name)) {
            prop.remove();
        }
    }
    for (name, value) in entries {
        cst_set(&target, name, value);
    }
}

/// Columns a nested value may fill on one line before it is broken up.
const WIDTH: usize = 100;

/// JSON the way people write project files: the top level broken into lines, nested values on one
/// line (`[4, 4, 4]`, `{ "name": "Box", "className": "Part" }`) while they fit in `WIDTH`.
fn pretty(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    lines(value, 0, &mut out);
    out.push('\n');
    out.into_bytes()
}

fn inline(value: &Value) -> String {
    match value {
        Value::Array(a) if !a.is_empty() => format!("[{}]", a.iter().map(inline).collect::<Vec<_>>().join(", ")),
        Value::Object(o) if !o.is_empty() => {
            let fields: Vec<String> =
                o.iter().map(|(k, v)| format!("{}: {}", Value::from(k.as_str()), inline(v))).collect();
            format!("{{ {} }}", fields.join(", "))
        }
        other => other.to_string(),
    }
}

/// `value` broken into lines at `depth`; nested values stay inline when they fit after `prefix`.
fn lines(value: &Value, depth: usize, out: &mut String) {
    let (open, close, items): (char, char, Vec<(String, &Value)>) = match value {
        Value::Array(a) if !a.is_empty() => ('[', ']', a.iter().map(|v| (String::new(), v)).collect()),
        Value::Object(o) if !o.is_empty() => {
            ('{', '}', o.iter().map(|(k, v)| (format!("{}: ", Value::from(k.as_str())), v)).collect())
        }
        other => return out.push_str(&inline(other)),
    };
    let pad = "  ".repeat(depth + 1);
    out.push(open);
    for (i, (prefix, v)) in items.iter().enumerate() {
        out.push_str(if i == 0 { "\n" } else { ",\n" });
        out.push_str(&pad);
        out.push_str(prefix);
        let one = inline(v);
        if pad.len() + prefix.len() + one.len() <= WIDTH {
            out.push_str(&one);
        } else {
            lines(v, depth + 1, out);
        }
    }
    out.push('\n');
    out.push_str(&"  ".repeat(depth));
    out.push(close);
}

fn shown(base: &Path, path: &Path) -> String {
    path.strip_prefix(base).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// Whether moving `from` to `to` would replace another file or directory. Renaming in case alone
/// finds the file itself there on a case-insensitive disk, but another one on a case-sensitive
/// disk, which lists both names.
fn taken(from: &Path, to: &Path) -> bool {
    if !to.exists() {
        return false;
    }
    let (old, new) = (file_name(from), file_name(to));
    if from.parent() != to.parent() || old == new || old.to_lowercase() != new.to_lowercase() {
        return true;
    }
    let mut listed = std::fs::read_dir(to.parent().unwrap_or(Path::new("."))).into_iter().flatten().flatten();
    listed.any(|entry| entry.file_name().to_string_lossy() == new)
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn is_script(class: &str) -> bool {
    matches!(class, "Script" | "LocalScript" | "ModuleScript")
}

/// Whether `node` or what is in it comes from a `.server` or `.client` file, whose class
/// `emitLegacyScripts` decides.
fn suffixed(node: &Node) -> bool {
    let ambiguous = |path: &PathBuf| {
        let name = file_name(path);
        [".server.luau", ".server.lua", ".client.luau", ".client.lua"].iter().any(|suffix| name.ends_with(suffix))
    };
    node.paths.iter().any(ambiguous) || node.children.iter().any(|c| suffixed(c))
}

fn is_lua(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()), Some("lua" | "luau"))
}

fn is_model_file(name: &str) -> bool {
    name.ends_with(".model.json") || name.ends_with(".rbxm") || name.ends_with(".rbxmx")
}

/// The meta file beside `file` for its instance: the one the loader read, else a new one named as
/// the loader looks for it, after the instance (`Main.meta.json` for `Main.server.luau`, whatever
/// sync rule named it).
fn meta_for(dialect: Dialect, node: &Node, file: &Path) -> PathBuf {
    // A project node's name is its key in the project file, not the file's.
    let name = match (node.declared, &node.stem) {
        (true, _) => instance_name(dialect, file),
        (false, Some(stem)) => stem.clone(),
        (false, None) => node.name.clone(),
    };
    node.meta.clone().unwrap_or_else(|| file.with_file_name(format!("{name}.meta.json")))
}

/// The meta file of an instance made from the directory `dir`: the one the loader read, else its
/// `init.meta.json`.
fn dir_meta(node: &Node, dir: &Path) -> PathBuf {
    node.meta.clone().unwrap_or_else(|| dir.join("init.meta.json"))
}

/// Why `properties`, which the project leaves to Studio (see `Syncback`), are not written.
fn ignored(properties: &str) -> Refusal {
    Refusal::Declared(format!("the project's ignoreProperties leaves {properties} to Studio"))
}

/// A name as `Tree::instance_path` writes it: "/" and "\\" escaped by "\\".
fn path_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if matches!(ch, '/' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Whether two of `children` would need the same file (names alike but for case).
fn shared_names(dom: &WeakDom, children: &[Ref]) -> bool {
    let mut seen = HashSet::new();
    children.iter().filter_map(|c| dom.get_by_ref(*c)).any(|child| !seen.insert(child.name.to_lowercase()))
}

/// Whether a script is among an instance's descendants.
fn holds_script(dom: &WeakDom, r: Ref) -> bool {
    dom.descendants_of(r).skip(1).any(|instance| is_script(instance.class.as_str()))
}

/// Whether a meta file can hold all of a new instance's properties and attributes.
fn fits_json(class: &str, props: &Props) -> bool {
    props.iter().all(|(key, value)| match value {
        Variant::Attributes(a) => clean_attributes(a).values().all(|v| attribute_json(v).is_some()),
        value => json_value(class, key, value).is_some(),
    })
}

/// A Studio model with exactly one top-level instance.
fn read_model(bytes: &[u8]) -> Result<WeakDom, String> {
    let dom = crate::dom::read_binary(bytes).map_err(|e| format!("Studio's model could not be read: {e}"))?;
    match dom.root().children().len() {
        1 => Ok(dom),
        n => Err(format!("Studio's model holds {n} instances instead of one")),
    }
}

/// Characters no file name can hold on Windows (which also refuses control characters).
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Whether an instance name can be a file or directory name everywhere Rojo runs, and is not one
/// Rojo reads as something else (`init`).
fn check_name(name: &str) -> Result<(), String> {
    // Windows reserves the superscript digits too.
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6",
        "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7",
        "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
    ];
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let bad = name.is_empty()
        || name.chars().any(|c| FORBIDDEN.contains(&c) || c.is_control())
        || name.ends_with(['.', ' '])
        || RESERVED.contains(&stem.as_str())
        || stem == "INIT";
    match bad {
        true => Err(format!("\"{name}\" cannot be a file name")),
        false => Ok(()),
    }
}

/// The name an instance's files carry: its own, or under Argon's rules, where it can't be a file
/// name, the one Argon renames it to (see `clean_name`), its own then going in its meta file's
/// `originalName`. Rojo reads no `originalName`, so under its rules such a name is refused.
fn stem_for(dialect: Dialect, name: &str) -> Result<String, String> {
    match check_name(name) {
        Ok(()) => Ok(name.to_string()),
        Err(_) if dialect == Dialect::Argon => Ok(clean_name(name)),
        Err(why) => Err(why),
    }
}

/// A name that can't be a file name made into one, as Argon's `rename_instances` does: without the
/// characters a file name can't hold. Trailing dots and spaces go too, a name Windows reserves (or
/// `init`, which would read as its folder's) gets `_` after its first part, and nothing left is
/// `_`.
fn clean_name(name: &str) -> String {
    let kept: String = name.chars().filter(|c| !FORBIDDEN.contains(c) && !c.is_control()).collect();
    let kept = kept.trim_end_matches(['.', ' ']);
    if kept.is_empty() {
        return "_".into();
    }
    match check_name(kept) {
        Ok(()) => kept.to_string(),
        Err(_) => match kept.split_once('.') {
            Some((first, rest)) => format!("{first}_.{rest}"),
            None => format!("{kept}_"),
        },
    }
}

/// The name `dialect`'s built-in rules give the instance a file makes: `Main` for
/// `Main.server.luau`.
fn instance_name(dialect: Dialect, file: &Path) -> String {
    let stem = || file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    built_in(dialect, &file_name(file)).map_or_else(stem, |(_, name)| name)
}

/// `name` + `suffix` as a file name, if `dialect`'s built-in rules read it back as an instance
/// named `name` made as any file with that suffix is (under Rojo's, a ModuleScript named
/// "Door.server" would come back as a Script named "Door"), and not as its folder's init.
fn file_for(dialect: Dialect, name: &str, suffix: &str) -> Result<String, String> {
    let file = format!("{name}{suffix}");
    let made = built_in(dialect, &format!("_{suffix}")).map(|(middleware, _)| middleware);
    match built_in(dialect, &file) {
        Some((middleware, read)) if Some(middleware) == made && read == name && !built_in_init(dialect, &file) => {
            Ok(file)
        }
        _ => Err(format!("a file named {file} would not read back as {name}")),
    }
}

/// The file suffix for a new script, and the RunContext that suffix already gives it (None for
/// Legacy); None when no script file reads back as one, as a LocalScript where `emitLegacyScripts`
/// is off (Rojo's built-ins have no `.local` form). Only Rojo reads `.plugin`; elsewhere a Script
/// keeps a RunContext its suffix does not give in its meta file.
fn script_suffix(
    class: &str,
    context: Option<&str>,
    legacy: bool,
    dialect: Dialect,
) -> Option<(&'static str, Option<&'static str>)> {
    Some(match (class, context, legacy) {
        ("ModuleScript", ..) => (".luau", None),
        ("LocalScript", _, true) => (".client.luau", None),
        ("LocalScript", _, false) => return None,
        (_, Some("Plugin"), _) if dialect == Dialect::Rojo => (".plugin.luau", Some("Plugin")),
        (_, Some("Client"), false) => (".client.luau", Some("Client")),
        (_, _, false) => (".server.luau", Some("Server")),
        (_, _, true) => (".server.luau", None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_file_cant_hold_are_cleaned_into_ones_it_can() {
        let cleaned = ["What?", "A:B", "Door. ", "???", "CON", "con.backup", "init", "Fine"].map(clean_name);
        assert_eq!(cleaned, ["What", "AB", "Door", "_", "CON_", "con_.backup", "init_", "Fine"]);
        assert!(cleaned.iter().all(|name| check_name(name).is_ok()), "{cleaned:?}");
        assert_eq!(stem_for(Dialect::Argon, "What?"), Ok("What".to_string()));
        assert!(stem_for(Dialect::Rojo, "What?").is_err());
    }
}

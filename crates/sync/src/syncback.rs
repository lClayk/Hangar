//! Syncback without Studio (`hangar-sync syncback`, as Rojo 7.7's `rojo syncback`): a place or
//! model file stands in for a Studio. It is matched against the tree as a hydrate matches a Studio
//! (children by name and class, siblings alike by state first, then in order), and what differs
//! goes to the files as Keep Studio sends a Studio's version, through [`Tree::write_back`]: each
//! matched instance's Source, properties and references, each instance only the file has as an
//! addition where the files own the children, and each one only the files have as a removal. So
//! the ownership rules, the project's syncback rules and the journal hold as for an edit in Studio.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

use crate::diff::{ROOT_ID, child_ids, resolved_refs};
use crate::snapshot::Node;
use crate::writeback::changed;
use crate::{Change, FileChange, Format, Id, RefTarget, Skipped, Tree, WriteBack, dom, value};

/// Reads the place or model file at `path` for [`Tree::syncback`] by its extension: `.rbxl` and
/// `.rbxm` binary, `.rbxlx` and `.rbxmx` XML. Answers it and whether it is a place.
pub fn read_syncback_input(path: &Path) -> Result<(WeakDom, bool), String> {
    let shown = path.display();
    let format = Format::of(path).ok_or_else(|| format!("{shown}: syncback reads .rbxl, .rbxlx, .rbxm or .rbxmx"))?;
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    let dom = match format {
        Format::Rbxl | Format::Rbxm => dom::read_binary(&bytes),
        Format::Rbxlx | Format::Rbxmx => crate::snapshot::read_xml(&bytes),
    };
    Ok((dom.map_err(|e| format!("{shown}: {e}"))?, matches!(format, Format::Rbxl | Format::Rbxlx)))
}

/// What [`Tree::syncback`] wrote, or would write on a dry run.
#[derive(Debug, Default)]
pub struct SyncbackReport {
    /// The differences found, each a change to one instance (see the module docs).
    pub differences: usize,
    pub files: Vec<FileChange>,
    /// What was left out, and why, each once.
    pub skipped: Vec<Skipped>,
    /// A file could not be read or written, so running again may write more.
    pub failed: bool,
}

impl SyncbackReport {
    fn add(&mut self, done: WriteBack) {
        self.failed |= done.unwritten.iter().any(|change| !done.studio_only.contains(change));
        self.files.extend(done.files);
        for skipped in done.skipped.into_iter().chain(done.declared) {
            if !self.skipped.contains(&skipped) {
                self.skipped.push(skipped);
            }
        }
    }
}

impl Tree {
    /// Writes what `input` (a place when `place`, else a model of one instance) holds that the files
    /// do not, journaling what it overwrites or deletes in `journal`; with `dry_run` it writes
    /// nothing and answers what it would write. A place needs a project rooted at a DataModel, a
    /// model one rooted at anything else, as `build` makes them. References into instances this
    /// writes new go once those have ids, in a second batch.
    pub fn syncback(
        &mut self,
        input: &WeakDom,
        place: bool,
        journal: Option<&Path>,
        dry_run: bool,
    ) -> Result<SyncbackReport, String> {
        let first = self.syncback_changes(input, place)?;
        let differences = first.changes.len() + first.unwritable.len();
        let mut report = SyncbackReport { differences, skipped: first.unwritable, ..SyncbackReport::default() };
        if first.changes.is_empty() {
            return Ok(report);
        }
        if dry_run {
            report.add(self.plan_back(&first.changes));
            return Ok(report);
        }
        report.add(self.write_back(&first.changes, journal, &|_| {}));
        if first.later {
            let second = self.syncback_changes(input, place)?;
            let refs: Vec<Change> =
                second.changes.into_iter().filter(|change| matches!(change, Change::Refs { .. })).collect();
            if !refs.is_empty() {
                report.add(self.write_back(&refs, journal, &|_| {}));
            }
        }
        Ok(report)
    }

    /// The changes that make the files hold `input` (see `syncback`).
    fn syncback_changes(&self, input: &WeakDom, place: bool) -> Result<Planned, String> {
        let root_is_place = self.root.class == "DataModel";
        let start = match (place, root_is_place) {
            (true, true) => input.root_ref(),
            (false, false) => match input.root().children() {
                [one] => *one,
                many => {
                    return Err(format!(
                        "a model for syncback holds one instance at its root; this one has {}",
                        many.len()
                    ));
                }
            },
            (true, false) => {
                return Err(format!("{} is a model project; sync back an .rbxm or .rbxmx", self.root.name));
            }
            (false, true) => {
                return Err(format!("{} is a place project; sync back an .rbxl or .rbxlx", self.root.name));
            }
        };
        let start_class = input.get_by_ref(start).map(|i| i.class.as_str()).unwrap_or_default();
        if !place && start_class != self.root.class {
            return Err(format!("the model holds a {start_class}, but {} is a {}", self.root.name, self.root.class));
        }
        let mut walk =
            Walk { dom: input, pairs: Vec::new(), matched: HashMap::new(), removed: Vec::new(), added: Vec::new() };
        walk.pair(&self.root, ROOT_ID.to_string(), start);
        Ok(walk.changes(&self.root))
    }
}

/// What `syncback_changes` found: the changes, what could not be copied for one, and whether
/// references into what they add wait for a second batch.
struct Planned {
    changes: Vec<Change>,
    unwritable: Vec<Skipped>,
    later: bool,
}

/// Siblings alike (by class and name) with the same keys compared, by their state: the input
/// instances holding each, in order.
type ByState<'a> = HashMap<(&'a str, &'a str, Vec<String>), HashMap<Vec<u32>, VecDeque<Ref>>>;

/// Matches an input file against the tree as a hydrate matches a Studio.
struct Walk<'a> {
    dom: &'a WeakDom,
    /// Each matched node, with its id and its instance in the input.
    pairs: Vec<(Id, &'a Node, Ref)>,
    /// Each matched instance's node id.
    matched: HashMap<Ref, Id>,
    /// Nodes the input lacks, outermost only.
    removed: Vec<Id>,
    /// Instances only the input has where the files own the children, with their parent's id.
    added: Vec<(Id, Ref)>,
}

impl<'a> Walk<'a> {
    /// Pair `node` (the node `id`) with the input instance `r`, then their children: by name and
    /// class, an exact state first among siblings alike, then in order.
    fn pair(&mut self, node: &'a Node, id: Id, r: Ref) {
        self.matched.insert(r, id.clone());
        if node.class != "DataModel" {
            self.pairs.push((id.clone(), node, r));
        }
        let dom = self.dom;
        let Some(instance) = dom.get_by_ref(r) else { return };
        let mut kinds: HashMap<(&str, &str), Vec<Ref>> = HashMap::new();
        for child in instance.children() {
            if let Some(c) = dom.get_by_ref(*child) {
                kinds.entry((c.class.as_str(), c.name.as_str())).or_default().push(*child);
            }
        }
        let mut claimed: HashSet<Ref> = HashSet::new();
        let mut hits: Vec<Option<Ref>> = vec![None; node.children.len()];
        // Each kind's siblings by state, per key set, worked out once.
        let mut states: ByState = HashMap::new();
        for (hit, child) in hits.iter_mut().zip(node.children.iter()) {
            let Some(alike) = kinds.get(&(child.class.as_str(), child.name.as_str())).filter(|list| list.len() > 1)
            else {
                continue;
            };
            let keys = dom::compared(child);
            let by_state = states.entry((&child.class, &child.name, keys.clone())).or_insert_with(|| {
                let mut by_state: HashMap<Vec<u32>, VecDeque<Ref>> = HashMap::new();
                for each in alike {
                    by_state.entry(dom::state(&bare(dom, *each), &keys)).or_default().push_back(*each);
                }
                by_state
            });
            let Some(same) = by_state.get_mut(&dom::state(child, &keys)) else { continue };
            while let Some(each) = same.pop_front() {
                if claimed.insert(each) {
                    *hit = Some(each);
                    break;
                }
            }
        }
        for (hit, child) in hits.iter_mut().zip(node.children.iter()) {
            let alike = kinds.get(&(child.class.as_str(), child.name.as_str()));
            if hit.is_none()
                && let Some(each) = alike.and_then(|list| list.iter().find(|each| !claimed.contains(*each)))
            {
                claimed.insert(*each);
                *hit = Some(*each);
            }
        }
        let ids = child_ids(&id, &node.children);
        for ((hit, child), child_id) in hits.into_iter().zip(node.children.iter()).zip(ids) {
            match hit {
                Some(each) => self.pair(child, child_id, each),
                // Studio makes every service, so one a place file leaves out is no removal.
                None if node.class == "DataModel" => {}
                None => self.removed.push(child_id),
            }
        }
        let files_own = !node.ignore_unknown && node.class != "DataModel";
        for child in instance.children().iter().filter(|each| files_own && !claimed.contains(*each)) {
            let studio_own = node.class == "Workspace"
                && dom.get_by_ref(*child).is_some_and(|c| matches!(c.class.as_str(), "Terrain" | "Camera"));
            if !studio_own {
                self.added.push((id.clone(), *child));
            }
        }
    }

    /// The changes, in the order Keep Studio sends them: removals, additions, then each matched
    /// instance's Source, properties and references where they differ from the files.
    fn changes(self, root: &Node) -> Planned {
        let dom = self.dom;
        let mut changes: Vec<Change> = self.removed.into_iter().map(|id| Change::Removed { id }).collect();
        let mut unwritable = Vec::new();
        let mut new = HashSet::new();
        for (parent, r) in self.added {
            new.extend(dom.descendants_of(r).map(|i| i.referent()));
            match dom::write(dom, &[r]) {
                Ok(model) => changes.push(Change::Added { parent, model, holds: false }),
                Err(reason) => unwritable.push(Skipped { instance: path_of(dom, r), reason }),
            }
        }
        let files_refs = resolved_refs(root, ROOT_ID);
        let mut later = false;
        for (id, node, r) in &self.pairs {
            let Some(instance) = dom.get_by_ref(*r) else { continue };
            if let (Some(Variant::String(source)), Some(Variant::String(files))) =
                (instance.properties.get(&"Source".into()), node.props.get("Source"))
                && source != files
            {
                changes.push(Change::Source { id: id.clone(), source: source.clone() });
            }
            // A service or Terrain gives what a plugin can set, as the bridge sends a service's.
            let shared = value::is_service(&node.class) || node.class == "Terrain";
            let props = instance.properties.iter().map(|(key, value)| (key.as_str(), value));
            let props: Vec<(&str, &Variant)> = props
                .filter(|(key, value)| !matches!(value, Variant::Ref(_)) && (!shared || settable(&node.class, key)))
                .collect();
            if !changed(node, props.iter().copied()).is_empty() {
                match alone(&instance.name, &instance.class, &props) {
                    Ok(model) => changes.push(Change::Properties { id: id.clone(), model: Some(model) }),
                    Err(reason) => unwritable.push(Skipped { instance: path_of(dom, *r), reason }),
                }
            }
            let files = files_refs.get(id);
            let mut refs = Vec::new();
            for (key, value) in &instance.properties {
                let Variant::Ref(target) = value else { continue };
                if !dom::readable(&node.class, key, true) {
                    continue;
                }
                let studio = match self.matched.get(target) {
                    _ if target.is_none() => RefTarget::Nil,
                    Some(id) => RefTarget::Synced(id.clone()),
                    None if new.contains(target) => {
                        later = true;
                        continue;
                    }
                    None => RefTarget::Unsynced,
                };
                let at = files.and_then(|refs| refs.get(key.as_str()));
                let same = match (&studio, at) {
                    (RefTarget::Nil, None | Some(None)) => true,
                    (RefTarget::Synced(studio), Some(Some(files))) => studio == files,
                    // The files set none, and one outside them cannot be written: as a hydrate, alike.
                    (RefTarget::Unsynced, None) => true,
                    _ => false,
                };
                if !same {
                    refs.push((key.to_string(), studio));
                }
            }
            if !refs.is_empty() {
                changes.push(Change::Refs { id: id.clone(), refs });
            }
        }
        Planned { changes, unwritable, later }
    }
}

/// An input instance's path from below its DataModel, as a refusal names it.
fn path_of(dom: &WeakDom, r: Ref) -> String {
    let mut names = Vec::new();
    let mut at = dom.get_by_ref(r);
    while let Some(instance) = at.filter(|instance| instance.parent().is_some()) {
        names.push(instance.name.as_str());
        at = dom.get_by_ref(instance.parent());
    }
    names.reverse();
    names.join("/")
}

/// Whether syncback takes `key` of a service or Terrain: its attributes and tags, and what a plugin
/// can set that a save keeps, as the bridge sends a service's (bridge 25). Their voxels, colors and
/// other inner state never go to files.
fn settable(class: &str, key: &str) -> bool {
    matches!(key, "Attributes" | "Tags")
        || (!matches!(key, "Name" | "ShowDevelopmentGui") && value::saved(class, key) && value::scriptable(class, key))
}

/// An input instance as a node of its own, for its state (see `dom::state`): its properties, and
/// its references only as set or not.
fn bare(dom: &WeakDom, r: Ref) -> Node {
    let Some(instance) = dom.get_by_ref(r) else { return Node::default() };
    let mut node = Node::new(&instance.name, instance.class.as_str());
    for (key, value) in &instance.properties {
        match value {
            Variant::Ref(target) if target.is_some() => drop(node.refs.insert(key.to_string(), 0)),
            Variant::Ref(_) => {}
            value => drop(node.props.insert(key.to_string(), value.clone())),
        }
    }
    node
}

/// An rbxm of one instance named `name` of `class` with `props` and nothing in it, as the bridge
/// copies an instance alone.
fn alone(name: &str, class: &str, props: &[(&str, &Variant)]) -> Result<Vec<u8>, String> {
    let mut builder = InstanceBuilder::new(class).with_name(name);
    for (key, value) in props {
        builder = builder.with_property(*key, (*value).clone());
    }
    let mut out = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = out.root_ref();
    let one = out.insert(root, builder);
    dom::write(&out, &[one])
}

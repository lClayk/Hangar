//! Builds the instance tree from a Rojo project and the files it points at, following Rojo's rules
//! for which file becomes which instance.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use globset::{Glob, GlobMatcher};
use markdown::mdast::Node as Md;
use rbx_dom_weak::types::{Attributes, Enum, Tags, Variant};
use rbx_dom_weak::{AHashMap, Instance, WeakDom, types::Ref};

use crate::lua;
use crate::project::{DEFAULT_PROJECTS, JsonModel, Meta, PlaceRules, Project, ProjectNode, Syncback, parse_json_value};
use crate::props::Props;
use crate::spread::spread;
use crate::value;
use crate::vfs::{Kind, Listing, Parsed, Subtree, Vfs, normalize, read, shared_text};

/// One instance in the synced tree. Children are shared, so a file that did not change hands the
/// same subtree to every build and the diff skips it by pointer. Ids are not stored: they follow
/// from a node's place in the tree (see `diff::child_ids`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Node {
    pub name: String,
    pub class: String,
    /// Every property except `Name`, including `Source`, `Attributes` and `Tags`.
    pub props: Props,
    /// Ref properties of instances from a model file, pointing at another instance of that file by
    /// its [`Node::file_index`].
    pub refs: BTreeMap<String, u32>,
    pub file_index: Option<u32>,
    /// The id Rojo references resolve against (`$id`, a meta file's `id`).
    pub rojo_id: Option<String>,
    pub ignore_unknown: bool,
    /// Declared in a project file, so its name (and with no `$path`, its properties) live there.
    pub declared: bool,
    /// What its project node sets itself: `$properties` keys, and "Attributes" for `$attributes`.
    /// These stay in the project file even when the rest comes from its `$path`.
    pub project_props: Vec<String>,
    /// The file (or directory) this instance comes from.
    pub owner: Option<Arc<Path>>,
    /// The files that describe it, for the sourcemap.
    pub paths: Vec<PathBuf>,
    /// The meta file that applies to it (`Door.meta.json`, `init.meta.json`, or a file an Argon
    /// InstanceData rule names), which writeback edits.
    pub meta: Option<PathBuf>,
    /// Made by its directory's init file (`owner`), so its meta file and children are that
    /// directory's.
    pub init: bool,
    /// The name its file or directory gives it, where Argon's `originalName` in its meta file
    /// names it otherwise (a name a file can't hold).
    pub stem: Option<String>,
    pub children: ChildList,
}

/// A project mounting a model directly rebuilds the model's root on every script save.
/// Share its child list as well as the children themselves. Leaves need no allocation.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChildList(Option<Arc<Vec<Arc<Node>>>>);

impl std::ops::Deref for ChildList {
    type Target = [Arc<Node>];

    fn deref(&self) -> &Self::Target {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }
}

impl FromIterator<Arc<Node>> for ChildList {
    fn from_iter<I: IntoIterator<Item = Arc<Node>>>(iter: I) -> Self {
        let children: Vec<_> = iter.into_iter().collect();
        Self((!children.is_empty()).then(|| Arc::new(children)))
    }
}

impl ChildList {
    pub fn shared_with(&self, other: &Self) -> bool {
        std::ptr::eq(&**self, &**other)
    }

    pub fn edit(&mut self) -> &mut Vec<Arc<Node>> {
        Arc::make_mut(self.0.get_or_insert_default())
    }

    pub fn push(&mut self, child: Arc<Node>) {
        self.edit().push(child);
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, Arc<Node>> {
        self.0.as_mut().map(|v| Arc::make_mut(v).iter_mut()).unwrap_or_default()
    }

    pub fn take(&mut self) -> Vec<Arc<Node>> {
        self.0.take().map(Arc::unwrap_or_clone).unwrap_or_default()
    }
}

impl Node {
    pub fn new(name: &str, class: &str) -> Node {
        Node { name: name.to_string(), class: class.to_string(), ..Node::default() }
    }

    /// Whether the files share this instance with the place instead of owning it whole, as Rojo
    /// serves it: a service or Terrain, which Studio never makes twice, or a node with
    /// `$ignoreUnknownInstances` (the default without `$path`). A shared instance keeps the
    /// properties the files do not set, and its attributes and tags unless the files set either
    /// (see [`Node::sets_attributes`]). Its other children stay with `$ignoreUnknownInstances`.
    pub fn shared(&self) -> bool {
        value::is_service(&self.class) || self.class == "Terrain" || self.ignore_unknown
    }

    /// Whether the files set its attributes or tags, which they then own as one set.
    pub fn sets_attributes(&self) -> bool {
        self.props.contains_key("Attributes") || self.props.contains_key("Tags")
    }

    pub fn is_model_file(&self) -> bool {
        self.owner
            .as_deref()
            .and_then(Path::extension)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rbxm") || ext.eq_ignore_ascii_case("rbxmx"))
    }

    /// Old model exports can load as today's class default. Accept that reading in
    /// addition to the original token, without normalizing the stored model or explicit overrides.
    pub fn legacy_default(&self, key: &str) -> bool {
        let token = match (self.class.as_str(), key) {
            ("UIStroke", "BorderStrokePosition" | "StrokeSizingMode") => u32::MAX,
            ("Part", "FormFactor") => 0,
            _ => return false,
        };
        matches!(self.props.get(key), Some(Variant::Enum(e)) if e.to_u32() == token)
            && self.is_model_file()
            && !self.project_props.iter().any(|name| name == key)
    }

    /// What else Studio reads of a text object the files set TextScaled on and TextWrapped off for,
    /// as `(property, canonical value)`. Studio never holds both: TextScaled turns TextWrapped on,
    /// and TextWrapped off turns TextScaled off, so it keeps whichever was set last.
    pub fn scaled_unwrapped(&self) -> &'static [(&'static str, &'static str)] {
        let set = |key: &str| match self.props.get(key) {
            Some(Variant::Bool(on)) => Some(*on),
            _ => None,
        };
        match (set("TextScaled"), set("TextWrapped")) {
            (Some(true), Some(false)) => &[("TextScaled", "f"), ("TextWrapped", "t")],
            // Nothing turns TextScaled off here.
            (Some(true), None) => &[("TextWrapped", "t")],
            _ => &[],
        }
    }

    pub fn attributes_mut(&mut self) -> &mut Attributes {
        let slot = self.props.get_or_insert_with("Attributes", || Variant::Attributes(Attributes::new()));
        if !matches!(slot, Variant::Attributes(_)) {
            *slot = Variant::Attributes(Attributes::new());
        }
        match slot {
            Variant::Attributes(a) => a,
            _ => unreachable!(),
        }
    }

    /// The id Rojo references point at: `$id` or a meta `id`, else a `Rojo_Id` attribute.
    pub fn reference_id(&self) -> Option<&str> {
        self.rojo_id.as_deref().or_else(|| match self.props.get("Attributes") {
            Some(Variant::Attributes(a)) => attribute_text(a.get("Rojo_Id")?),
            _ => None,
        })
    }

    /// Everything used by the sourcemap, file and id lookups, and duplicate-id diagnostics.
    /// Compare siblings in order: a reorder can change positions without producing a patch.
    pub fn same_layout(&self, other: &Node) -> bool {
        self.name == other.name
            && self.class == other.class
            && self.paths == other.paths
            && self.owner == other.owner
            && self.init == other.init
            && self.reference_id() == other.reference_id()
            && (self.children.shared_with(&other.children)
                || (self.children.len() == other.children.len()
                    && self
                        .children
                        .iter()
                        .zip(other.children.iter())
                        .all(|(a, b)| Arc::ptr_eq(a, b) || a.same_layout(b))))
    }

    /// Sets the owner of a freshly parsed subtree (its children are not shared yet).
    fn set_owner(&mut self, owner: &Arc<Path>) {
        self.owner = Some(owner.clone());
        self.children.iter_mut().for_each(|c| Arc::make_mut(c).set_owner(owner));
    }
}

/// A string attribute's text (string attributes read back from binary files are BinaryStrings).
pub(crate) fn attribute_text(value: &Variant) -> Option<&str> {
    match value {
        Variant::String(s) => Some(s),
        Variant::BinaryString(b) => std::str::from_utf8(b.as_ref()).ok(),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ScriptKind {
    Server,
    Client,
    Plugin,
    Module,
    /// A LocalScript whatever `emitLegacyScripts` says: Rojo's `legacyClientScript`, and
    /// `.local.luau`, as Roblox's Script Sync names one.
    Local,
    /// A Script with the Legacy RunContext whatever `emitLegacyScripts` says: Rojo's
    /// `legacyServerScript`, and Script Sync's `.legacy.luau`.
    Legacy,
    /// A Script with the Server or Client RunContext whatever `emitLegacyScripts` says: Rojo's
    /// `runContextServerScript` and `runContextClientScript`.
    ServerContext,
    ClientContext,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Middleware {
    Script(ScriptKind),
    Project,
    JsonModel,
    Json,
    Toml,
    Yaml,
    Csv,
    Text,
    Rbxm,
    Rbxmx,
    Ignore,
    /// A meta file (Argon's InstanceData): no instance of its own, it sets another's class,
    /// properties and attributes (see `Builder::meta_file`).
    InstanceData,
    /// Argon's MsgpackModule: a ModuleScript returning the file's MessagePack value.
    Msgpack,
    /// Argon's RichStringValue: a StringValue holding the Markdown file as rich text.
    RichText,
}

impl Middleware {
    fn parse(name: &str) -> Option<Middleware> {
        use ScriptKind::*;
        Some(match name {
            "serverScript" => Middleware::Script(Server),
            "clientScript" => Middleware::Script(Client),
            "pluginScript" => Middleware::Script(Plugin),
            "moduleScript" => Middleware::Script(Module),
            "legacyClientScript" | "localScript" => Middleware::Script(Local),
            "legacyServerScript" | "legacyScript" => Middleware::Script(Legacy),
            "runContextServerScript" => Middleware::Script(ServerContext),
            "runContextClientScript" => Middleware::Script(ClientContext),
            "project" => Middleware::Project,
            "jsonModel" => Middleware::JsonModel,
            "json" => Middleware::Json,
            "toml" => Middleware::Toml,
            "yaml" => Middleware::Yaml,
            "csv" => Middleware::Csv,
            "text" => Middleware::Text,
            "rbxm" => Middleware::Rbxm,
            "rbxmx" => Middleware::Rbxmx,
            "ignore" => Middleware::Ignore,
            // Hangar's own names, for Argon's types Rojo lacks.
            "instanceData" => Middleware::InstanceData,
            "msgpack" => Middleware::Msgpack,
            "richText" => Middleware::RichText,
            _ => return None,
        })
    }

    /// Whether an `X.meta.json` beside the file applies to it.
    fn takes_meta(self) -> bool {
        matches!(
            self,
            Middleware::Script(_)
                | Middleware::Json
                | Middleware::Toml
                | Middleware::Yaml
                | Middleware::Csv
                | Middleware::Text
                | Middleware::Msgpack
                | Middleware::RichText
        )
    }
}

/// Maps file paths to a middleware. User rules match the path relative to their project's folder;
/// the built-in ones match the file name.
#[derive(Clone)]
struct Rule {
    /// Rojo's built-in suffix rules only need a glob to name meta files. An Argon rule
    /// with only a `childPattern` has no file glob either.
    glob: Option<GlobMatcher>,
    /// Argon's `childPattern`, matched against a file's name: that file in a directory makes the
    /// directory this rule's instance, or for an InstanceData rule is the directory's meta file.
    /// The built-in rules' inits are `INIT_FILES`, and their meta files `init.meta.json(c)`.
    child: Option<GlobMatcher>,
    exclude: Vec<GlobMatcher>,
    middleware: Middleware,
    /// Stripped from the file name to get the instance name; without it the last extension is.
    suffix: Option<String>,
    base: Option<PathBuf>,
}

impl Rule {
    /// What its globs match `path` against: the path below its project's folder, or for a built-in
    /// rule the file name.
    fn subject<'p>(&self, path: &'p Path) -> &'p Path {
        match &self.base {
            Some(base) => path.strip_prefix(base).unwrap_or(path),
            None => path.file_name().map_or(path, Path::new),
        }
    }

    fn excluded(&self, path: &Path) -> bool {
        let subject = self.subject(path);
        self.exclude.iter().any(|e| e.is_match(subject))
    }

    /// Whether the rule takes the file `path`: Rojo's built-ins by their literal suffix (a
    /// project's rules still come first), any other by its glob, less its excludes.
    fn takes(&self, path: &Path, dialect: Dialect) -> bool {
        if dialect == Dialect::Rojo && self.base.is_none() {
            let name = path.file_name().map_or(&[][..], |name| name.as_encoded_bytes());
            return self.suffix.as_ref().is_some_and(|suffix| name.ends_with(suffix.as_bytes()));
        }
        self.glob.as_ref().is_some_and(|glob| glob.is_match(self.subject(path))) && !self.excluded(path)
    }
}

/// The name of the instance the file `file_name` makes: without the rule's `suffix`, else without
/// its last extension.
fn stem<'f>(suffix: Option<&str>, file_name: &'f str) -> Option<&'f str> {
    match suffix.and_then(|suffix| file_name.strip_suffix(suffix)) {
        Some(stem) if !stem.is_empty() => Some(stem),
        _ => Path::new(file_name).file_stem()?.to_str(),
    }
}

/// What a file named `file_name` makes under `dialect`'s built-in rules, which writeback names new
/// files by: its middleware and the instance's name. None for a file they do not read.
pub(crate) fn built_in(dialect: Dialect, file_name: &str) -> Option<(Middleware, String)> {
    let rules = built_ins(dialect);
    let rule = rules.iter().find(|rule| rule.takes(Path::new(file_name), dialect))?;
    Some((rule.middleware, stem(rule.suffix.as_deref(), file_name)?.to_string()))
}

/// Whether a file named `file_name` in a folder makes the folder an instance (or names its meta
/// file) under `dialect`'s built-in rules: `init.luau`, and Argon's `.src.luau` and `.data.json`.
pub(crate) fn built_in_init(dialect: Dialect, file_name: &str) -> bool {
    match dialect {
        Dialect::Rojo => INIT_FILES.contains(&file_name),
        Dialect::Argon => {
            built_ins(dialect).iter().any(|rule| rule.child.as_ref().is_some_and(|c| c.is_match(file_name)))
        }
    }
}

const DEFAULT_RULES: &[(&str, Middleware)] = {
    use Middleware::*;
    use ScriptKind::*;
    &[
        (".server.luau", Script(Server)),
        (".server.lua", Script(Server)),
        (".client.luau", Script(Client)),
        (".client.lua", Script(Client)),
        (".plugin.luau", Script(Plugin)),
        (".plugin.lua", Script(Plugin)),
        (".local.luau", Script(Local)),
        (".local.lua", Script(Local)),
        (".legacy.luau", Script(Legacy)),
        (".legacy.lua", Script(Legacy)),
        (".luau", Script(Module)),
        (".lua", Script(Module)),
        (".project.json", Project),
        (".project.jsonc", Project),
        (".model.json", JsonModel),
        (".model.jsonc", JsonModel),
        (".meta.json", InstanceData),
        (".meta.jsonc", InstanceData),
        (".json", Json),
        (".jsonc", Json),
        (".toml", Toml),
        (".csv", Csv),
        (".txt", Text),
        (".rbxmx", Rbxmx),
        (".rbxm", Rbxm),
        (".yaml", Yaml),
        (".yml", Yaml),
    ]
};

/// Argon's built-in sync rules, in its order (`default_sync_rules` in Argon's constants.rs): pattern,
/// childPattern, middleware, suffix (without one the last extension is stripped) and excludes. The
/// `.src` childPatterns are Argon's legacy init files.
const ARGON_RULES: &[ArgonRule] = {
    use Middleware::*;
    use ScriptKind::*;
    &[
        ("*.project.json", "default.project.json", Project, None, &[]),
        ("*.data.json", ".data.json", InstanceData, None, &[]),
        ("*.meta.json", "init.meta.json", InstanceData, None, &[]),
        ("*.server.luau", "init.server.luau", Script(Server), Some(".server.luau"), &[]),
        ("*.client.luau", "init.client.luau", Script(Client), Some(".client.luau"), &[]),
        ("*.luau", "init.luau", Script(Module), None, &[]),
        ("*.server.luau", ".src.server.luau", Script(Server), Some(".server.luau"), &["init.server.luau"]),
        ("*.client.luau", ".src.client.luau", Script(Client), Some(".client.luau"), &["init.client.luau"]),
        ("*.luau", ".src.luau", Script(Module), None, &["init.luau"]),
        ("*.server.lua", "init.server.lua", Script(Server), Some(".server.lua"), &[]),
        ("*.client.lua", "init.client.lua", Script(Client), Some(".client.lua"), &[]),
        ("*.lua", "init.lua", Script(Module), None, &[]),
        ("*.server.lua", ".src.server.lua", Script(Server), Some(".server.lua"), &["init.server.lua"]),
        ("*.client.lua", ".src.client.lua", Script(Client), Some(".client.lua"), &["init.client.lua"]),
        ("*.lua", ".src.lua", Script(Module), None, &["init.lua"]),
        ("*.txt", "init.txt", Text, None, &[]),
        ("*.md", "init.md", RichText, None, &[]),
        ("*.csv", "init.csv", Csv, None, &[]),
        ("*.json", "init.json", Json, None, &["*.model.json", "*.data.json", "*.meta.json"]),
        ("*.toml", "init.toml", Toml, None, &[]),
        ("*.yaml", "init.yaml", Yaml, None, &[]),
        ("*.yml", "init.yml", Yaml, None, &[]),
        ("*.msgpack", "init.msgpack", Msgpack, None, &[]),
        ("*.model.json", "init.model.json", JsonModel, Some(".model.json"), &[]),
        ("*.rbxm", "init.rbxm", Rbxm, None, &[]),
        ("*.rbxmx", "init.rbxmx", Rbxmx, None, &[]),
    ]
};

type ArgonRule = (&'static str, &'static str, Middleware, Option<&'static str>, &'static [&'static str]);

/// Whose rules turn files into instances. Hangar reads a project as Rojo does, unless Argon syncs
/// the place or its toolchain lists Argon (`hangar_server::hangar_dialect`). Argon has built-in rules of its own (`ARGON_RULES`), a project's `syncRules` replace
/// them rather than coming first, and a nested project starts afresh rather than adding its
/// `ignoreGlobs` to its parent's. In both, a nested project's `syncRules` and `emitLegacyScripts`
/// are its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Rojo,
    Argon,
}

/// Files that turn their directory into the instance they describe, in order of preference (Rojo's;
/// Argon's are its rules' childPatterns).
pub(crate) const INIT_FILES: &[&str] = &[
    "init.server.luau",
    "init.server.lua",
    "init.client.luau",
    "init.client.lua",
    "init.plugin.luau",
    "init.plugin.lua",
    "init.local.luau",
    "init.local.lua",
    "init.legacy.luau",
    "init.legacy.lua",
    "init.luau",
    "init.lua",
    "init.csv",
];

/// `globIgnorePaths` of one project: the last matching pattern wins, `!` re-includes.
pub(crate) struct Ignore {
    base: PathBuf,
    globs: Vec<(GlobMatcher, bool)>,
}

/// Whether any of `ignores` leaves out `path`.
fn ignored_by(ignores: &[Ignore], path: &Path) -> bool {
    ignores.iter().any(|ignore| {
        let Ok(relative) = path.strip_prefix(&ignore.base) else { return false };
        let mut ignored = false;
        for (glob, negated) in &ignore.globs {
            if glob.is_match(relative) {
                ignored = !negated;
            }
        }
        ignored
    })
}

/// How the files under a project node's `$path` are read, which writing new ones there follows:
/// the `emitLegacyScripts` and `globIgnorePaths` of the project that reads them (a nested
/// project's own).
pub(crate) struct PathRules {
    pub legacy: bool,
    ignores: Arc<Vec<Ignore>>,
}

impl PathRules {
    /// Whether the project's `globIgnorePaths` leave out `path`.
    pub fn ignores(&self, path: &Path) -> bool {
        ignored_by(&self.ignores, path)
    }
}

/// What applies while snapshotting inside a project (nested projects add to it).
#[derive(Clone)]
struct Ctx {
    rules: Arc<Vec<Rule>>,
    ignores: Arc<Vec<Ignore>>,
    legacy: bool,
    dialect: Dialect,
}

fn built_in_glob(pattern: &str) -> GlobMatcher {
    Glob::new(pattern).expect("built-in globs are valid").compile_matcher()
}

/// Argon's built-in rules (`ARGON_RULES`).
fn argon_rules() -> Vec<Rule> {
    let rules = ARGON_RULES.iter().map(|(pattern, child, middleware, suffix, exclude)| Rule {
        glob: Some(built_in_glob(pattern)),
        child: Some(built_in_glob(child)),
        exclude: exclude.iter().map(|pattern| built_in_glob(pattern)).collect(),
        middleware: *middleware,
        suffix: suffix.map(str::to_string),
        base: None,
    });
    rules.collect()
}

/// The built-in globs are identical for every project and refresh. Only project rules need
/// compiling as part of a build.
fn built_ins(dialect: Dialect) -> Arc<Vec<Rule>> {
    static ARGON: LazyLock<Arc<Vec<Rule>>> = LazyLock::new(|| Arc::new(argon_rules()));
    static ROJO: LazyLock<Arc<Vec<Rule>>> = LazyLock::new(|| {
        Arc::new(
            DEFAULT_RULES
                .iter()
                .map(|(suffix, middleware)| Rule {
                    glob: (*middleware == Middleware::InstanceData).then(|| built_in_glob(&format!("*{suffix}"))),
                    child: (*middleware == Middleware::InstanceData).then(|| built_in_glob(&format!("init{suffix}"))),
                    exclude: Vec::new(),
                    middleware: *middleware,
                    suffix: Some(suffix.to_string()),
                    base: None,
                })
                .collect(),
        )
    });
    match dialect {
        Dialect::Rojo => ROJO.clone(),
        Dialect::Argon => ARGON.clone(),
    }
}

impl Ctx {
    fn root(dialect: Dialect) -> Ctx {
        let rules = built_ins(dialect);
        // Rojo 7 (and Argon) emit Script/LocalScript unless a project says otherwise.
        Ctx { rules, ignores: Arc::new(Vec::new()), legacy: true, dialect }
    }

    /// The context inside `project`, whose folder is `dir`, and why each sync rule it skips is
    /// skipped (one Hangar has no middleware for, or under Rojo's rules a `childPattern` for a model,
    /// whose directory form Hangar can't write back); the others still apply.
    fn enter(&self, project: &Project, dir: &Path) -> Result<(Ctx, Vec<String>), String> {
        let glob = |pattern: &str| Glob::new(pattern).map(|g| g.compile_matcher()).map_err(|e| e.to_string());
        let (mut rules, mut skipped) = (Vec::new(), Vec::new());
        for rule in &project.sync_rules {
            let named = rule.pattern.as_ref().or(rule.child.as_ref()).map_or("", String::as_str);
            let middleware = rule.use_.clone().and_then(|name| {
                let unknown = || format!("the sync rule for {named} uses unknown {name}");
                let middleware = Middleware::parse(&name).ok_or_else(unknown)?;
                // Argon makes a folder with an `init.rbxm` that model, holding the folder's other
                // files; its rules are only ever read, never written back through.
                let has_init = middleware.takes_meta()
                    || matches!(middleware, Middleware::Project | Middleware::InstanceData)
                    || self.dialect == Dialect::Argon;
                if rule.child.is_some() && !has_init {
                    return Err(format!(
                        "the sync rule for {named} has a childPattern for {name}, which has no init file"
                    ));
                }
                Ok(middleware)
            });
            let middleware = match middleware {
                Ok(middleware) => middleware,
                Err(why) => {
                    skipped.push(format!("{why}, so it is skipped"));
                    continue;
                }
            };
            rules.push(Rule {
                glob: rule.pattern.as_deref().map(glob).transpose()?,
                child: rule.child.as_deref().map(glob).transpose()?,
                exclude: rule.exclude.iter().map(|pattern| glob(pattern)).collect::<Result<_, _>>()?,
                middleware,
                suffix: rule.suffix.clone(),
                base: Some(dir.to_path_buf()),
            });
        }
        let ctx_rules = match self.dialect {
            // Argon: the project's rules alone, even when Hangar skips them all, else its built-ins.
            Dialect::Argon if project.sync_rules.is_empty() => built_ins(self.dialect),
            Dialect::Argon => Arc::new(rules),
            // Rojo: the project's rules, then the built-ins (no base); not its parent's.
            Dialect::Rojo if rules.is_empty() => built_ins(self.dialect),
            Dialect::Rojo => {
                rules.extend(built_ins(self.dialect).iter().cloned());
                Arc::new(rules)
            }
        };
        let own = match project.glob_ignore_paths.is_empty() {
            true => None,
            false => {
                let globs = project
                    .glob_ignore_paths
                    .iter()
                    .map(|p| match p.strip_prefix('!') {
                        Some(rest) => Ok((glob(rest)?, true)),
                        None => Ok((glob(p)?, false)),
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Some(Ignore { base: dir.to_path_buf(), globs })
            }
        };
        let ignores = match (self.dialect, own) {
            (Dialect::Argon, own) => Arc::new(own.into_iter().collect()),
            (Dialect::Rojo, None) => self.ignores.clone(),
            (Dialect::Rojo, Some(own)) => {
                let mut all: Vec<Ignore> =
                    self.ignores.iter().map(|i| Ignore { base: i.base.clone(), globs: i.globs.clone() }).collect();
                all.push(own);
                Arc::new(all)
            }
        };
        // Each project starts at its own `emitLegacyScripts`, else true, in Rojo as in Argon.
        let legacy = project.emit_legacy_scripts.unwrap_or(true);
        Ok((Ctx { rules: ctx_rules, ignores, legacy, dialect: self.dialect }, skipped))
    }

    fn ignored(&self, path: &Path) -> bool {
        ignored_by(&self.ignores, path)
    }

    fn rule(&self, path: &Path) -> Option<&Rule> {
        self.rules.iter().find(|rule| rule.takes(path, self.dialect))
    }

    /// The file in `dir` (one of `files`, by name) that a rule's `childPattern` makes the
    /// directory's init, and its rule. Rules apply in order, as for files.
    fn child_rule(&self, dir: &Path, files: &[&str]) -> Option<(PathBuf, &Rule)> {
        self.rules.iter().filter(|rule| rule.middleware != Middleware::InstanceData).find_map(|rule| {
            let child = rule.child.as_ref()?;
            let mut paths = files.iter().filter(|name| child.is_match(name)).map(|name| dir.join(name));
            paths.find(|path| !rule.excluded(path) && !self.ignored(path)).map(|path| (path, rule))
        })
    }

    /// The InstanceData rules, which name meta files: a project's own (Argon's) before Rojo's.
    fn meta_rules(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().filter(|rule| rule.middleware == Middleware::InstanceData)
    }

    /// Whether `name` is a directory's meta file, as an InstanceData rule's `childPattern` names it.
    fn is_meta_init(&self, name: &str) -> bool {
        self.meta_rules().any(|rule| rule.child.as_ref().is_some_and(|child| child.glob().glob() == name))
    }
}

/// One build of the tree. Collects errors that are not a file failing to parse, and every path the
/// tree depends on, for the watcher.
pub(crate) struct Builder<'a> {
    pub vfs: &'a mut Vfs,
    pub errors: Vec<(PathBuf, String)>,
    pub roots: Vec<PathBuf>,
    /// The root project's `emitLegacyScripts`, for naming script files Studio adds.
    pub legacy: bool,
    /// How each project node's `$path` is read (a nested project's by its own rules), for writing
    /// the files Studio adds there.
    pub path_rules: HashMap<PathBuf, PathRules>,
    /// The root project's place rules.
    pub places: PlaceRules,
    /// The root project's syncback rules.
    pub syncback: Arc<Syncback>,
    dialect: Dialect,
    loading: Arc<Vec<PathBuf>>,
    /// The class a project node gives the `$path` directory being read, so an init.meta.json
    /// that sets its properties without "className" can be told what to add.
    class_hint: Option<String>,
    /// The real paths of the folders the walk followed a link out of, outermost first (see
    /// `Builder::linked`).
    links: Vec<PathBuf>,
}

impl<'a> Builder<'a> {
    pub fn new(vfs: &'a mut Vfs, dialect: Dialect) -> Self {
        Builder {
            vfs,
            errors: Vec::new(),
            roots: Vec::new(),
            legacy: true,
            path_rules: HashMap::new(),
            places: PlaceRules::default(),
            syncback: Arc::default(),
            dialect,
            loading: Arc::default(),
            class_hint: None,
            links: Vec::new(),
        }
    }

    fn error(&mut self, path: &Path, message: impl Into<String>) {
        self.errors.push((path.to_path_buf(), message.into()));
    }

    /// The root project's tree, or `None` when it never loaded.
    pub fn build(&mut self, project_file: &Path) -> Option<Node> {
        self.project(&Ctx::root(self.dialect), project_file)
    }

    /// A project's tree, named after the project.
    fn project(&mut self, ctx: &Ctx, file: &Path) -> Option<Node> {
        if self.loading.iter().any(|p| p == file) {
            self.error(file, "the project includes itself");
            return None;
        }
        self.roots.push(file.to_path_buf());
        let parsed = self.vfs.load(file, Middleware::Project, self.dialect)?;
        let Parsed::Project(project) = &*parsed else { return None };
        let dir = file.parent()?.to_path_buf();
        let ctx = match ctx.enter(project, &dir) {
            Ok((ctx, skipped)) => {
                skipped.into_iter().for_each(|why| self.error(file, why));
                ctx
            }
            Err(e) => {
                self.error(file, e);
                ctx.clone()
            }
        };
        if self.loading.is_empty() {
            self.legacy = ctx.legacy;
            self.places = project.places.clone();
            self.syncback = project.syncback.clone();
        }
        Arc::make_mut(&mut self.loading).push(file.to_path_buf());
        let node = self.project_node(&ctx, file, &dir, &project.name, &project.tree, None);
        Arc::make_mut(&mut self.loading).pop();
        // After its `$path`'s files, as Rojo's sourcemap lists them.
        node.map(|mut node| {
            node.paths.push(file.to_path_buf());
            node
        })
    }

    fn project_node(
        &mut self,
        ctx: &Ctx,
        file: &Path,
        dir: &Path,
        name: &str,
        spec: &ProjectNode,
        parent_class: Option<&str>,
    ) -> Option<Node> {
        let (mut base, mut missing) = (None, None);
        if let Some((relative, optional)) = &spec.path {
            let full = normalize(&dir.join(relative));
            self.roots.push(full.clone());
            match self.vfs.kind(&full) {
                // As in Rojo, a node with a class of its own stays, from the project file alone.
                None if *optional => {
                    if spec.class_name.is_none() && !inferred_class(name, parent_class) {
                        return None;
                    }
                }
                None => {
                    self.error(file, format!("{name}: $path {relative} does not exist"));
                    missing = Some(full);
                }
                Some(kind) => {
                    // Before its files, so a nested project at the same path has the last word.
                    let rules = PathRules { legacy: ctx.legacy, ignores: ctx.ignores.clone() };
                    self.path_rules.insert(full.clone(), rules);
                    if !ctx.ignored(&full) {
                        if kind == Kind::Dir {
                            self.read_ahead(ctx, &full);
                        }
                        self.class_hint = spec
                            .class_name
                            .clone()
                            .or_else(|| inferred_class(name, parent_class).then(|| name.to_string()));
                        base = self.path(ctx, &full, kind);
                        self.class_hint = None;
                        if base.is_none() {
                            self.error(file, format!("{name}: $path {relative} is not a file type Rojo syncs"));
                        }
                    }
                }
            }
        }
        let class = match (&spec.class_name, &base) {
            (Some(class), Some(b)) if b.class != "Folder" && &b.class != class => {
                self.error(
                    file,
                    format!(
                        "{name}: $className is {class} but $path is a {}; with both, $path must be a Folder",
                        b.class
                    ),
                );
                b.class.clone()
            }
            (Some(class), _) => class.clone(),
            // A node named after a service is that service, unless its $path says otherwise.
            (None, Some(b)) if b.class != "Folder" => b.class.clone(),
            (None, _) if inferred_class(name, parent_class) => name.to_string(),
            (None, Some(b)) => b.class.clone(),
            (None, None) => {
                if spec.path.is_none() {
                    self.error(file, format!("{name} has neither $className nor $path"));
                }
                "Folder".to_string()
            }
        };
        let from_path = base.is_some();
        let mut node = base.unwrap_or_default();
        node.name = name.to_string();
        node.class = class;
        node.declared = true;
        if !from_path {
            // A missing `$path` stays the owner, so writes there can say it is missing.
            node.owner = Some(missing.unwrap_or_else(|| file.to_path_buf()).into());
        }
        let (keys, errors) = value::properties(&node.class, &spec.properties, &mut node.props);
        for (_, e) in errors {
            self.error(file, format!("{name}: {e}"));
        }
        node.project_props = keys;
        let mut errors = Vec::new();
        if !spec.attributes.is_empty() {
            value::attributes(node.attributes_mut(), &spec.attributes, &mut errors);
            node.project_props.push("Attributes".into());
        }
        for e in errors {
            self.error(file, format!("{name}: {e}"));
        }
        // Argon's `$tags`, over a "Tags" property as in Argon.
        if let Some(tags) = &spec.tags {
            node.props.insert("Tags".into(), Variant::Tags(Tags::from(tags.clone())));
            node.project_props.push("Tags".into());
        }
        node.ignore_unknown =
            spec.ignore_unknown_instances.unwrap_or(if spec.path.is_some() { node.ignore_unknown } else { true });
        if let Some(id) = &spec.id {
            node.rojo_id = Some(id.clone());
        }
        for (child_name, child) in &spec.children {
            if let Some(child) = self.project_node(ctx, file, dir, child_name, child, Some(&node.class.clone())) {
                node.children.push(Arc::new(child));
            }
        }
        Some(node)
    }

    fn path(&mut self, ctx: &Ctx, path: &Path, kind: Kind) -> Option<Node> {
        match kind {
            Kind::Dir => self.dir(ctx, path),
            Kind::Link => self.linked(ctx, path),
            Kind::File => self.file(ctx, path, None),
        }
    }

    /// The directory a symlink or junction leads to, as Rojo follows it, unless it leads back into
    /// a folder the walk is in: one to its own folder would be followed until paths grow too long,
    /// and two of them would fork the walk at every level. Such a link is left out with an error.
    /// A folder the walk is in lies on the real path of the link's folder, or of a folder the walk
    /// followed another link out of.
    fn linked(&mut self, ctx: &Ctx, path: &Path) -> Option<Node> {
        let target = std::fs::canonicalize(path).ok()?;
        let here = std::fs::canonicalize(path.parent()?).ok()?;
        if self.links.iter().chain([&here]).any(|folder| folder.starts_with(&target)) {
            self.error(path, "it links to a folder that holds it, so it is not followed");
            return None;
        }
        self.links.push(here);
        self.read_ahead(ctx, path);
        let node = self.dir(ctx, path);
        self.links.pop();
        node
    }

    /// Lists the directories under `dir` and reads and parses the files in them, several at once,
    /// before the walk asks for each: one small file after another, opening a project is mostly
    /// waiting. Only ahead: the walk decides what the tree reads, and reads itself what this left out
    /// (what a nested project or a link holds, which reads ahead as it is reached).
    fn read_ahead(&mut self, ctx: &Ctx, dir: &Path) {
        if !self.vfs.reads_many() {
            return;
        }
        enum Job {
            Dir(PathBuf),
            File(PathBuf, Middleware),
        }
        enum Found {
            Dir(PathBuf, Arc<Listing>),
            File(PathBuf, Middleware, Box<crate::vfs::Read>),
        }
        let (vfs, loading) = (&*self.vfs, &self.loading);
        let found = spread(vec![Job::Dir(dir.to_path_buf())], |job, more| match job {
            Job::File(path, how) => {
                let read = read(&path, how, ctx.dialect);
                Some(Found::File(path, how, Box::new(read)))
            }
            Job::Dir(dir) => {
                let cached = vfs.listed(&dir).cloned();
                let new = cached.is_none();
                let list = cached.unwrap_or_else(|| Arc::new(Listing::read(&dir)));
                let project =
                    |(name, kind): &(String, Kind)| *kind == Kind::File && DEFAULT_PROJECTS.contains(&name.as_str());
                if !list.iter().any(project) {
                    for (name, kind) in list.iter() {
                        let path = dir.join(name);
                        if ctx.ignored(&path) || vfs.has(&path, loading) {
                            continue;
                        }
                        match (kind, ctx.rule(&path).map(|rule| rule.middleware)) {
                            (Kind::Dir, _) => more.push(Job::Dir(path)),
                            (Kind::Link, _) | (_, None | Some(Middleware::Ignore)) => {}
                            (Kind::File, Some(how)) => more.push(Job::File(path, how)),
                        }
                    }
                }
                new.then_some(Found::Dir(dir, list))
            }
        });
        for found in found {
            match found {
                Found::Dir(dir, list) => self.vfs.list_ahead(dir, list),
                Found::File(path, how, read) => self.vfs.read_ahead(path, how, read),
            }
        }
    }

    fn dir(&mut self, ctx: &Ctx, dir: &Path) -> Option<Node> {
        let hint = self.class_hint.take();
        let list = self.vfs.list(dir);
        let has = |name: &str| list.iter().any(|(n, k)| n == name && *k == Kind::File);
        let rojo = ctx.dialect == Dialect::Rojo;
        if rojo && let Some(project) = DEFAULT_PROJECTS.iter().find(|&&name| has(name)) {
            return self.project(ctx, &dir.join(project));
        }
        let name = dir.file_name()?.to_str()?.to_string();
        // A rule's childPattern first (a project's, or any of Argon's), then Rojo's init files.
        let files: Vec<&str> = list.iter().filter(|(_, k)| *k == Kind::File).map(|(n, _)| n.as_str()).collect();
        let init = match ctx.child_rule(dir, &files) {
            Some((file, rule)) if rule.middleware == Middleware::Project => return self.project(ctx, &file),
            Some((file, rule)) => Some((file, rule.middleware)),
            None if !rojo => None,
            None => INIT_FILES
                .iter()
                .filter(|f| has(f))
                .map(|f| dir.join(f))
                .find(|f| !ctx.ignored(f))
                .and_then(|file| ctx.rule(&file).map(|rule| rule.middleware).map(|middleware| (file, middleware))),
        };
        let mut node = init
            .as_ref()
            .and_then(|(file, middleware)| {
                let mut node = self.file(ctx, file, Some((&name, *middleware)))?;
                node.init = true;
                // A directory's meta file is its init.meta.json, whatever its init file is named.
                if let Some(meta) = self.meta_file(ctx, dir, &name, true)
                    && !node.paths.contains(&meta)
                {
                    self.apply_meta(&mut node, &meta, None);
                }
                Some(node)
            })
            .unwrap_or_else(|| {
                let mut node = Node::new(&name, "Folder");
                node.owner = Some(dir.into());
                if let Some(meta) = self.meta_file(ctx, dir, &name, true) {
                    self.apply_meta(&mut node, &meta, hint.as_deref());
                }
                node
            });
        let init_file = init.as_ref().and_then(|(file, _)| file.file_name());
        for (entry, kind) in list.iter() {
            if (rojo && INIT_FILES.contains(&entry.as_str()))
                || ctx.is_meta_init(entry)
                || init_file.is_some_and(|file| file == entry.as_str())
            {
                continue;
            }
            if let Some(child) = self.child(ctx, &dir.join(entry), *kind) {
                node.children.push(child);
            }
        }
        Some(node)
    }

    /// A directory's entry, as `path` makes it. An entry unchanged since the last build comes back
    /// as the same subtree (see `Vfs::subtree`), so an edit rebuilds only the file and the
    /// directories that hold it. One that read a project file is never kept: its rules and
    /// `$path`s reach beyond it.
    fn child(&mut self, ctx: &Ctx, path: &Path, kind: Kind) -> Option<Arc<Node>> {
        if ctx.ignored(path) {
            return None;
        }
        if let Some(kept) = self.vfs.subtree(path, &self.loading) {
            self.errors.extend(kept.errors.iter().cloned());
            return Some(kept.node.clone());
        }
        let file = kind == Kind::File;
        let (errors, roots) = (self.errors.len(), self.roots.len());
        let node = Arc::new(self.path(ctx, path, kind)?);
        if self.roots.len() == roots {
            let errors = self.errors[errors..].to_vec();
            self.vfs.keep(path, Subtree { stack: self.loading.clone(), node: node.clone(), errors, file });
        }
        Some(node)
    }

    /// An init takes its directory's name and the child rule's middleware, even if the
    /// file itself has no matching rule. Its own suffix still selects its adjacent meta file.
    fn file(&mut self, ctx: &Ctx, path: &Path, init: Option<(&str, Middleware)>) -> Option<Node> {
        let rule = ctx.rule(path);
        let middleware = match init {
            Some((_, middleware)) => middleware,
            None => rule?.middleware,
        };
        let file_name = path.file_name()?.to_str()?;
        let stem = stem(rule.and_then(|r| r.suffix.as_deref()), file_name)?;
        let mut node = match middleware {
            Middleware::Ignore | Middleware::InstanceData => return None,
            Middleware::Project => return self.project(ctx, path),
            Middleware::Script(kind) => {
                // Rojo turns CRLF line endings into LF in scripts (only there).
                let text = self.text(path, middleware)?;
                let source = if text.contains('\r') { text.replace("\r\n", "\n") } else { text.to_string() };
                script(kind, ctx.legacy, source)
            }
            Middleware::Text => {
                let mut node = Node::new("", "StringValue");
                node.props.insert("Value".into(), Variant::String(self.text(path, middleware)?.to_string()));
                node
            }
            Middleware::RichText => {
                let mut node = Node::new("", "StringValue");
                node.props.insert("Value".into(), Variant::String(rich_text(&self.text(path, middleware)?)));
                node
            }
            _ => self.parsed(path, middleware)?,
        };
        node.name = init.map_or(stem, |(name, _)| name).to_string();
        node.owner.get_or_insert_with(|| path.into());
        node.paths = vec![path.to_path_buf()];
        if middleware.takes_meta()
            && let Some(meta) = self.meta_file(ctx, path, stem, false)
        {
            self.apply_meta(&mut node, &meta, None);
        }
        Some(node)
    }

    /// The meta file of the instance `name` made from the file `path`, or from the directory `path`
    /// when `dir`: the first that exists of those the InstanceData rules name, as Argon finds them.
    /// A rule's `pattern` names one beside the file, its `*` the instance's name (`Door.meta.json`),
    /// and its `childPattern` one in the directory (`init.meta.json`).
    fn meta_file(&mut self, ctx: &Ctx, path: &Path, name: &str, dir: bool) -> Option<PathBuf> {
        let mut metas = ctx.meta_rules().filter_map(|rule| match dir {
            true => Some(path.join(rule.child.as_ref()?.glob().glob())),
            false => {
                // Only the pattern's file name: its folders (`**/`) can't name a file beside this one.
                let pattern = rule.glob.as_ref()?.glob().glob();
                let file = pattern.rsplit('/').next().unwrap_or(pattern);
                Some(path.with_file_name(file.replace('*', name)))
            }
        });
        metas.find(|meta| self.vfs.kind(meta) == Some(Kind::File))
    }

    fn text(&mut self, path: &Path, how: Middleware) -> Option<Arc<str>> {
        match &*self.vfs.load(path, how, self.dialect)? {
            Parsed::Text { text, .. } => Some(text.clone()),
            _ => None,
        }
    }

    /// The node the file `path` parses to, as cached. Each build that reads a file that left parts
    /// out and still loaded (see `Parsed::Node`) lists them as its errors.
    fn parsed(&mut self, path: &Path, how: Middleware) -> Option<Node> {
        let parsed = self.vfs.load(path, how, self.dialect)?;
        let Parsed::Node(node, left) = &*parsed else { return None };
        left.iter().for_each(|e| self.error(path, e.clone()));
        Some(node.clone())
    }

    /// Applies a meta file, Rojo's or Argon's. `hint` is the class a project node gives this directory:
    /// as in Rojo, its properties still resolve as a Folder's unless the file sets "className".
    fn apply_meta(&mut self, node: &mut Node, path: &Path, hint: Option<&str>) {
        let Some(parsed) = self.vfs.load(path, Middleware::InstanceData, self.dialect) else { return };
        let Parsed::Meta(meta) = &*parsed else { return };
        node.paths.push(path.to_path_buf());
        node.meta = Some(path.to_path_buf());
        if let Some(name) = &meta.original_name {
            node.stem = Some(std::mem::replace(&mut node.name, name.clone()));
        }
        if let Some(class) = &meta.class_name {
            if node.class == "Folder" {
                node.class = class.clone();
            } else {
                self.error(path, "className only applies to a directory without an init script");
            }
        }
        // Argon's "tags"; a "Tags" property wins over them.
        if let Some(tags) = &meta.tags {
            node.props.insert("Tags".into(), Variant::Tags(Tags::from(tags.clone())));
        }
        let (_, errors) = value::properties(&node.class, &meta.properties, &mut node.props);
        for (key, e) in errors {
            let class = hint.filter(|c| node.class == "Folder" && *c != "Folder");
            let fits = |class: &&str| value::property(class, &key, &meta.properties[key.as_str()]).is_ok();
            let message = match class.filter(fits) {
                Some(class) => format!(
                    "{key} is a {class} property, but without \"className\" this file describes a Folder; \
                     add \"className\": \"{class}\" (Rojo needs it too)"
                ),
                None => e,
            };
            self.error(path, message);
        }
        let mut errors = Vec::new();
        if !meta.attributes.is_empty() {
            value::attributes(node.attributes_mut(), &meta.attributes, &mut errors);
        }
        for e in errors {
            self.error(path, e);
        }
        if let Some(ignore) = meta.ignore_unknown_instances {
            node.ignore_unknown = ignore;
        }
        if let Some(id) = &meta.id {
            node.rojo_id = Some(id.clone());
        }
    }
}

/// Whether a project node without `$className` takes its name as its class, as in Rojo: services
/// (only directly under the DataModel, so a `Packages` folder stays a Folder even though newer
/// Roblox versions have a Packages service), and StarterPlayer's script folders.
fn inferred_class(name: &str, parent_class: Option<&str>) -> bool {
    match parent_class {
        Some("DataModel") => value::is_service(name),
        Some("StarterPlayer") => matches!(name, "StarterPlayerScripts" | "StarterCharacterScripts"),
        Some("Workspace") => name == "Terrain",
        _ => false,
    }
}

/// What the file `path`, which holds `bytes`, parses to as `how`, every node of it owned by the
/// file. Depends on nothing else, so files parse in any order, several at once.
pub(crate) fn parse(how: Middleware, dialect: Dialect, path: &Path, bytes: &[u8]) -> Result<Parsed, String> {
    let mut left = Vec::new();
    let mut node = match how {
        Middleware::Script(_) | Middleware::Text | Middleware::RichText => return Ok(shared_text(text(bytes)?)),
        Middleware::InstanceData => return Ok(Parsed::Meta(Meta::parse(text(bytes)?)?)),
        Middleware::Project => return Ok(Parsed::Project(Project::parse(text(bytes)?, path)?)),
        Middleware::Ignore => return Ok(Parsed::Empty),
        Middleware::Msgpack => msgpack_module(bytes)?,
        Middleware::Json => match parse_json_value(text(bytes)?)? {
            Some(value) => data_module(lua::from_json(&value)),
            None => return Ok(Parsed::Empty),
        },
        Middleware::Toml => {
            let table: toml::Table = text(bytes)?.parse().map_err(|e: toml::de::Error| e.to_string())?;
            data_module(lua::from_toml(&toml::Value::Table(table)))
        }
        Middleware::Yaml => {
            let docs = yaml_rust2::YamlLoader::load_from_str(text(bytes)?).map_err(|e| e.to_string())?;
            data_module(docs.first().map(lua::from_yaml).unwrap_or(lua::Data::Nil))
        }
        Middleware::Csv => localization_table(text(bytes)?)?,
        Middleware::JsonModel => {
            let lenient = dialect == Dialect::Argon;
            let Some(model) = JsonModel::parse(text(bytes)?, lenient)? else { return Ok(Parsed::Empty) };
            json_model(&model, true, lenient.then_some(&mut left))?
        }
        Middleware::Rbxm => from_dom(crate::dom::read_binary(bytes)?)?,
        Middleware::Rbxmx => from_dom(read_xml(bytes)?)?,
    };
    node.set_owner(&path.into());
    Ok(Parsed::Node(node, left))
}

fn text(bytes: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(bytes).map_err(|_| "the file is not valid UTF-8".to_string())
}

pub(crate) fn enum_item(enum_name: &str, item: &str) -> Variant {
    let value = value::database().enums.get(enum_name).and_then(|e| e.items.get(item)).copied().unwrap_or(0);
    Variant::Enum(Enum::from_u32(value))
}

fn script(kind: ScriptKind, legacy: bool, source: String) -> Node {
    use ScriptKind::*;
    let (class, run_context) = match (kind, legacy) {
        (Server, true) | (Legacy, _) => ("Script", None),
        (Server, false) | (ServerContext, _) => ("Script", Some("Server")),
        (Client, true) | (Local, _) => ("LocalScript", None),
        (Client, false) | (ClientContext, _) => ("Script", Some("Client")),
        (Plugin, _) => ("Script", Some("Plugin")),
        (Module, _) => ("ModuleScript", None),
    };
    let mut node = Node::new("", class);
    node.props.insert("Source".into(), Variant::String(source));
    if let Some(context) = run_context {
        node.props.insert("RunContext".into(), enum_item("RunContext", context));
    }
    node
}

fn data_module(data: lua::Data) -> Node {
    let mut node = Node::new("", "ModuleScript");
    node.props.insert("Source".into(), Variant::String(lua::module_source(&data)));
    node
}

/// A `.msgpack` file as Argon's MsgpackModule makes it: a ModuleScript returning its value, empty
/// for an empty file.
fn msgpack_module(bytes: &[u8]) -> Result<Node, String> {
    if bytes.is_empty() {
        let mut node = Node::new("", "ModuleScript");
        node.props.insert("Source".into(), Variant::String(String::new()));
        return Ok(node);
    }
    let value = rmpv::decode::read_value(&mut &bytes[..]).map_err(|e| e.to_string())?;
    Ok(data_module(lua::from_msgpack(&value)))
}

/// Markdown as Roblox rich text, as Argon's RichStringValue writes it: headings and strong text
/// bold, emphasis and quotes italic, code in Roboto Mono, list items bulleted or numbered, links as
/// their text, images left out, and a blank line between blocks.
fn rich_text(text: &str) -> String {
    match markdown::to_mdast(text, &markdown::ParseOptions::default()) {
        Ok(root) => rich_blocks(md_children(&root)),
        // Plain Markdown always parses; only MDX can fail.
        Err(_) => rich_escape(text),
    }
}

const RICH_MONO: &str = "<font family='rbxasset://fonts/families/RobotoMono.json'>";

fn rich_blocks(blocks: &[Md]) -> String {
    let mut out = String::new();
    for block in blocks {
        match block {
            Md::Heading(_) => out.push_str(&format!("<b>{}</b>\n\n", rich_spans(md_children(block)))),
            Md::Paragraph(_) => out.push_str(&format!("{}\n\n", rich_spans(md_children(block)))),
            Md::Blockquote(_) => out.push_str(&format!("<i>{}</i>\n\n", rich_blocks(md_children(block)))),
            Md::Code(code) => out.push_str(&format!("{RICH_MONO}{}</font>\n\n", rich_escape(&code.value))),
            Md::List(list) => {
                for (i, item) in list.children.iter().enumerate() {
                    let prefix = if list.ordered { format!("{}.", i + 1) } else { "<b>\u{2022}</b>".to_string() };
                    out.push_str(&format!("{prefix} {}\n", rich_blocks(md_children(item))));
                }
                out.push('\n');
            }
            Md::Html(html) => out.push_str(&html.value),
            Md::ThematicBreak(_) => out.push_str("\n\n"),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn rich_spans(spans: &[Md]) -> String {
    let span_text = |span: &Md| match span {
        Md::Text(text) => rich_escape(&text.value),
        Md::Html(html) => rich_escape(&html.value),
        Md::Strong(_) => format!("<b>{}</b>", rich_spans(md_children(span))),
        Md::Emphasis(_) => format!("<i>{}</i>", rich_spans(md_children(span))),
        Md::InlineCode(code) => format!("{RICH_MONO}{}</font>", rich_escape(&code.value)),
        Md::Link(_) | Md::LinkReference(_) => rich_spans(md_children(span)),
        Md::Break(_) => "\n".to_string(),
        _ => String::new(),
    };
    spans.iter().map(span_text).collect()
}

fn md_children(node: &Md) -> &[Md] {
    node.children().map(Vec::as_slice).unwrap_or_default()
}

fn rich_escape(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    text.replace('\'', "&#8217;").replace('>', "&gt;")
}

/// A `.csv` file as a LocalizationTable: columns Key, Source, Context and Example, then one per locale.
/// As in Rojo, a column without a header and a row with neither a key nor a source are left out.
fn localization_table(text: &str) -> Result<Node, String> {
    #[derive(serde::Serialize)]
    struct Entry<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        key: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        context: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        example: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<&'a str>,
        values: BTreeMap<&'a str, &'a str>,
    }
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(text.as_bytes());
    let headers = reader.headers().map_err(|e| e.to_string())?.clone();
    let records = reader.records().collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    let entries: Vec<Entry> = records
        .iter()
        .map(|record| {
            let mut entry = Entry { key: None, context: None, example: None, source: None, values: BTreeMap::new() };
            for (header, value) in headers.iter().zip(record.iter()) {
                if header.is_empty() || value.is_empty() {
                    continue;
                }
                match header {
                    "Key" => entry.key = Some(value),
                    "Context" => entry.context = Some(value),
                    "Example" => entry.example = Some(value),
                    "Source" => entry.source = Some(value),
                    locale => {
                        entry.values.insert(locale, value);
                    }
                }
            }
            entry
        })
        .filter(|entry| entry.key.is_some() || entry.source.is_some())
        .collect();
    let mut node = Node::new("", "LocalizationTable");
    node.props.insert("Contents".into(), Variant::String(serde_json::to_string(&entries).map_err(|e| e.to_string())?));
    Ok(node)
}

/// A `.model.json` instance. Under Rojo's rules a property or attribute that does not read fails
/// the whole file, so it keeps its last good content, as `rojo build` fails; under Argon's (`left`
/// given) it is left out and listed there, and the rest loads, as Argon reads it. A child without
/// a name is named after its class, as in Rojo.
fn json_model(model: &JsonModel, root: bool, mut left: Option<&mut Vec<String>>) -> Result<Node, String> {
    let name = match (&model.name, root) {
        (_, true) => "",
        (Some(name), false) => name,
        (None, false) => &model.class_name,
    };
    let mut node = Node::new(name, &model.class_name);
    node.rojo_id = model.id.clone().filter(|_| root);
    if let Some(tags) = &model.tags {
        node.props.insert("Tags".into(), Variant::Tags(Tags::from(tags.clone())));
    }
    let (_, errors) = value::properties(&model.class_name, &model.properties, &mut node.props);
    let mut errors: Vec<String> = errors.into_iter().map(|(_, e)| e).collect();
    if !model.attributes.is_empty() {
        value::attributes(node.attributes_mut(), &model.attributes, &mut errors);
    }
    match left.as_deref_mut() {
        Some(left) => left.extend(errors.into_iter().map(|e| format!("{}: {e}", node_name(&node, root)))),
        None => {
            if let Some(e) = errors.into_iter().next() {
                return Err(e);
            }
        }
    }
    for child in &model.children {
        node.children.push(Arc::new(json_model(child, false, left.as_deref_mut())?));
    }
    Ok(node)
}

/// How a `.model.json` error names its instance: a child by its name, the file's root as the root.
fn node_name(node: &Node, root: bool) -> &str {
    if root { "the root" } else { &node.name }
}

/// Reads an XML model, keeping properties the reflection database does not know yet (a newer
/// Studio's), as Rojo does: dropped, they would be lost from builds and from the file on writeback.
pub(crate) fn read_xml(bytes: &[u8]) -> Result<WeakDom, String> {
    let options = rbx_xml::DecodeOptions::new().property_behavior(rbx_xml::DecodePropertyBehavior::ReadUnknown);
    rbx_xml::from_reader(bytes, options).map_err(|e| e.to_string())
}

/// The single top-level instance of an `.rbxm`/`.rbxmx` file. Refs inside the file are kept as
/// indexes into it, so re-reading the same file gives the same tree.
pub(crate) fn from_dom(dom: WeakDom) -> Result<Node, String> {
    let &[root] = dom.root().children() else {
        return Err(format!(
            "a model file must hold exactly one top-level instance, this one has {}",
            dom.root().children().len()
        ));
    };
    let mut indexes = AHashMap::default();
    for (i, instance) in dom.descendants_of(root).enumerate() {
        indexes.insert(instance.referent(), i as u32);
    }
    fn convert(from: &mut AHashMap<Ref, Instance>, referent: Ref, indexes: &AHashMap<Ref, u32>) -> Node {
        let mut instance = from.remove(&referent).expect("children exist");
        let mut node = Node::new("", instance.class.as_str());
        node.name = std::mem::take(&mut instance.name);
        node.file_index = indexes.get(&referent).copied();
        let refs = &mut node.refs;
        let props = std::mem::take(&mut instance.properties).into_iter().filter_map(|(key, value)| match value {
            Variant::Ref(target) => match indexes.get(&target) {
                Some(index) => {
                    refs.insert(key.to_string(), *index);
                    None
                }
                // A ref to outside the file can't be kept; it is nil, as a nil ref is.
                None => Some((key, Variant::Ref(Ref::none()))),
            },
            value => Some((key, value)),
        });
        node.props = props.collect();
        node.children = instance.children().iter().map(|c| Arc::new(convert(from, *c, indexes))).collect();
        node
    }
    let (_, mut instances) = dom.into_raw();
    Ok(convert(&mut instances, root, &indexes))
}

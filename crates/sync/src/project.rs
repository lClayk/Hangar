//! Rojo's file formats that describe instances: project files, `.meta.json` and `.model.json`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use globset::{Glob, GlobMatcher};
use serde_json::{Map, Value};

use crate::value;
use crate::vfs::normalize;

/// The files that make their folder a project, in Rojo's order of preference.
pub(crate) const DEFAULT_PROJECTS: [&str; 2] = ["default.project.json", "default.project.jsonc"];

/// Whether a file name is a Rojo project file's: `*.project.json` or `*.project.jsonc`.
pub fn is_project_file(name: &str) -> bool {
    name.ends_with(".project.json") || name.ends_with(".project.jsonc")
}

/// A project's name when its file gives none, as Rojo makes one up: a default project takes its
/// folder's name, any other its file's name without the extension.
fn fallback_name(file: &Path) -> Option<String> {
    let name = file.file_name()?.to_str()?;
    if DEFAULT_PROJECTS.contains(&name) {
        return Some(file.parent()?.file_name()?.to_str()?.to_string());
    }
    let stem = name.strip_suffix(".project.json").or_else(|| name.strip_suffix(".project.jsonc"))?;
    Some(stem.to_string())
}

/// What a host reads from a project file before serving it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub name: String,
    pub places: PlaceRules,
}

/// Which places a project syncs with, as Rojo restricts serving it, and the place it names as its
/// own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceRules {
    /// `servePlaceIds` (Argon's `placeIds`): when set, only Studios open on these places sync.
    pub serve: Option<Vec<u64>>,
    /// `blockedPlaceIds`: Studios open on these places never sync.
    pub blocked: Vec<u64>,
    /// `placeId`: the published place the project is (Rojo gives it to the Studio it serves).
    pub place: Option<u64>,
    /// `gameId`: its experience (Rojo gives it to the Studio it serves; Argon syncs only Studios of
    /// that experience).
    pub game: Option<u64>,
}

impl PlaceRules {
    /// Why a Studio open on `place_id` does not sync; None when it may. An unpublished place
    /// (PlaceId 0) always may: it is a place file, most often one built from the project itself.
    pub fn refusal(&self, place_id: u64) -> Option<String> {
        if place_id == 0 {
            return None;
        }
        if self.blocked.contains(&place_id) {
            return Some(format!("the project's blockedPlaceIds lists place {place_id}"));
        }
        let listed = self.serve.as_ref().is_none_or(|ids| ids.contains(&place_id));
        (!listed).then(|| format!("the project's servePlaceIds leaves place {place_id} out"))
    }
}

/// Reads a project file's name (made up as Rojo does when it has none) and place rules.
pub fn project_info(file: &Path) -> Result<ProjectInfo, String> {
    let shown = file.display();
    let bytes = std::fs::read(file).map_err(|e| format!("Could not read {shown}: {e}"))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("{shown} is not valid UTF-8"))?;
    let absolute = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
    let project = Project::parse(text, &absolute).map_err(|e| format!("{shown}: {e}"))?;
    Ok(ProjectInfo { name: project.name, places: project.places })
}

/// The folder roblox-ts compiles TypeScript into (`compilerOptions.outDir` of a tsconfig.json),
/// when `dir` holds a roblox-ts project: its package.json names roblox-ts or `@rbxts/` packages, or
/// it has rbxtsc installed. What is there is rbxtsc's to write.
pub(crate) fn roblox_ts_out(dir: &Path) -> Option<PathBuf> {
    let read = |name: &str| std::fs::read(dir.join(name)).ok().and_then(|bytes| String::from_utf8(bytes).ok());
    let tsconfig = parse_json(&read("tsconfig.json")?).ok()?;
    let out = tsconfig.get("compilerOptions")?.get("outDir")?.as_str()?;
    let package = read("package.json").is_some_and(|text| text.contains("\"roblox-ts\"") || text.contains("\"@rbxts/"));
    let installed = dir.join("node_modules").join(".bin").join("rbxtsc").exists();
    (package || installed).then(|| normalize(&dir.join(out)))
}

/// Parses JSON the way Rojo does: comments and trailing commas allowed.
pub(crate) fn parse_json(text: &str) -> Result<Value, String> {
    parse_json_value(text)?.ok_or_else(|| "file contains no JSON value".to_string())
}

/// Parses JSON as [`parse_json`] does; None for a file holding no value (empty, whitespace or
/// comments only), which a model, data or meta file may be.
pub(crate) fn parse_json_value(text: &str) -> Result<Option<Value>, String> {
    let options = jsonc_parser::ParseOptions::default();
    jsonc_parser::parse_to_serde_value(text, &options).map_err(|e| e.to_string())
}

/// A `*.project.json` (or `.jsonc`) file.
#[derive(Debug)]
pub(crate) struct Project {
    pub name: String,
    pub places: PlaceRules,
    pub tree: ProjectNode,
    pub glob_ignore_paths: Vec<String>,
    pub sync_rules: Vec<SyncRule>,
    pub emit_legacy_scripts: Option<bool>,
    pub syncback: Arc<Syncback>,
}

/// What two-way sync leaves in Studio, as Rojo's `syncbackRules` (`ignoreTrees`, `ignorePaths`,
/// `ignoreProperties`) and Argon's `syncback` (`ignoreGlobs`, `ignoreNames`, `ignoreClasses`,
/// `ignoreProperties`) leave it to their syncback. The root project's apply: writeback refuses
/// what they name, and leaves it out of what it adds.
#[derive(Debug, Default)]
pub(crate) struct Syncback {
    /// Instance paths from below the root ("ServerStorage/Secrets"): those, and what is in them.
    trees: Vec<String>,
    /// Globs on file paths from the project's folder (`X/**` matches `X` too), whether `!`
    /// re-includes (Rojo's), and the setting: the last match wins.
    paths: Vec<(GlobMatcher, bool, &'static str)>,
    names: Vec<String>,
    classes: Vec<String>,
    /// Properties by class, subclasses included (Rojo's), or of every class (Argon's, None).
    properties: Vec<(Option<String>, String)>,
}

impl Syncback {
    fn parse(map: &Map<String, Value>) -> Result<Syncback, String> {
        let mut rules = Syncback::default();
        let list = |settings: &Map<String, Value>, keys: &[&str], what: &str| {
            keys.iter().find_map(|key| settings.get(*key)).map_or(Ok(Vec::new()), |value| strings(value, what))
        };
        if let Some(settings) = map.get("syncbackRules") {
            let settings = object(settings, "syncbackRules")?;
            rules.trees = list(&settings, &["ignoreTrees"], "syncbackRules ignoreTrees")?;
            for pattern in list(&settings, &["ignorePaths"], "syncbackRules ignorePaths")? {
                let (negated, body) = match (pattern.strip_prefix('!'), pattern.strip_prefix('\\')) {
                    (Some(body), _) => (true, body),
                    (None, Some(body)) if body.starts_with('!') => (false, body),
                    _ => (false, pattern.as_str()),
                };
                rules.glob(body, negated, "syncbackRules ignorePaths")?;
            }
            if let Some(by_class) = settings.get("ignoreProperties") {
                for (class, names) in object(by_class, "syncbackRules ignoreProperties")? {
                    let names = strings(&names, "syncbackRules ignoreProperties entries")?;
                    rules.properties.extend(names.into_iter().map(|name| (Some(class.clone()), name)));
                }
            }
        }
        if let Some(settings) = map.get("syncback") {
            let settings = object(settings, "syncback")?;
            for pattern in list(&settings, &["ignoreGlobs", "excludeGlobs"], "syncback ignoreGlobs")? {
                rules.glob(&pattern, false, "syncback ignoreGlobs")?;
            }
            rules.names = list(&settings, &["ignoreNames", "skipInstanceNames"], "syncback ignoreNames")?;
            rules.classes = list(&settings, &["ignoreClasses"], "syncback ignoreClasses")?;
            let names = list(&settings, &["ignoreProperties"], "syncback ignoreProperties")?;
            rules.properties.extend(names.into_iter().map(|name| (None, name)));
        }
        Ok(rules)
    }

    fn glob(&mut self, pattern: &str, negated: bool, key: &'static str) -> Result<(), String> {
        let glob = |pattern: &str| match Glob::new(pattern) {
            Ok(glob) => Ok(glob.compile_matcher()),
            Err(e) => Err(format!("{key}: {e}")),
        };
        self.paths.push((glob(pattern)?, negated, key));
        if let Some(dir) = pattern.strip_suffix("/**") {
            self.paths.push((glob(dir)?, negated, key));
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.trees.is_empty()
            && self.paths.is_empty()
            && self.names.is_empty()
            && self.classes.is_empty()
            && self.properties.is_empty()
    }

    /// Why the instance at `path` (as `Tree::instance_path` writes it), named `name`, of `class`,
    /// stays in Studio; None when writeback may write it.
    pub fn instance(&self, path: &str, name: &str, class: &str) -> Option<String> {
        let under = |tree: &String| {
            path.strip_prefix(tree.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let key = if self.trees.iter().any(under) {
            "syncbackRules ignoreTrees"
        } else if self.names.iter().any(|n| n == name) {
            "syncback ignoreNames"
        } else if self.classes.iter().any(|c| c == class) {
            "syncback ignoreClasses"
        } else {
            return None;
        };
        Some(format!("the project's {key} leaves it to Studio"))
    }

    /// Why the file or directory at `relative` (from the project's folder) stays as it is.
    pub fn file(&self, relative: &Path) -> Option<String> {
        let mut found = None;
        for (glob, negated, key) in &self.paths {
            if glob.is_match(relative) {
                found = (!negated).then_some(*key);
            }
        }
        found.map(|key| format!("the project's {key} leaves it to Studio"))
    }

    /// Whether writeback leaves `class.property` to Studio.
    pub fn property(&self, class: &str, property: &str) -> bool {
        self.properties
            .iter()
            .any(|(of, name)| name == property && of.as_deref().is_none_or(|of| value::is_a(class, of)))
    }
}

/// One of a project's `syncRules`: Rojo's (`use`) or Argon's (`type`, `childPattern`, and `exclude`
/// as a list). It has a `pattern`, a `childPattern` or both.
#[derive(Debug)]
pub(crate) struct SyncRule {
    pub pattern: Option<String>,
    /// Argon's `childPattern`: a glob on a file's name that makes the file its directory's init
    /// (`main.server.luau` as `init.server.luau` is).
    pub child: Option<String>,
    pub exclude: Vec<String>,
    /// The Rojo middleware it uses; Err says why Hangar skips the rule, which the tree lists as an
    /// error of the project file rather than failing the project.
    pub use_: Result<String, String>,
    pub suffix: Option<String>,
}

/// The middleware an Argon sync rule `type` stands for, by its Rojo `use` name. Argon's types Rojo
/// lacks get Hangar's own names: `instanceData`, `richText` and `msgpack`. None for a type Hangar
/// does not know.
fn argon_type(name: &str) -> Option<&'static str> {
    Some(match name {
        "Project" => "project",
        "InstanceData" => "instanceData",
        "ServerScript" => "serverScript",
        "ClientScript" => "clientScript",
        "ModuleScript" => "moduleScript",
        "StringValue" => "text",
        "RichStringValue" => "richText",
        "LocalizationTable" => "csv",
        "JsonModule" => "json",
        "TomlModule" => "toml",
        "YamlModule" => "yaml",
        "MsgpackModule" => "msgpack",
        "JsonModel" => "jsonModel",
        "RbxmModel" => "rbxm",
        "RbxmxModel" => "rbxmx",
        _ => return None,
    })
}

/// One node of a project's `tree`. Children are sorted by name, as Rojo orders them.
#[derive(Debug, Default)]
pub(crate) struct ProjectNode {
    pub class_name: Option<String>,
    /// `$path`, and whether it was `{"optional": ...}`.
    pub path: Option<(String, bool)>,
    pub properties: Map<String, Value>,
    pub attributes: Map<String, Value>,
    /// Argon's `$tags`.
    pub tags: Option<Vec<String>>,
    /// `$ignoreUnknownInstances`, or Argon's `$keepUnknowns`.
    pub ignore_unknown_instances: Option<bool>,
    pub id: Option<String>,
    pub children: Vec<(String, ProjectNode)>,
}

fn string(value: &Value, what: &str) -> Result<String, String> {
    value.as_str().map(str::to_string).ok_or_else(|| format!("{what} must be a string"))
}

fn strings(value: &Value, what: &str) -> Result<Vec<String>, String> {
    let items = value.as_array().ok_or_else(|| format!("{what} must be an array"))?;
    items.iter().map(|v| string(v, &format!("{what} entries"))).collect()
}

fn object(value: &Value, what: &str) -> Result<Map<String, Value>, String> {
    value.as_object().cloned().ok_or_else(|| format!("{what} must be an object"))
}

impl Project {
    /// Parses the project file `file` holding `text`.
    pub fn parse(text: &str, file: &Path) -> Result<Project, String> {
        let value = parse_json(text)?;
        let map = value.as_object().ok_or("a project must be a JSON object")?;
        let name = match map.get("name") {
            Some(name) => string(name, "name")?,
            None => fallback_name(file).ok_or("the project has no \"name\"")?,
        };
        let place_ids = |key: &str| match map.get(key) {
            Some(Value::Array(ids)) => {
                let id = |id: &Value| id.as_u64().ok_or_else(|| format!("{key} entries must be place IDs"));
                ids.iter().map(id).collect::<Result<Vec<u64>, _>>().map(Some)
            }
            Some(Value::Null) | None => Ok(None),
            Some(_) => Err(format!("{key} must be an array")),
        };
        // An ID as a number, or as text (Argon's documentation writes `gameId` that way).
        let id = |key: &str| match map.get(key) {
            Some(Value::Null) | None => Ok(None),
            Some(value) => value
                .as_u64()
                .or_else(|| value.as_str()?.parse().ok())
                .map(Some)
                .ok_or_else(|| format!("{key} must be an ID")),
        };
        // Argon's `placeIds` is `servePlaceIds`, but an empty list there limits nothing.
        let serve = match place_ids("servePlaceIds")? {
            Some(ids) => Some(ids),
            None => place_ids("placeIds")?.filter(|ids| !ids.is_empty()),
        };
        let places = PlaceRules {
            serve,
            blocked: place_ids("blockedPlaceIds")?.unwrap_or_default(),
            place: id("placeId")?,
            game: id("gameId")?,
        };
        let tree = ProjectNode::parse(map.get("tree").ok_or("the project has no \"tree\"")?, "tree")?;
        // Argon calls globIgnorePaths ignoreGlobs, and emitLegacyScripts legacyScripts. Rojo refuses a
        // project with keys it does not know, so only an Argon project has these, and both are read.
        let mut glob_ignore_paths = Vec::new();
        for key in ["globIgnorePaths", "ignoreGlobs"] {
            match map.get(key) {
                Some(Value::Array(items)) => {
                    let entries = items.iter().map(|v| string(v, &format!("{key} entries")));
                    glob_ignore_paths.extend(entries.collect::<Result<Vec<_>, _>>()?);
                }
                Some(_) => return Err(format!("{key} must be an array")),
                None => {}
            }
        }
        let sync_rules = match map.get("syncRules") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|rule| {
                    let field = |key: &str| rule.get(key).map(|v| string(v, &format!("syncRules {key}"))).transpose();
                    let (pattern, child) = (field("pattern")?, field("childPattern")?);
                    let named = pattern.clone().or_else(|| child.clone()).ok_or("a sync rule has no \"pattern\"")?;
                    let exclude = match rule.get("exclude") {
                        Some(Value::Array(items)) => {
                            items.iter().map(|v| string(v, "syncRules exclude entries")).collect::<Result<_, _>>()?
                        }
                        Some(other) => vec![string(other, "syncRules exclude")?],
                        None => Vec::new(),
                    };
                    let use_ = match (field("use")?, field("type")?) {
                        (Some(name), _) => Ok(name),
                        (None, Some(kind)) => argon_type(&kind).map(str::to_string).ok_or_else(|| {
                            format!("the sync rule for {named} has type {kind}, which Hangar has no middleware for")
                        }),
                        (None, None) => Err(format!("the sync rule for {named} has no \"use\" or \"type\"")),
                    };
                    Ok(SyncRule { pattern, child, exclude, use_, suffix: field("suffix")? })
                })
                .collect::<Result<_, String>>()?,
            Some(_) => return Err("syncRules must be an array".into()),
            None => Vec::new(),
        };
        let legacy = map.get("emitLegacyScripts").or_else(|| map.get("legacyScripts"));
        let emit_legacy_scripts = legacy.and_then(Value::as_bool);
        let syncback = Arc::new(Syncback::parse(map)?);
        Ok(Project { name, places, tree, glob_ignore_paths, sync_rules, emit_legacy_scripts, syncback })
    }
}

impl ProjectNode {
    fn parse(value: &Value, at: &str) -> Result<ProjectNode, String> {
        let map = value.as_object().ok_or_else(|| format!("{at} must be an object"))?;
        let mut node = ProjectNode::default();
        for (key, value) in map {
            match key.as_str() {
                "$className" => node.class_name = Some(string(value, &format!("{at}.$className"))?),
                "$path" => {
                    node.path = Some(match value {
                        Value::String(s) => (s.clone(), false),
                        Value::Object(o) => {
                            (string(o.get("optional").unwrap_or(&Value::Null), "$path.optional")?, true)
                        }
                        _ => return Err(format!("{at}.$path must be a string")),
                    })
                }
                "$properties" => node.properties = object(value, &format!("{at}.$properties"))?,
                "$attributes" => node.attributes = object(value, &format!("{at}.$attributes"))?,
                "$ignoreUnknownInstances" | "$keepUnknowns" => node.ignore_unknown_instances = value.as_bool(),
                "$tags" => node.tags = Some(strings(value, &format!("{at}.$tags"))?),
                "$id" => node.id = Some(string(value, &format!("{at}.$id"))?),
                key if key.starts_with('$') => {} // Rojo ignores unknown `$` keys too
                name => node.children.push((name.to_string(), ProjectNode::parse(value, &format!("{at}.{name}"))?)),
            }
        }
        node.children.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(node)
    }
}

/// An `X.meta.json` or `init.meta.json` file, or an Argon InstanceData file (`X.data.json`), which
/// also takes `tags` and `originalName` and calls ignoreUnknownInstances `keepUnknowns`.
#[derive(Debug, Default)]
pub(crate) struct Meta {
    pub class_name: Option<String>,
    pub properties: Map<String, Value>,
    pub attributes: Map<String, Value>,
    pub tags: Option<Vec<String>>,
    pub ignore_unknown_instances: Option<bool>,
    pub id: Option<String>,
    /// Argon's `originalName`: the instance's name, where its file's name can't hold it.
    pub original_name: Option<String>,
}

impl Meta {
    /// Parses a meta file; one holding no JSON value sets nothing.
    pub fn parse(text: &str) -> Result<Meta, String> {
        let Some(value) = parse_json_value(text)? else { return Ok(Meta::default()) };
        let map = value.as_object().ok_or("a meta file must be a JSON object")?;
        Ok(Meta {
            class_name: map.get("className").map(|v| string(v, "className")).transpose()?,
            properties: map.get("properties").map(|v| object(v, "properties")).transpose()?.unwrap_or_default(),
            attributes: map.get("attributes").map(|v| object(v, "attributes")).transpose()?.unwrap_or_default(),
            tags: map.get("tags").map(|v| strings(v, "tags")).transpose()?,
            ignore_unknown_instances: map
                .get("ignoreUnknownInstances")
                .or_else(|| map.get("keepUnknowns"))
                .and_then(Value::as_bool),
            id: map.get("id").map(|v| string(v, "id")).transpose()?,
            original_name: map.get("originalName").map(|v| string(v, "originalName")).transpose()?,
        })
    }
}

/// One instance of a `.model.json` file (the root's name comes from the file name).
#[derive(Debug)]
pub(crate) struct JsonModel {
    pub name: Option<String>,
    pub class_name: String,
    /// The id Rojo references resolve against; Rojo reads it on the file's root only.
    pub id: Option<String>,
    pub properties: Map<String, Value>,
    pub attributes: Map<String, Value>,
    /// Argon's `tags`; a `Tags` property wins over them.
    pub tags: Option<Vec<String>>,
    pub children: Vec<JsonModel>,
}

impl JsonModel {
    /// Parses a `.model.json`; None when it holds no JSON value. `argon` reads it as Argon does
    /// besides: `tags`, `Attributes` as well as `attributes`, and no `className` for a Folder.
    pub fn parse(text: &str, argon: bool) -> Result<Option<JsonModel>, String> {
        parse_json_value(text)?.map(|value| Self::from_value(&value, argon)).transpose()
    }

    /// Rojo accepts both camelCase and the older PascalCase keys (except for attributes).
    fn from_value(value: &Value, argon: bool) -> Result<JsonModel, String> {
        let map = value.as_object().ok_or("a model must be a JSON object")?;
        let get = |a: &str, b: &str| map.get(a).or_else(|| map.get(b));
        let class_name = match get("className", "ClassName") {
            Some(class) => string(class, "className")?,
            None if argon => "Folder".to_string(),
            None => return Err("a model has no \"className\"".into()),
        };
        // Rojo has no PascalCase spelling for attributes and ignores "Attributes"; Argon reads it.
        let attributes = match argon {
            true => get("attributes", "Attributes"),
            false => map.get("attributes"),
        };
        Ok(JsonModel {
            name: get("name", "Name").map(|v| string(v, "name")).transpose()?,
            class_name,
            id: map.get("id").map(|v| string(v, "id")).transpose()?,
            properties: get("properties", "Properties")
                .map(|v| object(v, "properties"))
                .transpose()?
                .unwrap_or_default(),
            attributes: attributes.map(|v| object(v, "attributes")).transpose()?.unwrap_or_default(),
            tags: map.get("tags").filter(|_| argon).map(|v| strings(v, "tags")).transpose()?,
            children: match get("children", "Children") {
                Some(Value::Array(items)) => {
                    items.iter().map(|item| JsonModel::from_value(item, argon)).collect::<Result<_, _>>()?
                }
                Some(_) => return Err("children must be an array".into()),
                None => Vec::new(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(keys: &str) -> PlaceRules {
        let text = format!(r#"{{ "name": "MyGame", {keys} "tree": {{ "$className": "DataModel" }} }}"#);
        Project::parse(&text, Path::new("default.project.json")).unwrap().places
    }

    #[test]
    fn argons_place_ids_limit_like_serve_place_ids_and_the_projects_own_ids_are_kept() {
        assert_eq!(places(r#""placeIds": [123456],"#).serve, Some(vec![123456]));
        // An empty list limits nothing in Argon; Rojo's servePlaceIds wins over it.
        assert_eq!(places(r#""placeIds": [],"#).serve, None);
        assert_eq!(places(r#""servePlaceIds": [1], "placeIds": [2],"#).serve, Some(vec![1]));
        let own = places(r#""placeId": 123456, "gameId": "654321","#);
        assert_eq!((own.place, own.game), (Some(123456), Some(654321)));
        assert_eq!(own.refusal(1), None, "neither limits which Studios sync yet");
    }
}

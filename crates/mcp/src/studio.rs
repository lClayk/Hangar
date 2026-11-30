//! The Studio tools: each is a `studio` call (the bridge's Tools.luau) or a Luau run, and the reply
//! as compact text an agent reads quickly: canonical paths ("Workspace/Map/Door"), the file each
//! synced instance comes from, truncation with a hint, and what two-way sync wrote.
//!
//! A script synced from a `.luau` or `.lua` file is edited in that file, never only in Studio;
//! Hangar Sync then brings Studio up to date. Everything else changes in Studio, and the host
//! writes edits to synced instances back to their files (two-way sync).

use std::fmt::Write as _;
use std::path::Path;

use hangar_control::{
    HostKind, LuauContext, LuauResult, OutputLine, StudioCall, StudioReply, StudioTool, StudioWrite, SyncCall,
    SyncReply,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::session::Session;

/// Lines `script read` shows at most.
const MAX_READ_LINES: usize = 400;

/// Runs a Studio tool. A missing Studio, outside the app, gets how to connect one.
pub fn call(session: &Session, tool: StudioTool, args: Value, context: LuauContext) -> Result<StudioReply, String> {
    session.call(&StudioCall { tool, args, context }).map_err(|error| hint(session, error))
}

/// `error`, with how to connect a Studio when none is and this is not the app (whose lanes connect
/// on their own).
pub fn hint(session: &Session, error: String) -> String {
    match session.host() != HostKind::App && error.starts_with("No Studio with Hangar's bridge is connected") {
        true => format!(
            "No Studio is connected. In Studio, click Hangar in the Plugins tab, then Connect on port {}.",
            session.port()
        ),
        false => error,
    }
}

/// `path` as an agent reads it: relative to the working directory when inside it, with forward
/// slashes.
pub fn shown(cwd: &Path, path: &str) -> String {
    let relative = Path::new(path).strip_prefix(cwd).map(|p| p.to_string_lossy().into_owned());
    relative.unwrap_or_else(|_| path.to_string()).replace('\\', "/")
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// "Workspace/Door [Part]  src/Door.model.json", the class left out when it is the name.
fn line(cwd: &Path, name: &str, item: &Value) -> String {
    let mut out = name.to_string();
    let class = text(&item["class"]);
    if !class.is_empty() && class != name.rsplit('/').next().unwrap_or(name) {
        let _ = write!(out, " [{class}]");
    }
    if let Some(file) = item["file"].as_str() {
        let _ = write!(out, "  {}", shown(cwd, file));
    }
    out
}

/// What two-way sync wrote for a change, as lines to add to its reply. `note` says the change
/// lives only in Studio, for a host that syncs files when nothing was written.
fn wrote(out: &mut String, wrote: Option<&StudioWrite>, only_studio: bool) {
    match wrote {
        Some(write) => {
            if !write.files.is_empty() {
                let _ = write!(out, "\nWritten to files: {}.", write.files.join(", "));
            }
            for skipped in &write.skipped {
                let _ = write!(out, "\nNot written: {skipped}");
            }
        }
        None if only_studio => out.push_str("\nIt lives only in Studio, not in the files."),
        None => {}
    }
}

/// Whether the host syncs files, so a change to something without a file is worth a note.
fn syncs(session: &Session) -> bool {
    session.host() != HostKind::Studio
}

pub fn luau(session: &Session, result: LuauResult) -> Result<String, String> {
    let mut out = match (&result.ok, &result.value) {
        (true, Value::Null) => "Returned nothing.".to_string(),
        (true, value) => format!("Returned {value}"),
        (false, Value::String(error)) => error.clone(),
        (false, value) => value.to_string(),
    };
    output_lines(&mut out, &result.output);
    wrote(&mut out, result.wrote.as_ref(), false);
    match result.ok {
        true => Ok(out),
        false => Err(hint(session, out)),
    }
}

fn output_lines(out: &mut String, lines: &[OutputLine]) {
    if !lines.is_empty() {
        out.push_str("\nOutput:");
        for line in lines {
            let _ = write!(out, "\n{}", line.text);
        }
    }
}

/// Studio's Output lines, `seq` first so `after` can resume.
pub fn output(lines: &[OutputLine]) -> String {
    if lines.is_empty() {
        return "No new output.".into();
    }
    let mut out = String::new();
    for line in lines {
        let level = serde_json::to_value(line.level).ok();
        match level.as_ref().and_then(Value::as_str).filter(|level| *level != "output") {
            Some(level) => {
                let _ = writeln!(out, "{}  {level}: {}", line.seq, line.text);
            }
            None => {
                let _ = writeln!(out, "{}  {}", line.seq, line.text);
            }
        }
    }
    out.trim_end().to_string()
}

pub fn tree(cwd: &Path, result: &Value) -> String {
    fn node(out: &mut String, cwd: &Path, item: &Value, depth: usize, parent: Option<&str>, cut: &mut bool) {
        let name = text(&item["name"]);
        let mut entry = Value::Object(item.as_object().cloned().unwrap_or_default());
        // A file shows where it starts, not on everything inside it.
        if item["file"].as_str().is_some_and(|file| Some(file) == parent) {
            entry["file"] = Value::Null;
        }
        let _ = write!(out, "{}{}", "  ".repeat(depth), line(cwd, name, &entry));
        if let Some(more) = item["more"].as_u64() {
            *cut = true;
            let _ = write!(out, "  +{more} more");
        }
        out.push('\n');
        let file = item["file"].as_str().or(parent);
        for child in item["children"].as_array().into_iter().flatten() {
            node(out, cwd, child, depth + 1, file, cut);
        }
    }
    let mut out = String::new();
    let mut cut = false;
    for root in result["roots"].as_array().into_iter().flatten() {
        node(&mut out, cwd, root, 0, None, &mut cut);
    }
    if cut {
        out.push_str("(Pass a deeper path, or a larger depth or limit, to see more.)");
    }
    out.trim_end().to_string()
}

pub fn search(cwd: &Path, result: &Value) -> String {
    let found = result["results"].as_array().cloned().unwrap_or_default();
    let total = result["total"].as_u64().unwrap_or(found.len() as u64);
    if total == 0 {
        return "Nothing found.".into();
    }
    let mut out = format!("{total} found");
    if total > found.len() as u64 {
        let _ = write!(out, ", the first {} shown (narrow with under, or raise limit)", found.len());
    }
    out.push(':');
    for item in &found {
        let _ = write!(out, "\n{}", line(cwd, text(&item["path"]), item));
        let lines = item["lines"].as_array().cloned().unwrap_or_default();
        for hit in &lines {
            let _ = write!(out, "\n  {}: {}", hit["line"], text(&hit["text"]).trim());
        }
        let hits = item["hits"].as_u64().unwrap_or(0);
        if hits > lines.len() as u64 {
            let _ = write!(out, "\n  ... {} more lines", hits - lines.len() as u64);
        }
    }
    out
}

pub fn inspect(cwd: &Path, result: &Value) -> String {
    let mut out = line(cwd, text(&result["path"]), result);
    let mut section = |title: &str, value: &Value| {
        let Some(map) = value.as_object().filter(|map| !map.is_empty()) else { return };
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        let _ = write!(out, "\n{title}:");
        for key in keys {
            let _ = write!(out, "\n  {key} = {}", map[key]);
        }
    };
    section("Properties", &result["properties"]);
    section("Attributes", &result["attributes"]);
    if let Some(tags) = result["tags"].as_array() {
        let tags: Vec<&str> = tags.iter().map(text).collect();
        let _ = write!(out, "\nTags: {}", tags.join(", "));
    }
    let _ = write!(out, "\nChildren: {}", result["children"].as_u64().unwrap_or(0));
    if let Some(lines) = result["lines"].as_u64() {
        let _ = write!(out, "\nLines: {lines} (script read shows them)");
    }
    out
}

pub fn selection(cwd: &Path, result: &Value) -> String {
    let selected = result["selected"].as_array().cloned().unwrap_or_default();
    if selected.is_empty() {
        return "Nothing is selected.".into();
    }
    let lines: Vec<String> = selected.iter().map(|item| line(cwd, text(&item["path"]), item)).collect();
    lines.join("\n")
}

/// The `instance` tool's actions, as the bridge names them.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum InstanceAction {
    Set,
    Create,
    Delete,
    Clone,
    Move,
    Insert,
}

#[derive(Deserialize)]
struct InstanceArgs {
    action: InstanceAction,
    #[serde(default)]
    context: LuauContext,
}

/// One change to instances in Studio.
pub fn instance(session: &Session, args: Value) -> Result<String, String> {
    let InstanceArgs { action, context } = serde_json::from_value(args.clone()).map_err(invalid)?;
    let tool = match action {
        InstanceAction::Set => StudioTool::Set,
        InstanceAction::Create => StudioTool::Create,
        InstanceAction::Delete => StudioTool::Delete,
        InstanceAction::Clone => StudioTool::Clone,
        InstanceAction::Move => StudioTool::Move,
        InstanceAction::Insert => StudioTool::Insert,
    };
    let reply = call(session, tool, args, context)?;
    let cwd = session.cwd();
    let result = &reply.result;
    let playtest = context == LuauContext::Server;
    let mut out = match action {
        InstanceAction::Set => {
            let changed: Vec<&str> = result["changed"].as_array().into_iter().flatten().map(text).collect();
            format!("Set {} on {}", changed.join(", "), line(cwd, text(&result["path"]), result))
        }
        InstanceAction::Create => format!("Created {}", line(cwd, text(&result["path"]), result)),
        InstanceAction::Clone => format!("Cloned to {}", line(cwd, text(&result["path"]), result)),
        InstanceAction::Move => format!("Moved to {}", line(cwd, text(&result["path"]), result)),
        InstanceAction::Delete => {
            let removed: Vec<&str> = result["removed"].as_array().into_iter().flatten().map(text).collect();
            let them = if removed.len() == 1 { "it" } else { "them" };
            format!("Removed {}. Undo in Studio brings {them} back.", removed.join(", "))
        }
        InstanceAction::Insert => {
            let inserted = result["inserted"].as_array().cloned().unwrap_or_default();
            let lines: Vec<String> = inserted.iter().map(|item| line(cwd, text(&item["path"]), item)).collect();
            format!("Inserted {}", lines.join(", "))
        }
    };
    if playtest {
        out.push_str("\nIn the running playtest only; it ends with the playtest.");
    } else {
        let has_file = result["file"].is_string();
        let single = !matches!(action, InstanceAction::Delete | InstanceAction::Insert);
        wrote(&mut out, reply.wrote.as_ref(), syncs(session) && single && !has_file);
    }
    Ok(out)
}

/// The `script` tool: read a script, or change it in its file when it has one, else in Studio.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ScriptCall {
    Read {
        path: String,
        #[serde(default)]
        from: Option<usize>,
        #[serde(default)]
        to: Option<usize>,
    },
    Write {
        path: String,
        source: String,
    },
    Replace {
        path: String,
        old: String,
        new: String,
        #[serde(default)]
        all: bool,
    },
    Lines {
        path: String,
        start: usize,
        /// The last line replaced; `start - 1` inserts before `start`. Just `start` when absent.
        #[serde(default)]
        end: Option<usize>,
        text: String,
    },
}

impl ScriptCall {
    fn path(&self) -> &str {
        match self {
            ScriptCall::Read { path, .. }
            | ScriptCall::Write { path, .. }
            | ScriptCall::Replace { path, .. }
            | ScriptCall::Lines { path, .. } => path,
        }
    }
}

pub fn script(session: &Session, call: ScriptCall) -> Result<String, String> {
    let cwd = session.cwd();
    let reply = self::call(session, StudioTool::Source, json!({ "path": call.path() }), LuauContext::Edit)?;
    let result = &reply.result;
    let head = line(cwd, text(&result["path"]), result);
    let source = text(&result["source"]);
    if let ScriptCall::Read { from, to, .. } = &call {
        return Ok(format!("{head}\n{}", numbered(source, *from, *to)));
    }
    // A script file is the truth: edit it there, and Hangar Sync brings Studio up to date.
    let file = result["file"].as_str().map(Path::new).filter(|file| {
        file.is_file() && file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("luau") || ext == "lua")
    });
    let before = match file {
        Some(file) => std::fs::read_to_string(file).map_err(|e| format!("Could not read {}: {e}", file.display()))?,
        None => source.to_string(),
    };
    let after = edited(&before, &call)?;
    let Some(file) = file else {
        let reply =
            self::call(session, StudioTool::Write, json!({ "path": call.path(), "source": after }), LuauContext::Edit)?;
        let mut out = format!("Edited {head} in Studio.");
        wrote(&mut out, reply.wrote.as_ref(), syncs(session) && !result["file"].is_string());
        return Ok(out);
    };
    std::fs::write(file, &after).map_err(|e| format!("Could not write {}: {e}", file.display()))?;
    let name = shown(cwd, &file.to_string_lossy());
    Ok(match session.call(&SyncCall::Barrier) {
        Ok(SyncReply::Synced { synced }) => format!("Edited {name}; Studio has it (revision {synced})."),
        Ok(_) => format!("Edited {name}."),
        Err(error) => format!("Edited {name}, but Studio has not applied it yet: {error}"),
    })
}

/// `source` with lines numbered, `from` to `to` (1-based, inclusive), at most MAX_READ_LINES.
fn numbered(source: &str, from: Option<usize>, to: Option<usize>) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let from = from.unwrap_or(1).max(1);
    let to = to.unwrap_or(lines.len()).min(lines.len()).min(from + MAX_READ_LINES - 1);
    let mut out = String::new();
    for (index, text) in lines.iter().enumerate().take(to).skip(from - 1) {
        let _ = writeln!(out, "{:>4}  {text}", index + 1);
    }
    if to < lines.len() {
        let _ = write!(out, "... {} more lines; pass from={} to read on.", lines.len() - to, to + 1);
    }
    if lines.is_empty() {
        out.push_str("(empty)");
    }
    out.trim_end().to_string()
}

/// `before` with the edit `call` makes. Works on `\n` lines and keeps a file's `\r\n` endings.
fn edited(before: &str, call: &ScriptCall) -> Result<String, String> {
    let crlf = before.contains("\r\n");
    let text = before.replace("\r\n", "\n");
    let lf = |s: &str| s.replace("\r\n", "\n");
    let after = match call {
        ScriptCall::Read { .. } => text.clone(),
        ScriptCall::Write { source, .. } => lf(source),
        ScriptCall::Replace { old, new, all, .. } => {
            let (old, new) = (lf(old), lf(new));
            match (text.matches(old.as_str()).count(), all) {
                _ if old.is_empty() => return Err("old is empty; use lines to insert".into()),
                (0, _) => {
                    return Err("old was not found; read the script again (script read) and copy it exactly".into());
                }
                (1, _) | (_, true) => text.replace(old.as_str(), &new),
                (count, false) => {
                    return Err(format!(
                        "old matches {count} places; add surrounding lines so it matches once, or pass all"
                    ));
                }
            }
        }
        ScriptCall::Lines { start, end, text: new, .. } => {
            let trailing = text.ends_with('\n') || text.is_empty();
            let mut lines: Vec<&str> = text.split('\n').collect();
            if text.ends_with('\n') || text.is_empty() {
                lines.pop();
            }
            let end = end.unwrap_or(*start);
            if *start == 0 || *start > lines.len() + 1 || end + 1 < *start || end > lines.len() {
                return Err(format!(
                    "The script has {} lines: start goes from 1 to {}, end from start - 1 (insert) to {}",
                    lines.len(),
                    lines.len() + 1,
                    lines.len()
                ));
            }
            let new = lf(new);
            let inserted: Vec<&str> = match new.is_empty() {
                true => Vec::new(),
                false => new.strip_suffix('\n').unwrap_or(&new).split('\n').collect(),
            };
            lines.splice(start - 1..end, inserted);
            let mut joined = lines.join("\n");
            if trailing && !joined.is_empty() {
                joined.push('\n');
            }
            joined
        }
    };
    Ok(if crlf { after.replace('\n', "\r\n") } else { after })
}

fn invalid(error: serde_json::Error) -> String {
    format!("Invalid arguments: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(start: usize, end: Option<usize>, text: &str) -> ScriptCall {
        ScriptCall::Lines { path: "x".into(), start, end, text: text.into() }
    }

    fn replace(old: &str, new: &str, all: bool) -> ScriptCall {
        ScriptCall::Replace { path: "x".into(), old: old.into(), new: new.into(), all }
    }

    #[test]
    fn script_edits_replace_insert_and_delete_lines_keeping_line_endings() {
        let source = "local a = 1\nlocal b = 2\nreturn a\n";
        assert_eq!(edited(source, &lines(2, None, "local b = 3")).unwrap(), "local a = 1\nlocal b = 3\nreturn a\n");
        assert_eq!(
            edited(source, &lines(1, Some(0), "--!strict\n")).unwrap(),
            "--!strict\nlocal a = 1\nlocal b = 2\nreturn a\n"
        );
        assert_eq!(edited(source, &lines(4, Some(3), "print(a)")).unwrap(), format!("{source}print(a)\n"));
        assert_eq!(edited(source, &lines(1, Some(2), "")).unwrap(), "return a\n");
        assert!(edited(source, &lines(5, None, "x")).unwrap_err().starts_with("The script has 3 lines"));

        let windows = source.replace('\n', "\r\n");
        let after = edited(&windows, &replace("local b = 2\nreturn a", "return 2", false)).unwrap();
        assert_eq!(after, "local a = 1\r\nreturn 2\r\n");
    }

    #[test]
    fn a_replace_must_match_once_unless_all() {
        let source = "x = 1\nx = 1\n";
        assert!(edited(source, &replace("x = 1", "y", false)).unwrap_err().starts_with("old matches 2 places"));
        assert_eq!(edited(source, &replace("x = 1", "y", true)).unwrap(), "y\ny\n");
        assert!(edited(source, &replace("z", "y", false)).unwrap_err().starts_with("old was not found"));
    }

    #[test]
    fn trees_show_files_where_they_start_and_say_what_is_cut() {
        let result = json!({"roots": [{"name": "ServerScriptService", "class": "ServerScriptService", "children": [
            {"name": "Main", "class": "Script", "file": "/game/src/Main", "children": [
                {"name": "Util", "class": "ModuleScript", "file": "/game/src/Main"}]},
            {"name": "Map", "class": "Model", "more": 12}]}]});
        assert_eq!(
            tree(Path::new("/game"), &result),
            "ServerScriptService\n  Main [Script]  src/Main\n    Util [ModuleScript]\n  Map [Model]  +12 more\n\
             (Pass a deeper path, or a larger depth or limit, to see more.)"
        );
    }

    #[test]
    fn reads_number_lines_and_say_how_to_read_on() {
        let source: String = (1..=450).map(|n| format!("line {n}\n")).collect();
        let read = numbered(&source, Some(10), None);
        assert!(read.starts_with("  10  line 10\n"));
        assert!(read.ends_with(" 409  line 409\n... 41 more lines; pass from=410 to read on."));
        assert_eq!(numbered("a\nb", Some(2), Some(2)), "   2  b");
    }
}

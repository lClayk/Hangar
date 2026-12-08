//! Opening a script at a line in the user's editor: from Output lines that name a synced script, in
//! the window, and from Studio when the user opens a synced script there ("Open synced scripts in
//! your editor"), in the host. Settings > Agents picks the editor ("Open files in"); Detect takes
//! the first one on PATH, and with none, the system opens the file without its line.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use hangar_core::Editor;

use crate::cli::{self, on_path};

/// The editors Detect tries, in order.
const DETECTED: [Editor; 4] = [Editor::VsCode, Editor::Cursor, Editor::Zed, Editor::Windsurf];

/// The command an editor installs on PATH.
fn command(editor: Editor) -> Option<&'static str> {
    match editor {
        Editor::VsCode => Some("code"),
        Editor::Cursor => Some("cursor"),
        Editor::Zed => Some("zed"),
        Editor::Windsurf => Some("windsurf"),
        Editor::Detect | Editor::System => None,
    }
}

/// The first editor Detect finds and its command, looked up once per window.
pub fn detected() -> Option<(Editor, &'static Path)> {
    static FOUND: OnceLock<Option<(Editor, PathBuf)>> = OnceLock::new();
    let found = FOUND.get_or_init(|| DETECTED.into_iter().find_map(|e| Some((e, on_path(command(e)?)?))));
    found.as_ref().map(|(editor, path)| (*editor, path.as_path()))
}

/// Where the "Open files in" choice leaves script links, as Settings shows it beside the picker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// This editor opens them at their line: the one picked, or the one Detect found.
    Found(Editor),
    /// The picked editor is not on PATH, so files open without their line.
    Missing(Editor),
    /// Detect found no editor, so files open without their line.
    NoneFound,
    /// Files open as Windows opens them, by choice.
    System,
}

pub fn status(editor: Editor) -> Status {
    match editor {
        Editor::Detect => detected().map_or(Status::NoneFound, |(found, _)| Status::Found(found)),
        Editor::System => Status::System,
        editor if command(editor).and_then(on_path).is_some() => Status::Found(editor),
        editor => Status::Missing(editor),
    }
}

/// Opens `file` at `line` in `editor`, or as the system opens it when that editor is not found.
/// Needs no window, so the host opens files too.
pub fn open(editor: Editor, file: &Path, line: u32) {
    let system = || {
        let _ = crate::platform::open_link(&file.to_string_lossy());
    };
    let launch = match editor {
        Editor::Detect => detected().map(|(editor, path)| (editor, path.to_path_buf())),
        Editor::System => None,
        editor => command(editor).and_then(on_path).map(|path| (editor, path)),
    };
    let Some((editor, program)) = launch else { return system() };
    let at = format!("{}:{line}", file.display());
    let mut run = std::process::Command::new(program);
    match editor {
        Editor::Zed => run.arg(at),
        _ => run.arg("-g").arg(at),
    };
    if cli::hidden(&mut run).spawn().is_err() {
        system();
    }
}

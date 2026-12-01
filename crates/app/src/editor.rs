//! Opening a script at a line in the user's editor, for Output lines that name a synced script.
//! Settings > Agents picks the editor ("Open files in"); Detect takes the first one on PATH, and
//! with none, the system opens the file without its line.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gpui_kit::App;
use hangar_core::{Choice, Editor};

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

/// `name` on PATH as Windows runs it: name.exe, name.cmd or name.bat.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        ["exe", "cmd", "bat"].iter().map(|ext| dir.join(format!("{name}.{ext}"))).find(|file| file.is_file())
    })
}

/// The first editor Detect finds and its command, looked up once per window.
pub fn detected() -> Option<(Editor, &'static Path)> {
    static FOUND: OnceLock<Option<(Editor, PathBuf)>> = OnceLock::new();
    let found = FOUND.get_or_init(|| DETECTED.into_iter().find_map(|e| Some((e, on_path(command(e)?)?))));
    found.as_ref().map(|(editor, path)| (*editor, path.as_path()))
}

/// What Settings says under "Open files in".
pub fn hint(editor: Editor) -> String {
    match editor {
        Editor::Detect => match detected() {
            Some((found, _)) => format!("Script links in Studio Output open at their line. Found {}.", found.label()),
            None => "Script links in Studio Output open at their line. No editor found, so files open as Windows \
                     opens them."
                .into(),
        },
        Editor::System => "Files open as Windows opens them, without the line.".into(),
        editor if command(editor).and_then(on_path).is_none() => {
            format!("{} is not on PATH, so files open as Windows opens them.", editor.label())
        }
        _ => "Script links in Studio Output open at their line.".into(),
    }
}

/// Opens `file` at `line` in `editor`, or as the system opens it when that editor is not found.
pub fn open(editor: Editor, file: &Path, line: u32, cx: &App) {
    let launch = match editor {
        Editor::Detect => detected().map(|(editor, path)| (editor, path.to_path_buf())),
        Editor::System => None,
        editor => command(editor).and_then(on_path).map(|path| (editor, path)),
    };
    let Some((editor, program)) = launch else { return cx.open_with_system(file) };
    let at = format!("{}:{line}", file.display());
    let mut run = std::process::Command::new(program);
    match editor {
        Editor::Zed => run.arg(at),
        _ => run.arg("-g").arg(at),
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // A .cmd launcher would flash a console window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        run.creation_flags(CREATE_NO_WINDOW);
    }
    if run.spawn().is_err() {
        cx.open_with_system(file);
    }
}

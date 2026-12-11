//! Type checks: `luau-lsp analyze` on a project folder with its sourcemap. Hangar never bundles
//! luau-lsp; it runs the one Rokit or PATH has (Rokit's shim picks the version the game's
//! rokit.toml names), and the check tool is only offered where it runs. Roblox's API types
//! come from luau-lsp's own definitions file, downloaded into the data folder and refreshed weekly.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use hangar_core::{Diagnostic, SyncMode};

/// Where luau-lsp publishes Roblox's API as a definitions file.
const DEFINITIONS_URL: &str =
    "https://raw.githubusercontent.com/JohnnyMorganz/luau-lsp/main/scripts/globalTypes.d.luau";
/// How old the downloaded definitions may get before they are fetched again.
const DEFINITIONS_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Diagnostics answered at most; the rest are counted.
const MAX_DIAGNOSTICS: usize = 200;
/// Folders of other people's code (Wally packages), never checked.
const IGNORED: [&str; 2] = ["**/Packages/**", "**/_Index/**"];

/// What a check found: the diagnostics (MAX_DIAGNOSTICS at most), how many there were, and a note
/// when it ran without something it wanted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub diagnostics: Vec<Diagnostic>,
    pub total: usize,
    pub note: Option<String>,
}

/// The luau-lsp to run, if there is one.
pub fn luau_lsp() -> Option<PathBuf> {
    hangar_core::find_tool("luau-lsp")
}

/// Whether the luau-lsp found runs in `folder`. Rokit's shim exists whether or not the game uses
/// luau-lsp, and answers only where a rokit.toml it can see names a version, so `--version` there
/// is the probe (about 80 ms). One still running after 2 s, such as Rokit fetching it, counts.
pub fn runs_in(folder: &Path) -> bool {
    let Some(exe) = luau_lsp() else { return false };
    let mut command = Command::new(exe);
    command.arg("--version").current_dir(folder);
    probe(command, Duration::from_secs(2))
}

/// Whether `command` succeeds, or still runs after `limit`. One still running is waited for on a
/// thread of its own, so it never lingers as a zombie (every tools/list probes).
fn probe(mut command: Command, limit: Duration) -> bool {
    let spawned = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = spawned else { return false };
    let started = std::time::Instant::now();
    while started.elapsed() < limit {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return false,
        }
    }
    std::thread::spawn(move || child.wait());
    true
}

/// Check `files` (relative to `folder`; none checks all of it but Wally packages) in the project
/// folder `folder`. `syncing`: Hangar Sync keeps its sourcemap.json current; otherwise one is built
/// into the data folder now, read with the rules of `mode`'s tool. Blocks while luau-lsp runs.
pub fn check(folder: &Path, syncing: bool, mode: &SyncMode, data: &Path, files: &[PathBuf]) -> Result<Checked, String> {
    let exe = luau_lsp().ok_or(
        "luau-lsp is not installed. Install it with Rokit (rokit add JohnnyMorganz/luau-lsp in the game's folder), \
         then check again.",
    )?;
    let sourcemap = match syncing && folder.join("sourcemap.json").is_file() {
        true => folder.join("sourcemap.json"),
        false => {
            let project = folder.join(hangar_server::project_file(folder)?);
            let map = hangar_sync::Tree::open_as(&project, hangar_server::dialect(mode))?.sourcemap(true);
            let key = folder.to_string_lossy().to_lowercase();
            let name = format!("{}-sourcemap.json", hangar_server::short_hash(&key));
            let path = data.join("luau-lsp").join(name);
            std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
            std::fs::write(&path, map.to_string()).map_err(|e| format!("Could not write the sourcemap: {e}"))?;
            path
        }
    };
    let definitions = definitions(data);
    let mut command = Command::new(exe);
    command
        .current_dir(folder)
        .arg("analyze")
        .arg("--formatter=plain")
        .arg(format!("--sourcemap={}", sourcemap.display()));
    if let Ok(definitions) = &definitions {
        command.arg(format!("--definitions=@roblox={}", definitions.display()));
    }
    for glob in IGNORED {
        command.arg(format!("--ignore={glob}"));
    }
    match files.is_empty() {
        true => drop(command.arg(".")),
        false => drop(command.args(files)),
    }
    let output = command.stdin(Stdio::null()).output().map_err(|e| format!("Could not run luau-lsp: {e}"))?;
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if stderr.contains("Failed to find tool") || stdout.contains("Failed to find tool") {
        return Err("luau-lsp is not set up for this game: Rokit finds no version in its rokit.toml. Add it there \
                    with rokit add JohnnyMorganz/luau-lsp, then check again."
            .into());
    }
    let mut diagnostics = parse(&stdout);
    // luau-lsp exits with an error when it finds problems; one that found none failed to run.
    if diagnostics.is_empty() && !output.status.success() {
        let said = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        let said: Vec<&str> = said.lines().take(5).collect();
        return Err(format!("luau-lsp failed, so nothing was checked: {}", said.join(" ")));
    }
    for diagnostic in &mut diagnostics {
        diagnostic.file = relative(folder, &diagnostic.file);
    }
    let total = diagnostics.len();
    diagnostics.truncate(MAX_DIAGNOSTICS);
    let note = definitions
        .err()
        .map(|error| format!("{error}. Checked without Roblox's API types, so Roblox globals may show as unknown."));
    Ok(Checked { diagnostics, total, note })
}

/// Roblox's definitions file in `data`, downloaded when missing or a week old. A failed download
/// keeps the copy there is. curl ships with Windows, macOS and Linux, so no HTTP client is
/// built in for one file a week.
fn definitions(data: &Path) -> Result<PathBuf, String> {
    let path = data.join("luau-lsp").join("globalTypes.d.luau");
    let age = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok());
    if age.is_some_and(|age| age < DEFINITIONS_AGE) {
        return Ok(path);
    }
    std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
    // Checks run side by side, and other sessions share the folder: each fetch writes its own partial
    // file, as docs does, and the last rename wins.
    static FETCHES: AtomicU64 = AtomicU64::new(0);
    let fetch = FETCHES.fetch_add(1, Ordering::Relaxed);
    let partial = path.with_extension(format!("{}-{fetch}.partial", std::process::id()));
    let fetched = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location", "--max-time", "60", "--output"])
        .arg(&partial)
        .arg(DEFINITIONS_URL)
        .stdin(Stdio::null())
        .output();
    let fetched = match fetched {
        Ok(output) if output.status.success() => std::fs::rename(&partial, &path).map_err(|e| e.to_string()),
        Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        Err(error) => Err(error.to_string()),
    };
    let _ = std::fs::remove_file(&partial);
    match fetched {
        Ok(()) => Ok(path),
        Err(_) if age.is_some() => Ok(path),
        Err(error) => Err(format!("Could not download Roblox's type definitions: {error}")),
    }
}

/// A file luau-lsp named, relative to `folder` when inside it ("src/a.luau"). Checking a folder,
/// it names files by their full path.
fn relative(folder: &Path, file: &str) -> String {
    let base = folder.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_lowercase() + "/";
    match file.to_lowercase().starts_with(&base) && file.is_char_boundary(base.len()) {
        true => file[base.len()..].to_string(),
        false => file.to_string(),
    }
}

/// luau-lsp's plain output: `src/a.luau:3:7-7: (W0) TypeError: message`. A line that does not
/// start a diagnostic continues the one before it. A syntax error comes twice; it is kept once.
fn parse(output: &str) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    for line in output.lines() {
        match diagnostic(line) {
            Some(found) => out.push(found),
            None => {
                if let Some(last) = out.last_mut().filter(|_| !line.trim().is_empty() && !line.starts_with('[')) {
                    last.message.push('\n');
                    last.message.push_str(line.trim_end());
                }
            }
        }
    }
    out.dedup();
    out
}

fn diagnostic(line: &str) -> Option<Diagnostic> {
    let (location, rest) = line.split_once(": (")?;
    let (_, rest) = rest.split_once(") ")?;
    let (kind, message) = rest.split_once(": ")?;
    let (location, _) = location.rsplit_once('-')?;
    let mut parts = location.rsplitn(3, ':');
    let column = parts.next()?.parse().ok()?;
    let line_number = parts.next()?.parse().ok()?;
    // A file in the sourcemap comes with its instance path: "src/a.luau [ProjectRoot/A]".
    let file = parts.next()?;
    let file = file.split_once(" [").map_or(file, |(file, _)| file).replace('\\', "/");
    let file = file.strip_prefix("./").map(str::to_string).unwrap_or(file);
    Some(Diagnostic { file, line: line_number, column, kind: kind.to_string(), message: message.to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_output_becomes_diagnostics() {
        let output = "[INFO] Loading definitions file: @roblox - x\n\
            ./src/a.luau:1:1-21: (W0) TypeError: Expected this to be 'number', but got 'string'\n\
            src\\b.luau:12:7-9: (W0) TypeError: Type 'Part' could not be converted into 'Model'\n\
            caused by: missing Humanoid\n\
            src/d.luau:2:2-7: (E0) SyntaxError: Expected <eof>, got 'x'\n\
            src/d.luau:2:2-7: (E0) SyntaxError: Expected <eof>, got 'x'\n\
            C:\\Game\\src\\c.luau [ProjectRoot/C]:3:5-6: (W0) LocalUnused: Variable 'x' is never used\n";
        let found = parse(output);
        assert_eq!(found.len(), 4);
        assert_eq!(
            found[0],
            Diagnostic {
                file: "src/a.luau".into(),
                line: 1,
                column: 1,
                kind: "TypeError".into(),
                message: "Expected this to be 'number', but got 'string'".into(),
            }
        );
        assert_eq!((found[1].file.as_str(), found[1].line, found[1].column), ("src/b.luau", 12, 7));
        assert!(found[1].message.ends_with("\ncaused by: missing Humanoid"));
        assert_eq!(found[2].kind, "SyntaxError");
        assert_eq!((found[3].file.as_str(), found[3].kind.as_str()), ("C:/Game/src/c.luau", "LocalUnused"));
        assert_eq!(relative(Path::new(r"c:\game"), &found[3].file), "src/c.luau");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_that_outlives_its_limit_counts_and_is_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut slow = Command::new("sh");
        slow.arg("-c").arg(format!("echo $$ > '{}'; sleep 0.3", pid_file.display()));
        assert!(probe(slow, Duration::from_millis(100)), "still running at the limit counts");
        let mut failing = Command::new("sh");
        failing.arg("-c").arg("exit 1");
        assert!(!probe(failing, Duration::from_secs(2)));
        let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
        // Once it exits it is reaped: no zombie is left in the process table.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            let state = stat.rsplit_once(") ").map(|(_, rest)| rest.chars().next()).unwrap_or_default();
            assert!(std::time::Instant::now() < deadline, "process {pid} left in state {state:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

//! Type checks for agents: `luau-lsp analyze` on a lane's folder with its sourcemap. Hangar never
//! bundles luau-lsp; it runs the one Rokit or PATH has (Rokit's shim picks the version the game's
//! rokit.toml names). Roblox's API types come from luau-lsp's own definitions file, downloaded
//! into the data folder and refreshed weekly.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use hangar_core::Diagnostic;

use crate::install;

/// Where luau-lsp publishes Roblox's API as a definitions file.
const DEFINITIONS_URL: &str =
    "https://raw.githubusercontent.com/JohnnyMorganz/luau-lsp/main/scripts/globalTypes.d.luau";
/// How old the downloaded definitions may get before they are fetched again.
const DEFINITIONS_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Diagnostics answered at most; the rest are counted.
pub const MAX_DIAGNOSTICS: usize = 200;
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

/// Roblox's definitions file in `data_dir`, downloaded when missing or a week old. A failed
/// download keeps the copy there is.
pub fn definitions(data_dir: &Path) -> Result<PathBuf, String> {
    let path = data_dir.join("luau-lsp").join("globalTypes.d.luau");
    let age = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok());
    if age.is_some_and(|age| age < DEFINITIONS_AGE) {
        return Ok(path);
    }
    // Native TLS through the Windows certificate store, as Hangar's cloud client does; ureq's
    // default provider (rustls) is not built in.
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent("Hangar")
        .timeout_global(Some(Duration::from_secs(60)))
        .tls_config(tls)
        .build()
        .into();
    let fetched = agent
        .get(DEFINITIONS_URL)
        .call()
        .map_err(|e| e.to_string())
        .and_then(|mut response| response.body_mut().read_to_string().map_err(|e| e.to_string()));
    match fetched {
        Ok(text) => {
            std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
            std::fs::write(&path, text).map_err(|e| format!("Could not save Roblox's type definitions: {e}"))?;
            Ok(path)
        }
        Err(_) if age.is_some() => Ok(path),
        Err(error) => Err(format!("Could not download Roblox's type definitions: {error}")),
    }
}

/// Run `luau-lsp analyze` in `folder` on `files` (relative to it; none checks the whole folder
/// but Wally packages), with `sourcemap` and Roblox's `definitions`.
pub fn check(
    folder: &Path,
    sourcemap: &Path,
    definitions: Option<&Path>,
    files: &[PathBuf],
) -> Result<Checked, String> {
    let exe = install::find_tool("luau-lsp").ok_or(
        "luau-lsp is not installed. Install it with Rokit (rokit add JohnnyMorganz/luau-lsp in the game's folder), \
         then check again.",
    )?;
    let mut command = Command::new(exe);
    command
        .current_dir(folder)
        .arg("analyze")
        .arg("--formatter=plain")
        .arg(format!("--sourcemap={}", sourcemap.display()));
    if let Some(definitions) = definitions {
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
    for diagnostic in &mut diagnostics {
        diagnostic.file = relative(folder, &diagnostic.file);
    }
    let total = diagnostics.len();
    diagnostics.truncate(MAX_DIAGNOSTICS);
    let note = definitions
        .is_none()
        .then(|| "Checked without Roblox's API types, so Roblox globals may show as unknown.".to_string());
    Ok(Checked { diagnostics, total, note })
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
/// start a diagnostic continues the one before it.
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
            C:\\Game\\src\\c.luau [ProjectRoot/C]:3:5-6: (W0) LocalUnused: Variable 'x' is never used\n";
        let found = parse(output);
        assert_eq!(found.len(), 3);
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
        assert_eq!((found[2].file.as_str(), found[2].kind.as_str()), ("C:/Game/src/c.luau", "LocalUnused"));
        assert_eq!(relative(Path::new(r"c:\game"), &found[2].file), "src/c.luau");
    }
}

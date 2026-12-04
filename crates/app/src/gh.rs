//! The GitHub CLI (`gh`) as Hangar's way into private skill repositories. Hangar keeps no token:
//! a GitHub call asks `gh auth token` for one (`token`, held in memory a few minutes at most), and
//! Settings > Agents shows whether gh is installed and signed in (`state`), with Sign in opening
//! `gh auth login` in a console for the user to finish. The token is never written, logged, or
//! passed to agents.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use hangar_cloud::ApiKey;

use crate::cli;

/// How long a token from gh is reused before gh is asked again.
const KEEP: Duration = Duration::from_secs(180);
const LIMIT: Duration = Duration::from_secs(10);

/// Where the user stands with the GitHub CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GhState {
    /// gh is not on PATH.
    Missing,
    SignedOut,
    /// Signed in to github.com as this login.
    SignedIn(String),
}

/// Asks gh whether it is signed in to github.com. Blocks up to a few seconds.
pub fn state() -> GhState {
    let Some(gh) = cli::on_path("gh") else { return GhState::Missing };
    match cli::run(&gh, &["auth", "status", "--hostname", "github.com"], LIMIT) {
        Ok(out) => login(&format!("{}\n{}", out.stdout, out.stderr)).map_or(GhState::SignedOut, GhState::SignedIn),
        Err(_) => GhState::SignedOut,
    }
}

/// The signed-in login in `gh auth status` output: the active account's, else the first one
/// signed in. Older gh says "Logged in to github.com as <login>", newer "... account <login>".
fn login(status: &str) -> Option<String> {
    let mut first = None;
    let mut last = None;
    for line in status.lines().map(str::trim) {
        if let Some((_, rest)) = line.split_once("Logged in to github.com ") {
            let rest = rest.strip_prefix("account ").or_else(|| rest.strip_prefix("as ")).unwrap_or(rest);
            let name = rest.split([' ', '(']).next().unwrap_or_default().trim_end_matches(',');
            last = (!name.is_empty()).then(|| name.to_string());
            first = first.or_else(|| last.clone());
        } else if line.ends_with("Active account: true") && last.is_some() {
            return last;
        } else if line.starts_with('X') || line.contains("Failed to log in") {
            last = None;
        }
    }
    first
}

/// Opens a console running `gh auth login` (Terminal on macOS), for the user to finish there.
/// `start` gives gh a console of its own; a child of the window would otherwise get the window's
/// pipes to the host.
pub fn sign_in() -> Result<(), String> {
    let gh = cli::on_path("gh").ok_or("GitHub CLI is not installed")?;
    #[cfg(target_os = "macos")]
    {
        let data = hangar_core::data_dir().ok_or("No data folder found")?;
        let body = format!("#!/bin/sh\nexec {} auth login --hostname github.com\n", cli::quoted(&gh.to_string_lossy()));
        let script = data.join("github-sign-in.command");
        std::fs::create_dir_all(&data)
            .and_then(|()| cli::terminal(&script, &body))
            .map_err(|error| format!("Could not start GitHub CLI: {error}"))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut command = std::process::Command::new("cmd");
        // Through `cmd /c`, so the console closes when gh is done, even for a gh.cmd.
        command.raw_arg(format!(
            "/c start \"GitHub sign in\" cmd /c \"\"{}\" auth login --hostname github.com\"",
            gh.display()
        ));
        cli::hidden(&mut command).spawn().map(drop).map_err(|error| format!("Could not start GitHub CLI: {error}"))
    }
}

/// A token for GitHub calls from the signed-in GitHub CLI, or None without one (public
/// repositories need none). Asks gh at most every few minutes; a missing token is not kept, so
/// signing in counts at once.
pub fn token() -> Option<Arc<ApiKey>> {
    static KEPT: Mutex<Option<(Instant, Arc<ApiKey>)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, token)) = kept.as_ref()
        && at.elapsed() < KEEP
    {
        return Some(token.clone());
    }
    let gh = cli::on_path("gh")?;
    let out = cli::run(&gh, &["auth", "token", "--hostname", "github.com"], LIMIT).ok().filter(|out| out.ok)?;
    let token = Arc::new(ApiKey::new(out.stdout));
    *kept = Some((Instant::now(), token.clone()));
    Some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_names_the_active_login() {
        let new = "github.com\n  \u{2713} Logged in to github.com account alex (keyring)\n  - Active account: true\n  \
                   - Token: gho_****\n";
        assert_eq!(login(new).as_deref(), Some("alex"));
        let old = "github.com\n  \u{2713} Logged in to github.com as alex (oauth_token)\n  \u{2713} Git operations\n";
        assert_eq!(login(old).as_deref(), Some("alex"));
        // With two accounts, the active one; a token that no longer works is not signed in.
        let two = "github.com\n  \u{2713} Logged in to github.com account work (keyring)\n  - Active account: false\n  \
                   \u{2713} Logged in to github.com account alex (keyring)\n  - Active account: true\n";
        assert_eq!(login(two).as_deref(), Some("alex"));
        let failed =
            "github.com\n  X Failed to log in to github.com account alex (keyring)\n  - Active account: true\n";
        assert_eq!(login(failed), None);
        assert_eq!(login("You are not logged into any GitHub hosts. To log in, run: gh auth login\n"), None);
    }
}

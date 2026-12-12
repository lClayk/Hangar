//! The reference pages and Luau types share a weekly disk cache. A missing docs page is a
//! normal lookup result. A missing definition file is a failed update and keeps the last copy.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone, Copy)]
pub enum Resource {
    Page,
    Definitions,
}

impl Resource {
    /// True if the local file can be read. Each concurrent request owns its partial file.
    pub fn fetch(self, url: &str, path: &Path) -> Result<bool, String> {
        let age = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok());
        if age.is_some_and(|age| age < MAX_AGE) {
            return Ok(true);
        }
        std::fs::create_dir_all(path.parent().expect("has a parent")).map_err(|e| e.to_string())?;
        // Tool calls run side by side, and other sessions share the folder: each fetch writes its own
        // partial file, and the last rename wins.
        static FETCHES: AtomicU64 = AtomicU64::new(0);
        let fetch = FETCHES.fetch_add(1, Ordering::Relaxed);
        let partial = path.with_extension(format!("{}-{fetch}.partial", std::process::id()));
        let mut curl = Command::new("curl");
        curl.args(["--silent", "--show-error", "--location", "--max-time"]);
        let context = match self {
            Self::Page => {
                curl.args(["30", "--write-out", "%{http_code}"]);
                "Could not reach Roblox's docs"
            }
            Self::Definitions => {
                curl.args(["60", "--fail"]);
                "Could not download Roblox's type definitions"
            }
        };
        let fetched = curl.arg("--output").arg(&partial).arg(url).stdin(Stdio::null()).output();
        let result = fetched.map_err(|e| e.to_string()).and_then(|output| {
            let error = String::from_utf8_lossy(&output.stderr);
            if matches!(self, Self::Page) {
                match String::from_utf8_lossy(&output.stdout).trim() {
                    "200" if output.status.success() => {}
                    "404" => return Ok(false),
                    code => return Err(format!("HTTP {code} {}", error.trim())),
                }
            } else if !output.status.success() {
                return Err(error.trim().to_string());
            }
            std::fs::rename(&partial, path).map(|()| true).map_err(|e| e.to_string())
        });
        let _ = std::fs::remove_file(&partial);
        match result {
            Err(_) if age.is_some() => Ok(true),
            Err(error) => Err(format!("{context}: {error}")),
            found => found,
        }
    }
}

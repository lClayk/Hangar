//! Skills' GitHub sources, for the host: importing skill files from a pasted link, and checking
//! whether linked skills changed there. Checks run only when the window asks (the Skills page
//! opening, the window coming to the front, or Check for updates) and reuse an answer younger than
//! an hour, so nothing polls. Each file's ETag is kept, so a check that finds nothing new is a 304,
//! which GitHub does not count against the hourly limit. The window decides what an answer means
//! for its copy of the skill (`skills::update`); agents read the same answers through the hub.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use hangar_cloud::{ApiKey, Fetched, Github, GithubError, secrets};
use hangar_core::skills::{self, GithubLink, Remote};
use serde::{Deserialize, Serialize};

/// How long a check's answer stands before the next look at GitHub.
const FRESH: Duration = Duration::from_secs(3600);

/// What the last check of one source found: the file as GitHub had it, or why it could not say.
/// Both can be set when a check failed after an earlier one succeeded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCheck {
    pub url: String,
    pub remote: Option<Remote>,
    pub error: Option<String>,
}

/// A skill file a pasted link offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offered {
    /// Its blob URL, which becomes the skill's source.
    pub url: String,
    /// Its path in the repository.
    pub path: String,
}

#[derive(Default)]
struct Entry {
    /// When GitHub was last asked; a check younger than `FRESH` is reused.
    at: Option<Instant>,
    /// The last file GitHub sent, with its ETag.
    last: Option<(Option<String>, Remote)>,
    error: Option<String>,
}

#[derive(Default)]
pub struct Sources {
    github: Github,
    entries: Mutex<HashMap<String, Entry>>,
}

/// The saved GitHub token, if any. One that can't be read counts as none.
fn token() -> Option<ApiKey> {
    secrets::load_github_token().ok().flatten()
}

/// A source URL's file: owner, repository, ref and path.
fn file(url: &str) -> Result<(GithubLink, String), String> {
    match GithubLink::parse(url) {
        Some(link @ GithubLink { file: true, git_ref: Some(_), .. }) => {
            let git_ref = link.git_ref.clone().unwrap_or_default();
            Ok((link, git_ref))
        }
        _ => Err("Not a GitHub file link".into()),
    }
}

impl Sources {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Checks each source in `urls`, asking GitHub only about those not checked within the hour,
    /// or all of them with `force`. Blocks while it asks.
    pub fn check(&self, urls: &[String], force: bool) -> Vec<SourceCheck> {
        let token = token();
        let now = Instant::now();
        urls.iter()
            .map(|url| {
                let (due, etag) = {
                    let mut entries = self.entries();
                    let entry = entries.entry(url.clone()).or_default();
                    let due = force || entry.at.is_none_or(|at| now.duration_since(at) >= FRESH);
                    if due {
                        // Claimed now, so a check that overlaps this one leaves it be.
                        entry.at = Some(now);
                    }
                    (due, entry.last.as_ref().and_then(|(etag, _)| etag.clone()))
                };
                if due {
                    let fetched = file(url).and_then(|(link, git_ref)| {
                        self.github
                            .file(&link.owner, &link.repo, &git_ref, &link.path, etag.as_deref(), token.as_ref())
                            .map_err(|error| error.to_string())
                    });
                    let mut entries = self.entries();
                    let entry = entries.entry(url.clone()).or_default();
                    match fetched {
                        Ok(Fetched::Same) => entry.error = None,
                        Ok(Fetched::Text { text, etag }) => {
                            entry.last = Some((etag, Remote::read(url, &text)));
                            entry.error = None;
                        }
                        Err(error) => entry.error = Some(error),
                    }
                }
                self.cached(url).unwrap_or_else(|| SourceCheck { url: url.clone(), remote: None, error: None })
            })
            .collect()
    }

    /// The last check of `url`, without asking GitHub; None if it was never checked.
    pub fn cached(&self, url: &str) -> Option<SourceCheck> {
        let entries = self.entries();
        let entry = entries.get(url)?;
        let remote = entry.last.as_ref().map(|(_, remote)| remote.clone());
        Some(SourceCheck { url: url.into(), remote, error: entry.error.clone() })
    }

    /// Makes failed checks due again, as when the token changed.
    pub fn forget_errors(&self) {
        for entry in self.entries().values_mut().filter(|e| e.error.is_some()) {
            entry.at = None;
        }
    }

    /// The skill files a pasted link offers: the file itself, or those in a folder or repository
    /// (`skills::candidates`).
    pub fn offered(&self, url: &str) -> Result<Vec<Offered>, String> {
        let link = GithubLink::parse(url).ok_or("Paste a link to a file or folder on github.com")?;
        let token = token();
        let fail = |error: GithubError| error.to_string();
        let git_ref = match &link.git_ref {
            Some(git_ref) => git_ref.clone(),
            None => self.github.default_branch(&link.owner, &link.repo, token.as_ref()).map_err(fail)?,
        };
        if link.file {
            return Ok(vec![Offered { url: link.blob(&git_ref, &link.path), path: link.path.clone() }]);
        }
        let paths = self.github.files(&link.owner, &link.repo, &git_ref, token.as_ref()).map_err(fail)?;
        let found = skills::candidates(&paths, &link.path);
        if found.is_empty() {
            return Err("No skill files there: no SKILL.md and no markdown files".into());
        }
        Ok(found.into_iter().map(|path| Offered { url: link.blob(&git_ref, &path), path }).collect())
    }

    /// Fetches the files at `urls` to import, and remembers each as checked just now.
    pub fn fetch(&self, urls: &[String]) -> Result<Vec<Remote>, String> {
        let token = token();
        urls.iter()
            .map(|url| {
                let (link, git_ref) = file(url)?;
                let fetched = self
                    .github
                    .file(&link.owner, &link.repo, &git_ref, &link.path, None, token.as_ref())
                    .map_err(|error| error.to_string())?;
                let Fetched::Text { text, etag } = fetched else { return Err("GitHub sent no file".to_string()) };
                let remote = Remote::read(url, &text);
                let entry = Entry { at: Some(Instant::now()), last: Some((etag, remote.clone())), error: None };
                self.entries().insert(url.clone(), entry);
                Ok(remote)
            })
            .collect()
    }
}

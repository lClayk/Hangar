//! Reading skill files from GitHub for the host: one file's text (with its ETag, so a check that
//! finds nothing new costs a 304), a repository's file list, and its default branch. Public
//! repositories need no token (60 requests an hour); a token, from the GitHub CLI when signed in, reaches
//! private ones and raises the limit. The token only travels in the Authorization header and never
//! appears in an error.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use ureq::http::{HeaderValue, Request};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::ApiKey;
use crate::client::enc;

const API: &str = "https://api.github.com";
const MAX_BODY: u64 = 4 << 20;

/// Why GitHub gave no answer, in words calm enough to show beside a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubError {
    /// No connection, DNS or TLS failure, or a timeout.
    Offline,
    /// 404: no such file, or a private repository the token (if any) can't see.
    NotFound,
    /// 401: the token is wrong or expired.
    BadToken,
    /// Out of requests for the hour.
    RateLimited,
    Http(u16),
    Invalid(String),
}

impl fmt::Display for GithubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GithubError::Offline => f.write_str("Could not reach GitHub"),
            GithubError::NotFound => f.write_str("Not found on GitHub, or the repository is private"),
            GithubError::BadToken => {
                f.write_str("GitHub refused the GitHub CLI token; sign in again with gh auth login")
            }
            GithubError::RateLimited => f.write_str("GitHub's hourly limit is used up; try again later"),
            GithubError::Http(status) => write!(f, "GitHub answered HTTP {status}"),
            GithubError::Invalid(message) => write!(f, "Unexpected answer from GitHub: {message}"),
        }
    }
}

impl std::error::Error for GithubError {}

/// A file fetched with `If-None-Match`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// The file still matches the ETag sent.
    Same,
    Text {
        text: String,
        etag: Option<String>,
    },
}

/// A blocking GitHub client; one per host.
pub struct Github {
    agent: ureq::Agent,
}

impl Default for Github {
    fn default() -> Self {
        Self::new()
    }
}

impl Github {
    pub fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .user_agent("Hangar")
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .tls_config(
                TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
            )
            .build()
            .into();
        Github { agent }
    }

    /// One GET of `path` under the API with `accept`, returning the status, ETag and body.
    fn get(
        &self,
        path: &str,
        accept: &str,
        etag: Option<&str>,
        token: Option<&ApiKey>,
    ) -> Result<(u16, Option<String>, Vec<u8>), GithubError> {
        let mut request = Request::builder()
            .uri(format!("{API}{path}"))
            .header("accept", accept)
            .header("x-github-api-version", "2022-11-28");
        if let Some(etag) = etag.and_then(|etag| HeaderValue::from_str(etag).ok()) {
            request = request.header("if-none-match", etag);
        }
        if let Some(token) = token {
            let mut value =
                HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| GithubError::BadToken)?;
            value.set_sensitive(true);
            request = request.header("authorization", value);
        }
        let request = request.body(()).map_err(|error| GithubError::Invalid(error.to_string()))?;
        let mut response = self.agent.run(request).map_err(|_| GithubError::Offline)?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let (etag, remaining) = (header("etag"), header("x-ratelimit-remaining"));
        let body = response.body_mut().with_config().limit(MAX_BODY).read_to_vec().map_err(|_| GithubError::Offline)?;
        match status {
            200..300 | 304 => Ok((status, etag, body)),
            401 => Err(GithubError::BadToken),
            404 => Err(GithubError::NotFound),
            403 | 429 if status == 429 || remaining.as_deref() == Some("0") => Err(GithubError::RateLimited),
            _ => Err(GithubError::Http(status)),
        }
    }

    /// File `path` of `owner/repo` at `git_ref`, unless it still matches `etag`.
    pub fn file(
        &self,
        owner: &str,
        repo: &str,
        git_ref: &str,
        path: &str,
        etag: Option<&str>,
        token: Option<&ApiKey>,
    ) -> Result<Fetched, GithubError> {
        let path = path.split('/').map(enc).collect::<Vec<_>>().join("/");
        let url = format!("/repos/{}/{}/contents/{path}?ref={}", enc(owner), enc(repo), enc(git_ref));
        let (status, etag, body) = self.get(&url, "application/vnd.github.raw", etag, token)?;
        if status == 304 {
            return Ok(Fetched::Same);
        }
        let text = String::from_utf8(body).map_err(|_| GithubError::Invalid("the file is not UTF-8 text".into()))?;
        Ok(Fetched::Text { text, etag })
    }

    /// The default branch of `owner/repo`.
    pub fn default_branch(&self, owner: &str, repo: &str, token: Option<&ApiKey>) -> Result<String, GithubError> {
        #[derive(Deserialize)]
        struct Repo {
            default_branch: String,
        }
        let (_, _, body) =
            self.get(&format!("/repos/{}/{}", enc(owner), enc(repo)), "application/vnd.github+json", None, token)?;
        let repo: Repo = serde_json::from_slice(&body).map_err(|error| GithubError::Invalid(error.to_string()))?;
        Ok(repo.default_branch)
    }

    /// Every file path in `owner/repo` at `git_ref`, in one request.
    pub fn files(
        &self,
        owner: &str,
        repo: &str,
        git_ref: &str,
        token: Option<&ApiKey>,
    ) -> Result<Vec<String>, GithubError> {
        #[derive(Deserialize)]
        struct Tree {
            tree: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            path: String,
            #[serde(rename = "type")]
            kind: String,
        }
        let url = format!("/repos/{}/{}/git/trees/{}?recursive=1", enc(owner), enc(repo), enc(git_ref));
        let (_, _, body) = self.get(&url, "application/vnd.github+json", None, token)?;
        let tree: Tree = serde_json::from_slice(&body).map_err(|error| GithubError::Invalid(error.to_string()))?;
        Ok(tree.tree.into_iter().filter(|e| e.kind == "blob").map(|e| e.path).collect())
    }
}

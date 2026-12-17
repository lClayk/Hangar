//! The blocking HTTP client, its errors, retries and polling. The calls themselves live in the
//! modules beside this one, each as an `impl Client` block.

use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use ureq::http::{HeaderValue, Method, Request};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::ApiKey;

/// Where Open Cloud lives.
const ROBLOX_API: &str = "https://apis.roblox.com";

/// Attempts per request, counting the first. Only 429s and 5xx (not on POST) are retried.
const MAX_ATTEMPTS: u32 = 4;
/// The longest a `Retry-After` may make us wait before one retry.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);
/// Response bodies larger than this are refused (a DataStore entry is at most 4 MB).
const MAX_BODY: u64 = 32 << 20;

/// Why Roblox refuses a key. Roblox also expires a key nobody used for 60 days.
const REFUSED: &str = "The key was refused (wrong, expired, turned off, unused for 60 days, or IP-restricted)";

/// A failed Open Cloud call. No variant ever holds the key: messages from Roblox and from the
/// network are scrubbed of it before they get here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 401: the key is wrong, expired, disabled, or not allowed from this IP; with Roblox's
    /// message, as each of these three carries when it sent one.
    Unauthorized(String),
    /// 403: the key lacks the scope, or does not reach this experience.
    Forbidden(String),
    /// 404.
    NotFound(String),
    /// 429 that outlasted the retries.
    RateLimited,
    /// Any other non-2xx status, with Roblox's message when it sent one.
    Http { status: u16, message: String },
    /// DNS, connection, TLS or timeout.
    Network(String),
    /// A 2xx response that doesn't match Roblox's docs.
    InvalidResponse(String),
    /// Roblox accepted the request but the operation it started failed (e.g. an asset upload).
    Failed(String),
    /// A task or operation was still running when we stopped polling.
    TimedOut,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let with = |f: &mut fmt::Formatter<'_>, text: &str, message: &str| match message.is_empty() {
            true => f.write_str(text),
            false => write!(f, "{text}: {message}"),
        };
        match self {
            _ if self.moderated() => f.write_str(
                "Roblox refuses the key's owner: that Roblox account is under moderation (roblox.com shows why). \
                 Calls work again once it ends; trying again before then does not help.",
            ),
            Error::Unauthorized(message) => with(f, REFUSED, message),
            Error::Forbidden(message) => with(f, "The key lacks this permission or experience", message),
            Error::NotFound(message) => with(f, "Not found", message),
            Error::RateLimited => f.write_str("Rate limited by Roblox"),
            Error::Http { status, message } if message.is_empty() => write!(f, "HTTP {status}"),
            Error::Http { status, message } => write!(f, "HTTP {status}: {message}"),
            Error::Network(message) => write!(f, "Network error: {message}"),
            Error::InvalidResponse(message) => write!(f, "Unexpected response from Roblox: {message}"),
            Error::Failed(message) => write!(f, "Roblox accepted the request, then could not finish it: {message}"),
            Error::TimedOut => f.write_str("Timed out waiting for Roblox"),
        }
    }
}

impl Error {
    /// Roblox refused because the key owner's account is moderated, which no key change fixes.
    pub fn moderated(&self) -> bool {
        matches!(self, Error::Unauthorized(message) | Error::Forbidden(message) if message.contains("User is moderated"))
    }

    /// Whether Roblox may have done what was asked although the call failed: the request may have
    /// reached it before the connection dropped, it failed on Roblox's side, or the wait for it ran
    /// out. A POST that failed so is never retried, since it may have run.
    pub fn maybe_done(&self) -> bool {
        matches!(self, Error::Network(_) | Error::TimedOut | Error::Http { status: 500.., .. })
    }
}

impl std::error::Error for Error {}

/// A blocking Open Cloud client. Cheap to share: one per host is enough.
pub struct Client {
    agent: ureq::Agent,
    base_url: String,
    /// The first retry's wait when Roblox sends no `Retry-After`; it doubles per attempt.
    pub(crate) retry_delay: Duration,
    /// How often `poll` asks whether a task or operation is done.
    pub(crate) poll_interval: Duration,
    /// Where the public web APIs (`users`, `groups`, `games`) live: None for `<host>.roblox.com`,
    /// else `<base>/<host>`, for a local test server.
    web_base: Option<String>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

/// How the key travels: in the `x-api-key` header, (introspection only) inside the body, or not at
/// all, for Roblox's public web APIs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Auth {
    Header,
    InBody,
    Public,
}

impl Client {
    pub fn new() -> Self {
        Client { web_base: None, ..Self::with_base_url(ROBLOX_API) }
    }

    /// A client for another base URL, such as a local test server.
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        let agent = agent(Duration::from_secs(15), Duration::from_secs(120));
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        Client {
            agent,
            web_base: Some(base_url.clone()),
            base_url,
            retry_delay: Duration::from_millis(500),
            poll_interval: Duration::from_secs(2),
        }
    }

    /// GET a public web API that needs no key, such as `("users", "/v1/users/1")`, and parse the
    /// JSON answer.
    pub(crate) fn get_public<T: DeserializeOwned>(&self, host: &str, path: &str) -> Result<T, Error> {
        let url = match &self.web_base {
            None => format!("https://{host}.roblox.com{path}"),
            Some(base) => format!("{base}/{host}{path}"),
        };
        parse(&self.send_to(&ApiKey::new(String::new()), Auth::Public, Method::GET, &url, None, MAX_BODY)?)
    }

    /// GET a whole URL Roblox handed out, such as an asset's CDN location, with no key and a body
    /// of at most `limit` bytes.
    pub(crate) fn download(&self, url: &str, limit: u64) -> Result<Vec<u8>, Error> {
        self.send_to(&ApiKey::new(String::new()), Auth::Public, Method::GET, url, None, limit)
    }

    /// GET `path` (already encoded, with any query) and parse the JSON answer.
    pub(crate) fn get<T: DeserializeOwned>(&self, key: &ApiKey, path: &str) -> Result<T, Error> {
        parse(&self.send(key, Auth::Header, Method::GET, path, None)?)
    }

    /// Send `body` as JSON and parse the JSON answer.
    pub(crate) fn send_json<T: DeserializeOwned>(
        &self,
        key: &ApiKey,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, Error> {
        parse(&self.send_body(key, method, path, body)?)
    }

    /// Send `body` as JSON. Returns the body of a 2xx answer.
    pub(crate) fn send_body(
        &self,
        key: &ApiKey,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<Vec<u8>, Error> {
        let body = serde_json::to_vec(body).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        self.send(key, Auth::Header, method, path, Some(("application/json", &body)))
    }

    /// One request with retries. Returns the body of a 2xx answer.
    pub(crate) fn send(
        &self,
        key: &ApiKey,
        auth: Auth,
        method: Method,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Vec<u8>, Error> {
        self.send_to(key, auth, method, &format!("{}{path}", self.base_url), body, MAX_BODY)
    }

    /// `send` to a whole URL, refusing an answer larger than `limit`.
    fn send_to(
        &self,
        key: &ApiKey,
        auth: Auth,
        method: Method,
        url: &str,
        body: Option<(&str, &[u8])>,
        limit: u64,
    ) -> Result<Vec<u8>, Error> {
        let mut attempt = 0;
        loop {
            let mut request = Request::builder().method(method.clone()).uri(url);
            if auth == Auth::Header {
                // A key that can't be a header value can't be valid either.
                let mut value = HeaderValue::from_str(key.expose()).map_err(|_| Error::Unauthorized(String::new()))?;
                value.set_sensitive(true);
                request = request.header("x-api-key", value);
            }
            let result = match body {
                Some((content_type, bytes)) => {
                    let request = request.header("content-type", content_type).body(bytes);
                    self.agent.run(request.map_err(|error| Error::Network(error.to_string()))?)
                }
                None => self.agent.run(request.body(()).map_err(|error| Error::Network(error.to_string()))?),
            };
            let mut response = result.map_err(|error| Error::Network(scrub(&error.to_string(), key)))?;

            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok()?.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            let bytes = response
                .body_mut()
                .with_config()
                .limit(limit)
                .read_to_vec()
                .map_err(|error| Error::Network(scrub(&error.to_string(), key)))?;
            if (200..300).contains(&status) {
                return Ok(bytes);
            }
            // A 5xx on POST may have done the work (run a script, published a place), so only GETs
            // and the idempotent PATCHes retry it. A 429 was never processed, so it always retries.
            let retryable = status == 429 || (status >= 500 && method != Method::POST);
            attempt += 1;
            if retryable && attempt < MAX_ATTEMPTS {
                let backoff = self.retry_delay * 2u32.pow(attempt - 1);
                thread::sleep(retry_after.unwrap_or(backoff).min(MAX_RETRY_WAIT));
                continue;
            }
            return Err(status_error(status, &bytes, key));
        }
    }

    /// Calls `check` every `poll_interval` until it returns a value, for at most `limit`.
    pub(crate) fn poll<T>(
        &self,
        limit: Duration,
        mut check: impl FnMut() -> Result<Option<T>, Error>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(done) = check()? {
                return Ok(done);
            }
            if Instant::now() + self.poll_interval > deadline {
                return Err(Error::TimedOut);
            }
            thread::sleep(self.poll_interval);
        }
    }
}

/// A blocking agent with these timeouts that hands every status to the caller.
pub(crate) fn agent(connect: Duration, recv: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("Hangar")
        .http_status_as_error(false)
        .timeout_connect(Some(connect))
        .timeout_recv_response(Some(recv))
        // Trust the Windows certificate store through schannel, like Rojo Manager.
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .build()
        .into()
}

/// A JSON answer as `T`.
pub(crate) fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|error| Error::InvalidResponse(error.to_string()))
}

fn status_error(status: u16, body: &[u8], key: &ApiKey) -> Error {
    let message = scrub(&error_message(body), key);
    match status {
        401 => Error::Unauthorized(message),
        403 => Error::Forbidden(message),
        404 => Error::NotFound(message),
        429 => Error::RateLimited,
        _ => Error::Http { status, message },
    }
}

/// Roblox's APIs disagree on error shapes: v2 and assets send `message`, developer products
/// `errorMessage`, older APIs `error`. Anything else falls back to the raw text.
fn error_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text) {
        for field in ["message", "errorMessage", "error"] {
            if let Some(serde_json::Value::String(message)) = map.get(field) {
                return message.clone();
            }
        }
    }
    text.into_owned()
}

/// Removes the key from text bound for an error and keeps it short.
pub(crate) fn scrub(text: &str, key: &ApiKey) -> String {
    let secret = key.expose();
    let text = if secret.is_empty() { text.to_owned() } else { text.replace(secret, "[key]") };
    match text.char_indices().nth(300) {
        Some((cut, _)) => format!("{}...", &text[..cut]),
        None => text,
    }
}

/// Percent-encodes one path segment or query value.
pub(crate) fn enc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A page of results. `next_page_token` goes back in to get the next one.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_page_token: Option<String>,
}

/// Appends `name` (with its `&` or `?`), `=` and the encoded `value` to `path`, when there is a
/// value: a page token or cursor.
pub(crate) fn push_query(path: &mut String, name: &str, value: Option<&str>) {
    if let Some(value) = value {
        path.push_str(&format!("{name}={}", enc(value)));
    }
}

/// Roblox sends an empty token, or none, on the last page.
pub(crate) fn token(token: Option<String>) -> Option<String> {
    token.filter(|token| !token.is_empty())
}

/// A multipart/form-data body. Returns its content type and bytes.
pub(crate) fn multipart(parts: &[Part]) -> (String, Vec<u8>) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let mut seed = now.as_nanos() ^ u128::from(std::process::id());
    let boundary = loop {
        let boundary = format!("hangar-{seed:032x}");
        if !parts.iter().any(|part| contains(part.data, boundary.as_bytes())) {
            break boundary;
        }
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    };
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"", part.name).as_bytes(),
        );
        if let Some((file_name, content_type)) = part.file {
            body.extend_from_slice(
                format!("; filename=\"{}\"\r\nContent-Type: {}", header_safe(file_name), header_safe(content_type))
                    .as_bytes(),
            );
        }
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(part.data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// One form field. `file` is `(file name, content type)` for a file part.
pub(crate) struct Part<'a> {
    pub name: &'static str,
    pub file: Option<(&'a str, &'a str)>,
    pub data: &'a [u8],
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Keeps caller text from breaking out of a multipart header.
fn header_safe(value: &str) -> String {
    value.chars().map(|c| if c == '"' || c.is_control() { '_' } else { c }).collect()
}

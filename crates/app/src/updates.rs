//! App updates, for the host: checks Hangar's GitHub releases on start and every few hours (a
//! thread that sleeps in between, so nothing runs at idle), unless Automatic update checks is off,
//! and installs the newest on request.
//!
//! A release is tagged `vX.Y.Z` and carries `Hangar-X.Y.Z-windows-x64.zip`, which holds
//! `Hangar.exe`, `HangarMCP.exe` and `hangar-sync.exe` at its root, `Hangar-X.Y.Z-macos.zip`, which
//! holds `Hangar.app`, and `SHA256SUMS.txt` with the zips' SHA-256 (GitHub's own asset digest is
//! used when the API gives one). On Windows installing renames each running exe aside
//! (`Hangar.exe.<pid>.old`, which Windows allows), moves the new one into place and restarts the
//! host. HangarMCP sessions keep running from their renamed file, and `remove_replaced` deletes the
//! old files on a later start once nothing runs them. On macOS the whole .app is replaced.
//!
//! Beta updates also offer pre-releases. `HANGAR_UPDATE_FEED` names a local JSON file shaped like
//! GitHub's releases list to test with; its assets' `browser_download_url` are then local paths.
//! A repository with no releases, or one that cannot be read (private), offers nothing, quietly.

use std::fmt::Write as _;
use std::fs;
use std::io::{Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const REPO_URL: &str = "https://github.com/lClayk/Hangar";
const RELEASES_API: &str = "https://api.github.com/repos/lClayk/Hangar/releases?per_page=30";
/// The files a release may replace, at the zip's root. Anything else in the zip is ignored.
#[cfg(windows)]
const FILES: [&str; 3] = ["Hangar.exe", "HangarMCP.exe", "hangar-sync.exe"];
/// The release download for this system, `Hangar-X.Y.Z-<ASSET>.zip`, and the system's name.
#[cfg(windows)]
const ASSET: (&str, &str) = ("windows-x64", "Windows");
#[cfg(target_os = "macos")]
const ASSET: (&str, &str) = ("macos", "macOS");
/// The app bundle in the macOS zip, the only part of it that is installed.
#[cfg(target_os = "macos")]
const BUNDLE: &str = "Hangar.app";
/// Replaced executables end with this; see `remove_replaced`.
const ASIDE: &str = ".old";
/// How long between checks after the first.
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// The first check waits this long after the host starts, so it never adds to startup.
const FIRST: Duration = Duration::from_secs(10);

/// One release as GitHub's API lists it; only the fields used here.
#[derive(Clone, Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Clone, Debug, Deserialize)]
struct Asset {
    name: String,
    #[serde(default)]
    browser_download_url: String,
    /// "sha256:<hex>", when GitHub computed it.
    #[serde(default)]
    digest: Option<String>,
}

/// A release newer than this Hangar, as the window shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub version: String,
    /// When it was published, in seconds since 1970.
    pub published: Option<u64>,
    /// Its notes, GitHub Markdown (see `notes`).
    pub notes: String,
    pub beta: bool,
    /// The version before it, and the link comparing the two on GitHub, built from the tags.
    pub since: String,
    pub compare: String,
}

/// What the updater is doing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    /// Downloading or installing, with a line saying how far it got.
    Installing(String),
    /// Installing failed; why.
    Failed(String),
    /// Installed; the host is restarting into the new version.
    Restarting,
}

/// The updater's state, sent to the window whenever it changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateState {
    /// Newer releases, newest first. Empty when up to date.
    pub offers: Vec<Offer>,
    pub phase: Phase,
    /// When the last check finished, in seconds since 1970.
    pub checked: Option<u64>,
    /// Why the last check could not tell, for Settings. Never shown anywhere else.
    pub problem: Option<String>,
}

enum Job {
    Check,
    Install,
}

/// The host's updater. `start` it once; it reports through the callbacks it was given.
pub struct Updater {
    state: Mutex<(UpdateState, Option<Release>)>,
    jobs: mpsc::Sender<Job>,
}

impl Updater {
    /// Starts the checking thread. `changed` runs (on that thread) whenever `state` changes, and
    /// `restart` once an update is installed. `app_dir` holds the running exes.
    pub fn start(app_dir: PathBuf, changed: fn(), restart: fn()) -> std::sync::Arc<Updater> {
        let (jobs, inbox) = mpsc::channel();
        let updater = std::sync::Arc::new(Updater { state: Mutex::default(), jobs });
        let worker = std::sync::Arc::clone(&updater);
        std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                let mut wait = FIRST;
                loop {
                    // The timer also sends the daily count, which keeps going with checks off.
                    match inbox.recv_timeout(wait) {
                        Ok(Job::Check) => {
                            crate::telemetry::count();
                            worker.check(changed)
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            crate::telemetry::count();
                            if !hangar_core::Settings::load().update_checks_off {
                                worker.check(changed)
                            }
                        }
                        Ok(Job::Install) => {
                            if worker.install(&app_dir, changed) {
                                return restart();
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    wait = EVERY;
                }
            })
            .expect("the updates thread starts");
        updater
    }

    pub fn state(&self) -> UpdateState {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0.clone()
    }

    /// Check now (Settings' Check for updates, or after Beta updates or Automatic update checks
    /// changed), whether or not automatic checks are on.
    pub fn check_now(&self) {
        let _ = self.jobs.send(Job::Check);
    }

    /// Install the newest offer, then restart.
    pub fn install_now(&self) {
        let _ = self.jobs.send(Job::Install);
    }

    fn set(&self, changed: fn(), change: impl FnOnce(&mut UpdateState)) {
        change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner).0);
        changed();
    }

    fn check(&self, changed: fn()) {
        self.set(changed, |s| s.phase = Phase::Checking);
        let beta = hangar_core::Settings::load().beta_updates;
        let found = fetch();
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (state, newest) = &mut *guard;
        match found {
            Ok(releases) => {
                let newer = newer(releases, env!("CARGO_PKG_VERSION"), beta);
                state.offers = offers(&newer, env!("CARGO_PKG_VERSION"));
                *newest = newer.into_iter().next();
                state.problem = None;
            }
            Err(error) => {
                crate::log::line(&format!("update check failed: {error}"));
                state.problem = Some(error);
            }
        }
        state.checked = Some(unix(SystemTime::now()));
        state.phase = Phase::Idle;
        drop(guard);
        changed();
    }

    /// Downloads, checks and swaps in the newest release; true when it is in place.
    fn install(&self, app_dir: &Path, changed: fn()) -> bool {
        let Some(release) = self.state.lock().unwrap_or_else(PoisonError::into_inner).1.clone() else { return false };
        let progress = |text: String| self.set(changed, |s| s.phase = Phase::Installing(text));
        progress("Downloading".into());
        match install(&release, app_dir, &progress) {
            Ok(()) => {
                crate::log::line(&format!("installed {}; restarting", release.tag_name));
                crate::telemetry::track(crate::telemetry::Usage::UpdateInstalled { beta: release.prerelease });
                self.set(changed, |s| s.phase = Phase::Restarting);
                true
            }
            Err(error) => {
                crate::log::line(&format!("update to {} failed: {error}", release.tag_name));
                self.set(changed, |s| s.phase = Phase::Failed(error));
                false
            }
        }
    }
}

/// `v?MAJOR.MINOR.PATCH` with no leading zeros and nothing else, like a release tag.
pub fn stable_version(tag: &str) -> Option<(u32, u32, u32)> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.').map(|part| {
        let canonical =
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
        if canonical { part.parse().ok() } else { None }
    });
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// The releases newer than `installed`, newest first: published ones with a plain version tag,
/// pre-releases only with `beta`. A build like "0.2.0-dev" counts as before 0.2.0.
fn newer(releases: Vec<Release>, installed: &str, beta: bool) -> Vec<Release> {
    let (number, dev) = installed.split_once('-').map_or((installed, false), |(number, _)| (number, true));
    let Some(current) = stable_version(number) else { return Vec::new() };
    let mut newer: Vec<_> = releases
        .into_iter()
        .filter(|r| !r.draft && (beta || !r.prerelease))
        .filter_map(|r| Some((stable_version(&r.tag_name)?, r)))
        .filter(|(version, _)| *version > current || (*version == current && dev))
        .collect();
    newer.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    newer.dedup_by(|a, b| a.0 == b.0);
    newer.into_iter().map(|(_, release)| release).collect()
}

/// What the window shows of each newer release. Links are built here from validated tags, never
/// taken from release metadata.
fn offers(newer: &[Release], installed: &str) -> Vec<Offer> {
    newer
        .iter()
        .enumerate()
        .map(|(index, release)| {
            let version = release.tag_name.trim_start_matches('v').to_string();
            let before = newer.get(index + 1).map(|r| r.tag_name.clone());
            let since = before.as_deref().map_or(installed, |tag| tag.trim_start_matches('v')).to_string();
            let from = before.unwrap_or_else(|| format!("v{installed}"));
            Offer {
                compare: format!("{REPO_URL}/compare/{from}...{}", release.tag_name),
                since,
                version,
                published: release.published_at.as_deref().and_then(parse_time),
                notes: release.body.clone().unwrap_or_default(),
                beta: release.prerelease,
            }
        })
        .collect()
}

/// The feed's releases, or GitHub's. A repository GitHub will not show (private, or none yet)
/// lists nothing rather than failing.
fn fetch() -> Result<Vec<Release>, String> {
    if let Some(feed) = std::env::var_os("HANGAR_UPDATE_FEED") {
        let bytes = fs::read(&feed).map_err(|e| format!("Could not read the update feed: {e}"))?;
        return serde_json::from_slice(&bytes).map_err(|e| format!("The update feed is unreadable: {e}"));
    }
    let mut response = agent()
        .get(RELEASES_API)
        .header("accept", "application/vnd.github+json")
        .call()
        .map_err(|_| "Could not reach GitHub".to_string())?;
    match response.status().as_u16() {
        200 => response
            .body_mut()
            .read_to_vec()
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| "GitHub sent an unreadable answer".to_string()),
        401 | 403 | 404 => Ok(Vec::new()),
        status => Err(format!("GitHub answered {status}")),
    }
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("Hangar")
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .build()
        .into()
}

/// Downloads `release`'s zip, checks its SHA-256, and swaps its files into `app_dir` (on macOS, the
/// bundle around it).
fn install(release: &Release, app_dir: &Path, progress: &dyn Fn(String)) -> Result<(), String> {
    let version = release.tag_name.trim_start_matches('v');
    let name = format!("Hangar-{version}-{}.zip", ASSET.0);
    let missing = || format!("The release has no download for {}", ASSET.1);
    let asset = release.assets.iter().find(|a| a.name == name).ok_or_else(missing)?;
    let data = download(release, asset, progress)?;
    let expected = match asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) {
        Some(hex) => hex.to_string(),
        None => checksum_from_sums(release, &name)?,
    };
    if !sha256(&data).eq_ignore_ascii_case(expected.trim()) {
        return Err("The download's checksum did not match, so nothing was changed".into());
    }
    progress("Installing".into());
    // A bundle is staged beside itself, so it can be renamed into place.
    #[cfg(target_os = "macos")]
    let bundle = bundle_of(app_dir)?;
    #[cfg(target_os = "macos")]
    let place = bundle.parent().unwrap_or(app_dir);
    #[cfg(windows)]
    let place = app_dir;
    let staged = place.join(format!(".update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "Hangar's folder is not writable".to_string(),
        _ => format!("Could not prepare the update: {e}"),
    })?;
    #[cfg(windows)]
    let result = unpack(&data, &staged).and_then(|()| swap(&staged, app_dir));
    #[cfg(target_os = "macos")]
    let result = unpack_bundle(&data, &staged).and_then(|()| replace_bundle(&staged, bundle));
    let _ = fs::remove_dir_all(&staged);
    result
}

/// The asset's bytes: from GitHub, at a link built from the tag, or from the feed's local path.
fn download(release: &Release, asset: &Asset, progress: &dyn Fn(String)) -> Result<Vec<u8>, String> {
    if std::env::var_os("HANGAR_UPDATE_FEED").is_some() {
        let path = asset.browser_download_url.trim_start_matches("file:///");
        return fs::read(path).map_err(|e| format!("Could not read {}: {e}", asset.name));
    }
    let url = format!("{REPO_URL}/releases/download/{}/{}", release.tag_name, asset.name);
    let failed = |e: &dyn std::fmt::Display| format!("Could not download {}: {e}", asset.name);
    let mut response = agent().get(&url).call().map_err(|e| failed(&e))?;
    if response.status().as_u16() != 200 {
        return Err(failed(&format!("GitHub answered {}", response.status().as_u16())));
    }
    let total = response.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let mut reader = response.body_mut().as_reader();
    let (mut data, mut buffer, mut shown) = (Vec::new(), vec![0u8; 64 * 1024], u64::MAX);
    loop {
        let read = reader.read(&mut buffer).map_err(|e| failed(&e))?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(&buffer[..read]);
        // A new line once per whole megabyte, so the window redraws only a few dozen times.
        let mb = data.len() as u64 / (1024 * 1024);
        if mb != shown {
            shown = mb;
            progress(match total {
                Some(total) => format!("Downloading {mb} of {} MB", total.div_ceil(1024 * 1024)),
                None => format!("Downloading {mb} MB"),
            });
        }
    }
    Ok(data)
}

/// The zip's SHA-256 from the release's SHA256SUMS.txt (`<hex>  <name>` lines).
fn checksum_from_sums(release: &Release, name: &str) -> Result<String, String> {
    let missing = || "The release has no checksum, so it was not installed".to_string();
    let sums = release.assets.iter().find(|a| a.name == "SHA256SUMS.txt").ok_or_else(missing)?;
    let text = String::from_utf8(download(release, sums, &|_| {})?).map_err(|_| missing())?;
    text.lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find(|(_, file)| file.trim().trim_start_matches('*') == name)
        .map(|(hex, _)| hex.to_string())
        .ok_or_else(missing)
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// Writes the zip's known files (`FILES`, at its root) into `into`. Hangar.exe must be there.
#[cfg(windows)]
fn unpack(data: &[u8], into: &Path) -> Result<(), String> {
    let mut zipped = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| format!("The download is unreadable: {e}"))?;
    for index in 0..zipped.len() {
        let mut file = zipped.by_index(index).map_err(|e| format!("The download is unreadable: {e}"))?;
        let Some(name) = file.enclosed_name().and_then(|p| p.to_str().map(str::to_string)) else { continue };
        if file.is_dir() || !FILES.contains(&name.as_str()) {
            continue;
        }
        let mut output = fs::File::create(into.join(&name)).map_err(|e| e.to_string())?;
        std::io::copy(&mut file, &mut output).and_then(|_| output.flush()).map_err(|e| e.to_string())?;
    }
    if !into.join(FILES[0]).is_file() {
        return Err("The download does not contain Hangar".into());
    }
    Ok(())
}

/// Moves each staged file into `app_dir`, renaming the one it replaces aside. On failure the
/// files already moved are put back; on success the ones aside are deleted where possible (a
/// running exe's is left for `remove_replaced`).
#[cfg(windows)]
fn swap(staged: &Path, app_dir: &Path) -> Result<(), String> {
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = FILES.iter().filter(|name| staged.join(name).is_file()).try_for_each(|name| {
        let target = app_dir.join(name);
        let aside = target.exists().then(|| app_dir.join(format!("{name}.{}{ASIDE}", std::process::id())));
        if let Some(aside) = &aside {
            let _ = fs::remove_file(aside);
            fs::rename(&target, aside)?;
        }
        done.push((target.clone(), aside));
        fs::rename(staged.join(name), &target)
    });
    if let Err(error) = result {
        for (target, aside) in done.into_iter().rev() {
            if let Some(aside) = aside {
                let _ = fs::remove_file(&target);
                let _ = fs::rename(&aside, &target);
            }
        }
        return Err(format!("Could not replace Hangar's files: {error}"));
    }
    for aside in done.into_iter().filter_map(|(_, aside)| aside) {
        let _ = fs::remove_file(aside);
    }
    Ok(())
}

/// The .app bundle the running executable is in, given its folder (`Contents/MacOS`).
#[cfg(target_os = "macos")]
fn bundle_of(app_dir: &Path) -> Result<&Path, String> {
    let bundle = app_dir.parent().and_then(Path::parent).filter(|_| app_dir.ends_with("Contents/MacOS"));
    let bundle = bundle.filter(|bundle| bundle.extension().is_some_and(|extension| extension == "app"));
    bundle.ok_or_else(|| "Hangar is not running from its app, so it cannot update itself".to_string())
}

/// Writes the zip's `Hangar.app` folder into `into`, keeping executables executable. Entries
/// outside it are skipped. The app's executable must be there.
#[cfg(target_os = "macos")]
fn unpack_bundle(data: &[u8], into: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut zipped = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| format!("The download is unreadable: {e}"))?;
    for index in 0..zipped.len() {
        let mut file = zipped.by_index(index).map_err(|e| format!("The download is unreadable: {e}"))?;
        let Some(path) = file.enclosed_name() else { continue };
        let Ok(relative) = path.strip_prefix(BUNDLE) else { continue };
        if file.is_dir() || relative.as_os_str().is_empty() {
            continue;
        }
        let target = into.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut output = fs::File::create(&target).map_err(|e| e.to_string())?;
        std::io::copy(&mut file, &mut output).and_then(|_| output.flush()).map_err(|e| e.to_string())?;
        if let Some(mode) = file.unix_mode() {
            output.set_permissions(fs::Permissions::from_mode(mode & 0o777)).map_err(|e| e.to_string())?;
        }
    }
    if !into.join("Contents/MacOS/Hangar").is_file() {
        return Err("The download does not contain Hangar".into());
    }
    Ok(())
}

/// Replaces the whole bundle with `staged`, so no file of the old version stays behind to break
/// the bundle's signature. The old bundle is renamed aside and deleted (macOS allows that while it
/// runs; HangarMCP sessions keep their open executable); if the new one cannot take its place, the
/// old one is put back.
#[cfg(target_os = "macos")]
fn replace_bundle(staged: &Path, bundle: &Path) -> Result<(), String> {
    let mut name = bundle.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}{ASIDE}", std::process::id()));
    let aside = bundle.with_file_name(name);
    fs::rename(bundle, &aside).map_err(|e| format!("Could not replace Hangar: {e}"))?;
    if let Err(error) = fs::rename(staged, bundle) {
        let _ = fs::rename(&aside, bundle);
        return Err(format!("Could not replace Hangar: {error}"));
    }
    let _ = fs::remove_dir_all(&aside);
    Ok(())
}

/// A name `swap` gives a replaced exe: `<name>.exe.<pid>.old`.
fn moved_aside(name: &str) -> bool {
    let split = name.strip_suffix(ASIDE).and_then(|rest| rest.rsplit_once('.'));
    split.is_some_and(|(file, pid)| {
        file.to_ascii_lowercase().ends_with(".exe") && !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Deletes the exes an earlier update moved aside. One a HangarMCP session still runs cannot be
/// deleted yet and stays for the next start. Only `app_dir` itself is looked at. macOS replaces
/// the whole bundle at once, so this finds nothing there.
pub fn remove_replaced(app_dir: &Path) {
    let Ok(entries) = fs::read_dir(app_dir) else { return };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_file()) && moved_aside(&entry.file_name().to_string_lossy()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn unix(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// "2026-12-01T17:06:03Z" (GitHub's form) in seconds since 1970.
fn parse_time(text: &str) -> Option<u64> {
    let (date, time) = text.strip_suffix('Z')?.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.split('.').next()?.parse::<i64>().ok());
    let (h, min, s) = (t.next()??, t.next()??, t.next()??);
    // Days from 1970-01-01 to the date (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + min * 60 + s).ok()
}

/// One line of release notes as the update popover shows it: a bullet or a short paragraph, with
/// its leading bold phrase ("**Faster search.** Jump straight to ...") kept apart.
#[derive(Debug, PartialEq, Eq)]
pub struct Note {
    pub bullet: bool,
    pub bold: String,
    pub text: String,
}

/// Reads a release body's Markdown into notes: `- ` / `* ` bullets (continuation lines joined),
/// and paragraphs. Headings, images, rules, HTML and code blocks are left out; links keep their
/// text; other emphasis and code marks are dropped.
pub fn notes(body: &str) -> Vec<Note> {
    let mut notes: Vec<Note> = Vec::new();
    let mut open = false;
    let mut fenced = false;
    let mut raw: Vec<(bool, String)> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            fenced = !fenced;
            open = false;
            continue;
        }
        let skip = trimmed.starts_with('#')
            || trimmed.starts_with("![")
            || trimmed.starts_with('<')
            || trimmed.chars().all(|c| matches!(c, '-' | '*' | '_' | ' ')) && trimmed.len() >= 3;
        if fenced || trimmed.is_empty() || skip {
            open = false;
            continue;
        }
        let bullet = ["- ", "* ", "+ "].iter().find_map(|marker| trimmed.strip_prefix(marker));
        match bullet {
            Some(text) => raw.push((true, text.to_string())),
            None if open => {
                if let Some((_, last)) = raw.last_mut() {
                    last.push(' ');
                    last.push_str(trimmed);
                }
            }
            None => raw.push((false, trimmed.to_string())),
        }
        open = true;
    }
    for (bullet, text) in raw {
        let text = inline(&text);
        let (bold, rest) = match text.strip_prefix("**").and_then(|t| t.split_once("**")) {
            Some((bold, rest)) => (bold.trim().to_string(), rest.trim()),
            None => (String::new(), text.as_str()),
        };
        let rest = rest.replace("**", "").replace("__", "");
        if !bold.is_empty() || !rest.is_empty() {
            notes.push(Note { bullet, bold, text: rest });
        }
    }
    notes
}

/// Links to their text, inline images and code marks out; bold marks stay for `notes`.
fn inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        let image = rest[..start].ends_with('!');
        out.push_str(&rest[..start - usize::from(image)]);
        let after = &rest[start + 1..];
        match after.find("](").and_then(|close| Some((close, after[close + 2..].find(')')?))) {
            Some((close, end)) => {
                if !image {
                    out.push_str(&after[..close]);
                }
                rest = &after[close + 2 + end + 1..];
            }
            None => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace('`', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool) -> Release {
        Release { tag_name: tag.into(), body: None, published_at: None, prerelease, draft: false, assets: Vec::new() }
    }

    fn tags(releases: &[Release]) -> Vec<&str> {
        releases.iter().map(|r| r.tag_name.as_str()).collect()
    }

    #[test]
    fn newer_releases_come_newest_first_with_pre_releases_only_for_beta() {
        let all = || {
            vec![
                release("v0.1.0", false),
                release("v0.3.0", true),
                release("v0.2.0", false),
                release("v0.2.1-rc.1", true),
                Release { draft: true, ..release("v0.4.0", false) },
            ]
        };
        assert_eq!(tags(&newer(all(), "0.1.0", false)), ["v0.2.0"]);
        assert_eq!(tags(&newer(all(), "0.1.0", true)), ["v0.3.0", "v0.2.0"]);
        assert_eq!(tags(&newer(all(), "0.3.0", true)), Vec::<&str>::new());
        assert_eq!(tags(&newer(all(), "0.2.0-dev", false)), ["v0.2.0"]);
    }

    #[test]
    fn offers_compare_each_release_with_the_one_before() {
        let newer = newer(vec![release("v0.3.0", false), release("v0.2.0", false)], "0.1.0", false);
        let offers = offers(&newer, "0.1.0");
        assert_eq!(offers[0].compare, format!("{REPO_URL}/compare/v0.2.0...v0.3.0"));
        assert_eq!(
            (offers[1].since.as_str(), offers[1].compare.as_str()),
            ("0.1.0", &*format!("{REPO_URL}/compare/v0.1.0...v0.2.0"))
        );
    }

    #[test]
    fn github_times_read_as_unix_seconds() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2024-02-29T12:30:15Z"), Some(1_709_209_815));
        assert_eq!(parse_time("yesterday"), None);
    }

    #[test]
    fn release_notes_read_as_bullets_and_paragraphs_with_their_bold_lead() {
        let body = "## What's new\n\n![shot](https://example.com/a.png)\n\n- **Faster search.** Jump to old\n  matches without loading history.\n* Plain bullet with `code` and a [link](https://example.com).\n\n**Plus 12 more fixes.**\n\n```\nnot shown\n```\n---\nA short paragraph.";
        assert_eq!(
            notes(body),
            [
                Note {
                    bullet: true,
                    bold: "Faster search.".into(),
                    text: "Jump to old matches without loading history.".into()
                },
                Note { bullet: true, bold: String::new(), text: "Plain bullet with code and a link.".into() },
                Note { bullet: false, bold: "Plus 12 more fixes.".into(), text: String::new() },
                Note { bullet: false, bold: String::new(), text: "A short paragraph.".into() },
            ]
        );
    }

    fn zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zipped = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, text) in files {
            zipped.start_file(*name, options).unwrap();
            zipped.write_all(text.as_bytes()).unwrap();
        }
        zipped.finish().unwrap().into_inner()
    }

    #[test]
    #[cfg(windows)]
    fn an_update_swaps_only_hangars_files_and_cleans_up_what_it_moved_aside() {
        let app = tempfile::tempdir().unwrap();
        fs::write(app.path().join("Hangar.exe"), "old").unwrap();
        fs::write(app.path().join("HangarMCP.exe"), "old mcp").unwrap();
        fs::write(app.path().join("notes.txt"), "mine").unwrap();
        let data =
            zip(&[("Hangar.exe", "new"), ("HangarMCP.exe", "new mcp"), ("../escape.exe", "x"), ("other.dll", "x")]);
        let staged = app.path().join(".update");
        fs::create_dir(&staged).unwrap();
        unpack(&data, &staged).unwrap();
        swap(&staged, app.path()).unwrap();
        assert_eq!(fs::read_to_string(app.path().join("Hangar.exe")).unwrap(), "new");
        assert_eq!(fs::read_to_string(app.path().join("HangarMCP.exe")).unwrap(), "new mcp");
        assert_eq!(fs::read_to_string(app.path().join("notes.txt")).unwrap(), "mine");
        assert!(!app.path().join("other.dll").exists() && !app.path().parent().unwrap().join("escape.exe").exists());
        let aside = app.path().join(format!("Hangar.exe.{}.old", std::process::id()));
        assert!(!aside.exists(), "a file nothing runs is deleted at once");
        assert!(unpack(&zip(&[("README.md", "")]), &staged).is_err(), "a zip without Hangar is refused");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn an_update_replaces_the_whole_bundle_with_only_the_zips_app() {
        let folder = tempfile::tempdir().unwrap();
        let bundle = folder.path().join("Hangar.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::write(bundle.join("Contents/MacOS/Hangar"), "old").unwrap();
        fs::write(bundle.join("Contents/MacOS/stale"), "old").unwrap();
        let data = zip(&[
            ("Hangar.app/Contents/MacOS/Hangar", "new"),
            ("Hangar.app/Contents/Info.plist", "plist"),
            ("__MACOSX/Hangar.app/._Info.plist", "x"),
            ("other.txt", "x"),
        ]);
        let staged = folder.path().join(".update");
        fs::create_dir(&staged).unwrap();
        unpack_bundle(&data, &staged).unwrap();
        replace_bundle(&staged, &bundle).unwrap();
        assert_eq!(fs::read_to_string(bundle.join("Contents/MacOS/Hangar")).unwrap(), "new");
        assert!(bundle.join("Contents/Info.plist").is_file());
        assert!(!bundle.join("Contents/MacOS/stale").exists(), "nothing of the old bundle stays");
        let mut left: Vec<_> = fs::read_dir(folder.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["Hangar.app"], "the old bundle is deleted");
        assert!(unpack_bundle(&zip(&[("README.md", "")]), &staged).is_err(), "a zip without Hangar is refused");
        assert_eq!(bundle_of(&bundle.join("Contents/MacOS")).unwrap(), bundle);
        assert!(bundle_of(folder.path()).is_err());
    }

    #[test]
    fn only_exes_an_update_moved_aside_are_removed_at_start() {
        let app = tempfile::tempdir().unwrap();
        for name in ["HangarMCP.exe.4242.old", "notes.old", "save.2024.old", "Hangar.exe"] {
            fs::write(app.path().join(name), "").unwrap();
        }
        remove_replaced(app.path());
        let mut left: Vec<_> = fs::read_dir(app.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["Hangar.exe", "notes.old", "save.2024.old"]);
    }
}

//! Saving the model in Hangar's data folder (`data_dir`). Only the host saves; the window sends it
//! commands.
//!
//! - `account.json`: keys (metadata only, never secrets) and each workspace's name, experiences,
//!   folder, rules, places and Studio tools. Replaced whole on every save that changes it, so a
//!   crash never leaves half of it.
//! - `sessions/<agent id>.jsonl`: one file per agent, the activity history and audit log. The first
//!   line is the agent (with its workspace's id), then one event per line. New events are appended
//!   (`append_event`); any other change to the agent rewrites its file (`save_agent`).
//! - Skills are not here: they live in each game's repo (`skills.rs`).
//!
//! Every model change saves right away: call `save` after changing keys or workspaces, `save_agent`
//! after changing an agent, `append_event` after pushing an event. The running host calls them on
//! its `Saver`, which writes on a thread of its own.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::{Account, Agent, AgentId, CHANGED_NAMES, Event, EventKind, WorkspaceId, demo, skills};

/// How many agent files are read at once. More gain nothing (see `spread` in hangar-sync).
const READERS: usize = 8;

/// A data folder holding a saved account.
pub struct Store {
    dir: PathBuf,
    /// account.json as `save` last wrote it, so a save that changes nothing in it writes nothing.
    saved: Mutex<Vec<u8>>,
}

/// An agent file's first line.
#[derive(Serialize)]
struct Header<'a> {
    workspace: WorkspaceId,
    #[serde(flatten)]
    agent: &'a Agent,
}

#[derive(Deserialize)]
struct SavedHeader {
    workspace: WorkspaceId,
    #[serde(flatten)]
    agent: Agent,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir, saved: Mutex::default() }
    }

    fn account_path(&self) -> PathBuf {
        self.dir.join("account.json")
    }

    fn sessions(&self) -> PathBuf {
        self.dir.join("sessions")
    }

    fn session(&self, agent: AgentId) -> PathBuf {
        self.sessions().join(format!("{}.jsonl", agent.0))
    }

    /// Where the demo games' folders go, so their skills are real files.
    fn demo_dir(&self) -> PathBuf {
        self.dir.join("demo")
    }

    /// Removes what saves of account.json and settings.json a crash cut short left (`write_atomic`'s
    /// temp files) at least `older_than` ago. For the host's start, before anything saves; the age
    /// spares a save in progress, such as a window left from the host before.
    pub fn remove_stale_temps(&self, older_than: Duration) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let old = || {
                entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|at| at.elapsed().unwrap_or_default() >= older_than)
            };
            if name.ends_with(".tmp")
                && ["account.json.", "settings.json."].iter().any(|file| name.starts_with(file))
                && old()
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// The saved account with its agents and skills, or None when nothing is saved yet.
    pub fn load(&self) -> io::Result<Option<Account>> {
        self.load_noting(|_| {})
    }

    /// `load`, passing `unreadable` each agent file it leaves out because it cannot read it, for
    /// the host's log.
    pub fn load_noting(&self, mut unreadable: impl FnMut(&Path)) -> io::Result<Option<Account>> {
        let bytes = match fs::read(self.account_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut account: Account = serde_json::from_slice(without_bom(&bytes))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        account.migrate();
        account.reload_skills();
        // An agent whose workspace is gone, or whose header is unreadable, is left out. Tasks the
        // user queued before agents named their own work never ran: their files go (one that
        // cannot be removed now is left out the same way, never a reason not to load).
        for (path, saved) in self.read_sessions() {
            match saved {
                Some(Saved::Agent(workspace, agent)) => {
                    if let Some(workspace) = account.workspaces.iter_mut().find(|w| w.id == workspace) {
                        workspace.agents.push(*agent);
                    }
                }
                Some(Saved::Queued) => {
                    let _ = fs::remove_file(&path);
                }
                None => unreadable(&path),
            }
        }
        for workspace in &mut account.workspaces {
            workspace.agents.sort_by_key(|agent| agent.id);
        }
        Ok(Some(account))
    }

    /// Every agent file and what it holds, None for one that cannot be read. Several are read at
    /// once: a virus scanner looks into each file first, which after Windows starts takes 20 ms.
    fn read_sessions(&self) -> Vec<(PathBuf, Option<Saved>)> {
        // Listed whole first, as some are written back below.
        let files = fs::read_dir(self.sessions()).into_iter().flatten().flatten().map(|entry| entry.path());
        let files: Vec<PathBuf> = files.filter(|path| path.extension().is_some_and(|ext| ext == "jsonl")).collect();
        let threads = files.len().min(READERS);
        let (files, sessions) = (Mutex::new(files.into_iter()), Mutex::new(Vec::new()));
        let read = || loop {
            let Some(path) = files.lock().unwrap_or_else(PoisonError::into_inner).next() else { return };
            let saved = read_session(&path).map(|(saved, long)| {
                // Written back once, so the next start does not read all of it again. A file that
                // cannot be written now stays as it was and is cut again then.
                if let (Saved::Agent(workspace, agent), true) = (&saved, long) {
                    let _ = self.save_agent(*workspace, agent);
                }
                saved
            });
            sessions.lock().unwrap_or_else(PoisonError::into_inner).push((path, saved));
        };
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(read);
            }
        });
        sessions.into_inner().unwrap_or_else(PoisonError::into_inner)
    }

    /// The saved account; on the first launch an empty one, saved, or with `HANGAR_DEMO` set the
    /// demo. An unreadable account.json is moved aside first, never overwritten: the second value
    /// is where it went and why, for the host to log and show.
    pub fn load_or_new(&self, now: SystemTime) -> io::Result<(Account, Option<SetAside>)> {
        match self.load() {
            Ok(Some(account)) => Ok((account, None)),
            Ok(None) => Ok((self.first(now)?, None)),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let path = set_aside(&self.account_path(), now)?;
                Ok((self.first(now)?, Some(SetAside { path, error: error.to_string() })))
            }
            Err(error) => Err(error),
        }
    }

    fn first(&self, now: SystemTime) -> io::Result<Account> {
        if std::env::var_os("HANGAR_DEMO").is_some() {
            return self.seed(now);
        }
        let account = Account::default();
        self.save(&account)?;
        Ok(account)
    }

    /// Writes the demo account: account.json, its agents, its games' skill files and place projects.
    pub fn seed(&self, now: SystemTime) -> io::Result<Account> {
        let demo_dir = self.demo_dir();
        remove_dir(&demo_dir)?;
        let mut account = demo::account(now, &demo_dir);
        demo::write_projects(&account, &demo_dir)?;
        for workspace in &mut account.workspaces {
            let Some(folder) = workspace.folder.clone() else { continue };
            for skill in &mut workspace.skills {
                skills::save(Some(&folder), skill)?;
            }
            for agent in &workspace.agents {
                self.save_agent(workspace.id, agent)?;
            }
        }
        self.save(&account)?;
        Ok(account)
    }

    /// Writes account.json, unless it already holds `account` as this store last wrote it (agents
    /// are not in it, so their changes leave it as it is).
    pub fn save(&self, account: &Account) -> io::Result<()> {
        self.write_account(serde_json::to_vec_pretty(account)?)
    }

    /// `save` of an account already encoded.
    pub(crate) fn write_account(&self, bytes: Vec<u8>) -> io::Result<()> {
        let mut saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        if *saved == bytes {
            return Ok(());
        }
        write_atomic(&self.account_path(), &bytes)?;
        *saved = bytes;
        Ok(())
    }

    /// Rewrites an agent's file: its header, then all its events.
    pub fn save_agent(&self, workspace: WorkspaceId, agent: &Agent) -> io::Result<()> {
        self.write_agent(agent.id, &encode_agent(workspace, agent)?)
    }

    pub(crate) fn write_agent(&self, agent: AgentId, file: &[u8]) -> io::Result<()> {
        write_atomic(&self.session(agent), file)
    }

    /// Appends one event to an agent's file, which `save_agent` wrote first.
    pub fn append_event(&self, agent: AgentId, event: &Event) -> io::Result<()> {
        self.append(agent, &encode_event(event)?)
    }

    /// Appends whole lines to an agent's file. A last line a crash cut short is ended first, so it
    /// does not swallow the first of them.
    pub(crate) fn append(&self, agent: AgentId, lines: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().read(true).append(true).open(self.session(agent))?;
        let mut last = *b"\n";
        if file.seek(SeekFrom::End(-1)).is_ok() {
            file.read_exact(&mut last)?;
        }
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
        }
        file.write_all(lines)
    }

    /// Deletes an agent's file.
    pub fn remove_agent(&self, agent: AgentId) -> io::Result<()> {
        match fs::remove_file(self.session(agent)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// An agent's whole file: its header, then its events.
pub(crate) fn encode_agent(workspace: WorkspaceId, agent: &Agent) -> serde_json::Result<Vec<u8>> {
    let mut file = serde_json::to_vec(&Header { workspace, agent })?;
    file.push(b'\n');
    for event in agent.events.iter() {
        serde_json::to_writer(&mut file, event)?;
        file.push(b'\n');
    }
    Ok(file)
}

/// One event's line in its agent's file.
pub(crate) fn encode_event(event: &Event) -> serde_json::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    Ok(line)
}

/// What an agent file holds.
enum Saved {
    Agent(WorkspaceId, Box<Agent>),
    /// A task the user queued that no agent took, from before agents named their own work.
    Queued,
}

/// An agent file: the header, then events; and whether it holds events longer than are kept now (see
/// `shorten`). A line that does not parse (a write cut short, or an event kind no longer kept, such
/// as the old `queued`) is skipped.
fn read_session(path: &Path) -> Option<(Saved, bool)> {
    // A crash can split a UTF-8 character. Skip that record, not all later events. A real I/O
    // error, however, must not load a partial history which the next save would write back.
    let mut lines = BufReader::new(fs::File::open(path).ok()?).split(b'\n');
    let header: serde_json::Value = serde_json::from_slice(&lines.next()?.ok()?).ok()?;
    if header["phase"] == "queued" {
        return Some((Saved::Queued, false));
    }
    let SavedHeader { workspace, mut agent } = serde_json::from_value(header).ok()?;
    let mut long = false;
    for line in lines {
        if let Ok(mut event) = serde_json::from_slice(&line.ok()?) {
            long |= shorten(&mut event);
            agent.events.push(event);
        }
    }
    Some((Saved::Agent(workspace, Box::new(agent)), long))
}

/// Cuts an event saved before `CHANGED_NAMES` to that many file names, and says whether it did.
fn shorten(event: &mut Event) -> bool {
    let EventKind::Changed { files, more, .. } = &mut event.kind else { return false };
    let extra = files.len().saturating_sub(CHANGED_NAMES);
    files.truncate(CHANGED_NAMES);
    files.shrink_to_fit();
    *more += extra;
    extra > 0
}

/// A data file that could not be read, moved aside instead of being overwritten.
#[derive(Debug)]
pub struct SetAside {
    /// Where it is now.
    pub path: PathBuf,
    /// Why it could not be read.
    pub error: String,
}

/// Renames `name.json` to `name.<unix secs>.bad.json` beside it, so a later bad file never
/// replaces an earlier one. Answers the new path.
pub(crate) fn set_aside(path: &Path, now: SystemTime) -> io::Result<PathBuf> {
    let secs = now.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut bad = path.with_file_name(format!("{stem}.{secs}.bad.json"));
    // Two in the same second: add a count.
    let mut count = 1;
    while bad.exists() {
        count += 1;
        bad = path.with_file_name(format!("{stem}.{secs}-{count}.bad.json"));
    }
    fs::rename(path, &bad)?;
    Ok(bad)
}

/// Replaces `path` with `bytes` whole, so a crash or power loss never leaves half a file: written
/// to a temp file of its own beside it, flushed to disk, then renamed over it. Windows refuses a
/// rename for a moment while something (an antivirus scan, a reader) has the file open, so that is
/// tried again for up to a second, but never onto a read-only file or a folder, which stay
/// refused. Concurrent writers each finish whole; the last rename wins, so callers whose snapshots
/// must land in order serialize their writes.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let temp = PathBuf::from(temp);
    let written = File::create(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    let renamed = written.and_then(|()| {
        let mut tries = 0;
        loop {
            match fs::rename(&temp, path) {
                Err(error) if tries < 8 && busy(&error, path) => tries += 1,
                done => return done,
            }
            std::thread::sleep(std::time::Duration::from_millis(25 * tries));
        }
    });
    if renamed.is_err() {
        let _ = fs::remove_file(&temp);
    }
    renamed
}

/// Whether a failed rename onto `path` is Windows holding the file for a moment: a sharing
/// violation (32), or access denied (5), which a file pending delete also answers. A read-only file
/// or a folder at `path` answers access denied for good.
fn busy(error: &io::Error, path: &Path) -> bool {
    cfg!(windows)
        && match error.raw_os_error() {
            Some(32) => true,
            Some(5) => !fs::metadata(path).is_ok_and(|meta| meta.is_dir() || meta.permissions().readonly()),
            _ => false,
        }
}

/// `bytes` without the UTF-8 BOM some editors put before JSON.
pub(crate) fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{Action, Ask, Decision, Env, Outcome, Rule, Status};

    #[test]
    fn the_account_round_trips() {
        let data = tempfile::tempdir().unwrap();
        let store = Store::new(data.path().into());
        assert!(store.load_or_new(SystemTime::now()).unwrap().0.workspaces.is_empty(), "a new install has no games");

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = store.seed(now).unwrap();
        let game = &mut account.workspaces[1];
        game.rules.set(Env::Test, Action::Publish, Some(Rule::Deny));
        game.places[0].sync.state = crate::SyncState::Serving;
        game.places[0].mode = crate::SyncMode::Custom { command: "tool serve {project}".into() };
        store.save(&account).unwrap();
        let names = fs::read_dir(data.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
        assert!(names.filter(|name| name.ends_with(".tmp")).count() == 0, "a save leaves no temp file");

        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.keys.len(), account.keys.len());
        assert_eq!(loaded.keys[0].experience_names, account.keys[0].experience_names);
        assert_eq!(loaded.keys[0].universes, account.keys[0].universes);
        assert_eq!(loaded.keys[0].expires, account.keys[0].expires);
        let game = &loaded.workspaces[1];
        assert_eq!(game.rules.get(Env::Test, Action::Publish), Some(Rule::Deny));
        assert_eq!(game.rules.get(Env::Live, Action::Publish), None, "untouched rules follow the default");
        assert_eq!(game.places[0].sync.state, crate::SyncState::Off, "sync is the engine's to report, never saved");
        assert_eq!(game.places[0].mode, account.workspaces[1].places[0].mode);
        assert_eq!(game.folder, account.workspaces[1].folder);
        assert_eq!(game.skills, account.workspaces[1].skills, "the demo's skills are files in its folder");
        let mut places = loaded.workspaces.iter().flat_map(|w| &w.places);
        assert!(places.clone().all(|p| p.folder.join("default.project.json").is_file()), "demo places are projects");
        assert!(places.all(|p| p.folder.starts_with(data.path())), "inside the data folder");

        // A BOM, as some editors save, still loads; an agent file that cannot be read is noted.
        let mut bom = b"\xEF\xBB\xBF".to_vec();
        bom.extend(fs::read(store.account_path()).unwrap());
        fs::write(store.account_path(), bom).unwrap();
        fs::write(store.session(AgentId(999)), "not an agent").unwrap();
        let mut unreadable = Vec::new();
        let loaded = store.load_noting(|path| unreadable.push(path.to_path_buf())).unwrap().unwrap();
        assert_eq!(loaded.workspaces.len(), account.workspaces.len());
        assert_eq!(unreadable, [store.session(AgentId(999))]);

        // What saves a crash cut short left goes at the next start; other temp files stay.
        for name in ["account.json.42-0.tmp", "settings.json.42-1.tmp", "control-x.tmp"] {
            fs::write(data.path().join(name), "").unwrap();
        }
        store.remove_stale_temps(Duration::ZERO);
        let names = fs::read_dir(data.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
        assert_eq!(names.filter(|name| name.ends_with(".tmp")).collect::<Vec<_>>(), ["control-x.tmp"]);
    }

    /// Retried, a read-only file would hold every save for a second.
    #[cfg(windows)]
    #[test]
    fn a_read_only_file_refuses_a_save_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        fs::write(&path, "{}").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let started = std::time::Instant::now();
        assert!(write_atomic(&path, b"{\"keys\": []}").is_err());
        // Well under the second retries take, with room for a slow disk.
        assert!(started.elapsed() < Duration::from_millis(700), "{:?}", started.elapsed());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "the temp file goes");
    }

    #[test]
    fn agent_files_append_and_reload() {
        let data = tempfile::tempdir().unwrap();
        let store = Store::new(data.path().into());
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = store.seed(now).unwrap();
        let keys = account.keys.clone();
        let game = &mut account.workspaces[0];
        let (id, events) = (game.agents[0].id, game.agents[0].events.len());

        // An approval is appended; deciding it rewrites the file.
        let scopes = Action::Publish.scopes();
        let ask = Ask { action: Action::Publish, scopes, env: Env::Live, target: "Arena".into(), detail: None };
        let Outcome::Asked(event) = game.request(0, &keys, &account.rules, ask, now) else { panic!() };
        store.append_event(id, &game.agents[0].events[event]).unwrap();
        let mut reloaded = store.load().unwrap().unwrap();
        let agent = &mut reloaded.workspaces[0].agents[0];
        assert_eq!((agent.id, agent.events.len(), agent.status()), (id, events + 1, Status::Waiting));

        agent.decide(event, Decision::AllowForSession);
        agent.title = "Renamed".into();
        store.save_agent(reloaded.workspaces[0].id, &reloaded.workspaces[0].agents[0]).unwrap();
        // A torn last line, as a crash mid-append leaves, is skipped, and the next event still lands.
        OpenOptions::new().append(true).open(store.session(id)).unwrap().write_all(b"{\"text\":\"\xe2\x82").unwrap();
        store.append_event(id, &Event { at: now, kind: EventKind::Ended }).unwrap();
        let again = store.load().unwrap().unwrap();
        let agent = &again.workspaces[0].agents[0];
        assert_eq!(agent.title, "Renamed");
        assert_eq!(agent.session_allows, vec![(Action::Publish, Env::Live)]);
        let EventKind::Approval(approval) = &agent.events[event].kind else { panic!() };
        assert_eq!(approval.target, "Arena");
        assert_eq!(approval.state, crate::ApprovalState::AllowedForSession);
        assert!(matches!(agent.events.last().unwrap().kind, EventKind::Ended));
        let order: Vec<AgentId> = account.workspaces[0].agents.iter().map(|a| a.id).collect();
        assert_eq!(again.workspaces[0].agents.iter().map(|a| a.id).collect::<Vec<_>>(), order);

        store.remove_agent(id).unwrap();
        assert_eq!(store.load().unwrap().unwrap().workspaces[0].agents.len(), order.len() - 1);
    }

    #[test]
    fn a_long_list_of_changed_files_is_cut_once_and_keeps_its_count() {
        let data = tempfile::tempdir().unwrap();
        let store = Store::new(data.path().into());
        let mut account = store.seed(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)).unwrap();
        let (workspace, agent) = (account.workspaces[0].id, &mut account.workspaces[0].agents[0]);
        let files: Vec<String> = (0..11_750).map(|i| format!("assets/file{i}.png")).collect();
        let at = SystemTime::UNIX_EPOCH;
        agent.events.push(Event { at, kind: EventKind::Changed { files, more: 0, added: 3, removed: 1 } });
        store.save_agent(workspace, agent).unwrap();
        let (id, long) = (agent.id, fs::metadata(store.session(agent.id)).unwrap().len());
        for _ in 0..2 {
            let loaded = store.load().unwrap().unwrap();
            let agent = loaded.workspaces[0].agents.iter().find(|a| a.id == id).unwrap();
            let EventKind::Changed { files, more, added: 3, removed: 1 } = &agent.events.last().unwrap().kind else {
                panic!()
            };
            assert_eq!((files.len(), *more, files[0].as_str()), (CHANGED_NAMES, 11_550, "assets/file0.png"));
            assert!(fs::metadata(store.session(id)).unwrap().len() < long / 20, "written back shorter");
        }
    }

    #[test]
    fn agents_saved_with_queued_tasks_still_load() {
        let data = tempfile::tempdir().unwrap();
        let store = Store::new(data.path().into());
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let account = store.seed(now).unwrap();
        let (workspace, before) = (account.workspaces[0].id.0, account.workspaces[0].agents.len());
        // As older versions wrote them: a task nobody claimed, one an agent claimed and finished,
        // and one the user ended.
        let header = |id: u64, phase: &str| {
            format!(
                r#"{{"workspace":{workspace},"id":{id},"client":"codex 1.0","title":"Fix the door","goal":"It opens","place":"Lobby","lane":1,"studio":"closed","skills":[],"phase":"{phase}"}}"#
            )
        };
        let event =
            |secs: u64, rest: &str| format!(r#"{{"at":{{"secs_since_epoch":{secs},"nanos_since_epoch":0}},{rest}}}"#);
        let (queued, started) =
            (event(1_800_000_000, r#""type":"queued""#), event(1_800_000_060, r#""type":"started""#));
        let done = event(1_800_000_120, r#""type":"finished","finish":"done","summary":"Fixed""#);
        let ended = event(1_800_000_120, r#""type":"ended""#);
        let files = [
            (90, [header(90, "queued"), queued.clone()].join("\n")),
            (91, [header(91, "done"), queued, started.clone(), done].join("\n")),
            (92, [header(92, "ended"), started, ended].join("\n")),
        ];
        for (id, text) in &files {
            fs::write(store.session(AgentId(*id)), text).unwrap();
        }
        let loaded = store.load().unwrap().unwrap();
        let agents = &loaded.workspaces[0].agents;
        assert_eq!(agents.len(), before + 2, "the queued task is dropped");
        assert!(!store.session(AgentId(90)).exists(), "and its file goes");
        let done = agents.iter().find(|a| a.id == AgentId(91)).unwrap();
        assert_eq!(done.status(), Status::Done);
        assert!(matches!(done.events[0].kind, EventKind::Started), "the old queued event is skipped");
        assert!(matches!(&done.events[1].kind, EventKind::Finished { summary: Some(s), .. } if s == "Fixed"));
        assert_eq!(agents.iter().find(|a| a.id == AgentId(92)).unwrap().status(), Status::Ended);
    }
}

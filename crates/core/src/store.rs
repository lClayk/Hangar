//! Saving the model in Hangar's data folder (`data_dir`). Only the host saves; the window sends it
//! commands.
//!
//! - `account.json`: keys (metadata only, never secrets) and each workspace's name, experiences,
//!   folder, rules, places and Studio tools. Replaced whole on every save, so a crash never leaves
//!   half of it.
//! - `sessions/<agent id>.jsonl`: one file per agent, the activity history and audit log. The first
//!   line is the agent (with its workspace's id), then one event per line. New events are appended
//!   (`append_event`); any other change to the agent rewrites its file (`save_agent`).
//! - Skills are not here: they live in each game's repo (`skills.rs`).
//!
//! Every model change saves right away: call `save` after changing keys or workspaces, `save_agent`
//! after changing an agent, `append_event` after pushing an event. Each is a few small writes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{Account, Agent, AgentId, Event, Workspace, WorkspaceId, demo, skills};

/// A data folder holding a saved account.
pub struct Store {
    dir: PathBuf,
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
        Store { dir }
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

    /// Whether an account was saved here: false on a brand-new data folder, before its first launch.
    pub fn has_account(&self) -> bool {
        self.account_path().exists()
    }

    /// The saved account with its agents and skills, or None when nothing is saved yet.
    pub fn load(&self) -> io::Result<Option<Account>> {
        let bytes = match fs::read(self.account_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut account: Account =
            serde_json::from_slice(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        account.migrate();
        for workspace in &mut account.workspaces {
            workspace.reload_skills();
        }
        // An agent whose workspace is gone, or whose header is unreadable, is left out. Tasks the
        // user queued before agents named their own work never ran: their files go.
        for entry in fs::read_dir(self.sessions()).into_iter().flatten().flatten() {
            match read_session(&entry.path()) {
                Some(Saved::Agent(workspace, agent)) => {
                    if let Some(workspace) = account.workspaces.iter_mut().find(|w| w.id == workspace) {
                        workspace.agents.push(*agent);
                    }
                }
                Some(Saved::Queued) => fs::remove_file(entry.path())?,
                None => {}
            }
        }
        for workspace in &mut account.workspaces {
            workspace.agents.sort_by_key(|agent| agent.id);
        }
        Ok(Some(account))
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

    /// Writes account.json.
    pub fn save(&self, account: &Account) -> io::Result<()> {
        write_atomic(&self.account_path(), &serde_json::to_vec_pretty(account)?)
    }

    /// Rewrites an agent's file: its header, then all its events.
    pub fn save_agent(&self, workspace: WorkspaceId, agent: &Agent) -> io::Result<()> {
        let mut text = serde_json::to_string(&Header { workspace, agent })?;
        text.push('\n');
        for event in &agent.events {
            text.push_str(&serde_json::to_string(event)?);
            text.push('\n');
        }
        write_atomic(&self.session(agent.id), text.as_bytes())
    }

    /// Appends one event to an agent's file, which `save_agent` wrote first. A last line a crash
    /// cut short is ended first, so it does not swallow this one.
    pub fn append_event(&self, agent: AgentId, event: &Event) -> io::Result<()> {
        let mut file = OpenOptions::new().read(true).append(true).open(self.session(agent))?;
        let mut line = Vec::new();
        let mut last = *b"\n";
        if file.seek(SeekFrom::End(-1)).is_ok() {
            file.read_exact(&mut last)?;
        }
        if last[0] != b'\n' {
            line.push(b'\n');
        }
        serde_json::to_writer(&mut line, event)?;
        line.push(b'\n');
        file.write_all(&line)
    }

    /// Deletes an agent's file.
    pub fn remove_agent(&self, agent: AgentId) -> io::Result<()> {
        match fs::remove_file(self.session(agent)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Deletes the files of a workspace's agents, before it leaves the account.
    pub fn remove_workspace(&self, workspace: &Workspace) -> io::Result<()> {
        workspace.agents.iter().try_for_each(|agent| self.remove_agent(agent.id))
    }
}

/// What an agent file holds.
enum Saved {
    Agent(WorkspaceId, Box<Agent>),
    /// A task the user queued that no agent took, from before agents named their own work.
    Queued,
}

/// An agent file: the header, then events. A line that does not parse (a write cut short, or an
/// event kind no longer kept, such as the old `queued`) is skipped.
fn read_session(path: &Path) -> Option<Saved> {
    if path.extension()? != "jsonl" {
        return None;
    }
    let mut lines = BufReader::new(fs::File::open(path).ok()?).lines().map_while(Result::ok);
    let header: serde_json::Value = serde_json::from_str(&lines.next()?).ok()?;
    if header["phase"] == "queued" {
        return Some(Saved::Queued);
    }
    let SavedHeader { workspace, mut agent } = serde_json::from_value(header).ok()?;
    agent.events = lines.filter_map(|line| serde_json::from_str(&line).ok()).collect();
    Some(Saved::Agent(workspace, Box::new(agent)))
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
/// tried again for up to a second. Concurrent writers each finish whole; the last rename wins, so
/// callers whose snapshots must land in order serialize their writes.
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
                Err(error) if tries < 8 && busy(&error) => tries += 1,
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

/// Whether a failed rename is Windows holding the file for a moment: access denied (5) or a
/// sharing violation (32).
fn busy(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32))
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
    use crate::{Action, Ask, Decision, Env, EventKind, Outcome, Rule, Status};

    #[test]
    fn the_account_round_trips() {
        let data = tempfile::tempdir().unwrap();
        let store = Store::new(data.path().into());
        assert!(store.load_or_new(SystemTime::now()).unwrap().0.workspaces.is_empty(), "a new install has no games");

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut account = store.seed(now).unwrap();
        let game = &mut account.workspaces[1];
        game.rules.set(Env::Test, Action::Publish, Rule::Deny);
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
        assert_eq!(game.rules.get(Env::Test, Action::Publish), Rule::Deny);
        assert_eq!(game.rules.get(Env::Live, Action::Publish), Rule::Ask, "untouched rules keep their default");
        assert_eq!(game.places[0].sync.state, crate::SyncState::Off, "sync is the engine's to report, never saved");
        assert_eq!(game.places[0].mode, account.workspaces[1].places[0].mode);
        assert_eq!(game.folder, account.workspaces[1].folder);
        assert_eq!(game.skills, account.workspaces[1].skills, "the demo's skills are files in its folder");
        let mut places = loaded.workspaces.iter().flat_map(|w| &w.places);
        assert!(places.clone().all(|p| p.folder.join("default.project.json").is_file()), "demo places are projects");
        assert!(places.all(|p| p.folder.starts_with(data.path())), "inside the data folder");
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
        let Outcome::Asked(event) = game.request(0, &keys, ask, now) else { panic!() };
        store.append_event(id, &game.agents[0].events[event]).unwrap();
        let mut reloaded = store.load().unwrap().unwrap();
        let agent = &mut reloaded.workspaces[0].agents[0];
        assert_eq!((agent.id, agent.events.len(), agent.status()), (id, events + 1, Status::Waiting));

        agent.decide(event, Decision::AllowForSession);
        agent.title = "Renamed".into();
        store.save_agent(reloaded.workspaces[0].id, &reloaded.workspaces[0].agents[0]).unwrap();
        // A torn last line, as a crash mid-append leaves, is skipped, and the next event still lands.
        OpenOptions::new().append(true).open(store.session(id)).unwrap().write_all(b"{\"at\":").unwrap();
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

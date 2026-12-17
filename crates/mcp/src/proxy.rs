//! Another Studio MCP server whose tools a session lists in place of Hangar's own Studio tools
//! (Settings > Agents > Studio tools, `Registered::studio_tools`). HangarMCP starts it once, in the
//! background as the session registers, in the session's folder, speaks MCP to it over its stdio
//! and ends it as HangarMCP exits; nothing of it runs for a session that keeps Hangar's tools.
//! Hangar's own tools for tasks, places, lanes, sync, Open Cloud and skills stay. Until it has
//! started, and if it cannot, the session lists Hangar's own Studio tools; once it starts after
//! the client listed them, the client hears that the list changed (`take_ready`). Each call to one
//! of its tools first waits until Studio has the session's file edits, as Hangar's own tools do,
//! and shows in the window's Activity.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use hangar_control::{StudioServer, SyncCall, UsedTool};
use serde_json::{Value, json};

use crate::session::Session;
use crate::tools;

/// How long the server may take to start: npx may first download it.
const START: Duration = Duration::from_secs(180);
/// How long one of its tools may run; the agent's own client usually gives up sooner.
const CALL: Duration = Duration::from_secs(900);
/// How long it may take to exit once its input closes, before it is killed.
const STOP: Duration = Duration::from_secs(3);

/// Hangar's own Studio tools, which the other server's tools replace.
pub const REPLACED: [&str; 14] = [
    "run_luau",
    "tree",
    "search",
    "inspect",
    "instance",
    "script",
    "selection",
    "render",
    "playtest",
    "input",
    "profile",
    "breakpoint",
    "asset",
    "studio_output",
];

/// The other server, started on first need: its tools, or why it could not start.
pub struct Proxy {
    name: String,
    /// Its input, until `stop` closes it.
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    waiting: Arc<Mutex<HashMap<u64, Sender<Value>>>>,
    next: AtomicU64,
    child: Mutex<Child>,
    /// Its tools as it lists them.
    pub tools: Vec<Value>,
}

/// This process's other server, set once it started or failed to (one session per HangarMCP).
static PROXY: OnceLock<Result<Proxy, String>> = OnceLock::new();
static STARTED: Once = Once::new();
/// Set while the client's last tool list lacked the other server's tools, as it was still starting.
static UNLISTED: AtomicBool = AtomicBool::new(false);
/// Set once an agent heard why the other server could not start.
static TOLD: AtomicBool = AtomicBool::new(false);

/// Starts the session's other server in the background, once; nothing when it keeps Hangar's tools.
pub fn start(session: &Session) {
    let Some(server) = session.studio_server() else { return };
    let folder = session.folder();
    STARTED.call_once(|| {
        let started = move || {
            let _ = PROXY.set(Proxy::start(&server, &folder));
        };
        if std::thread::Builder::new().name("studio-tools-start".into()).spawn(started).is_err() {
            let _ = PROXY.set(Err("Hangar could not start a thread for it".into()));
        }
    });
}

/// The session's other server once it started, waiting up to `wait` for that: None when the
/// session keeps Hangar's tools or it is still starting, Err with why it could not start.
pub fn of(session: &Session, wait: Duration) -> Option<Result<&'static Proxy, String>> {
    session.studio_server()?;
    start(session);
    let deadline = Instant::now() + wait;
    loop {
        if let Some(started) = PROXY.get() {
            return Some(started.as_ref().map_err(Clone::clone));
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The tools the session lists, as `tools/list` answers: Hangar's own (`own`), with its Studio
/// tools swapped for the other server's once that started. `wait` bounds how long it may still take.
pub fn tools(session: &Session, own: Vec<Value>, wait: Duration) -> Vec<Value> {
    match of(session, wait) {
        Some(Ok(proxy)) => listed(own, &proxy.tools),
        Some(Err(_)) => own,
        None => {
            UNLISTED.store(session.studio_server().is_some(), Ordering::Relaxed);
            own
        }
    }
}

/// Whether the client should hear that the tool list changed: once, when the other server started
/// after the client listed the tools without it.
pub fn take_ready() -> bool {
    matches!(PROXY.get(), Some(Ok(_))) && UNLISTED.swap(false, Ordering::Relaxed)
}

/// Why the other server could not start, once: the next reply tells the agent that it has
/// Hangar's own Studio tools instead.
pub fn take_failure() -> Option<String> {
    match PROXY.get() {
        Some(Err(why)) if !TOLD.swap(true, Ordering::Relaxed) => {
            Some(format!("{}. You have Hangar's own Studio tools instead.", why.trim_end_matches('.')))
        }
        _ => None,
    }
}

/// The tools a session lists: Hangar's own (`own`), with those `REPLACED` swapped for the other
/// server's, which never take the name of a tool Hangar keeps.
pub fn listed(own: Vec<Value>, theirs: &[Value]) -> Vec<Value> {
    let kept: Vec<Value> = own.into_iter().filter(|spec| !REPLACED.iter().any(|name| spec["name"] == *name)).collect();
    let taken = |spec: &Value| kept.iter().any(|own| own["name"] == spec["name"]);
    let added: Vec<Value> = theirs.iter().filter(|spec| spec["name"].is_string() && !taken(spec)).cloned().collect();
    kept.into_iter().chain(added).collect()
}

impl Proxy {
    /// Start `server` in `folder` and learn its tools.
    fn start(server: &StudioServer, folder: &Path) -> Result<Proxy, String> {
        let failed = |why: String| format!("{} could not start: {why}", server.name);
        let (program, args) = server.argv.split_first().ok_or_else(|| failed("its program was not found".into()))?;
        let mut command = Command::new(program);
        command.args(args).current_dir(folder).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: a console program would otherwise open a window of its own.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|e| failed(e.to_string()))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(failed("no stdio".into()));
        };
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let waiting: Arc<Mutex<HashMap<u64, Sender<Value>>>> = Arc::default();
        let (reader_stdin, reader_waiting) = (stdin.clone(), waiting.clone());
        let read = move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                match (message.get("method"), message.get("id")) {
                    // A request of its own (roots/list, sampling) is refused, so it never waits on us.
                    (Some(_), Some(id)) => {
                        let refused = json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "Hangar does not offer this"}});
                        let _ = send(&reader_stdin, &refused);
                    }
                    (None, Some(id)) => {
                        let sender = id.as_u64().and_then(|id| lock(&reader_waiting).remove(&id));
                        if let Some(sender) = sender {
                            let _ = sender.send(message);
                        }
                    }
                    _ => {}
                }
            }
            // It exited: every call still waiting hears so.
            lock(&reader_waiting).clear();
        };
        std::thread::Builder::new().name("studio-tools".into()).spawn(read).map_err(|e| failed(e.to_string()))?;
        let name = server.name.clone();
        let mut proxy =
            Proxy { name, stdin, waiting, next: AtomicU64::new(0), child: Mutex::new(child), tools: Vec::new() };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "Hangar", "version": env!("CARGO_PKG_VERSION")}});
        proxy.request("initialize", hello, START).map_err(failed)?;
        send(&proxy.stdin, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).map_err(failed)?;
        let mut cursor: Option<Value> = None;
        loop {
            let params = cursor.take().map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let page = proxy.request("tools/list", params, START).map_err(failed)?;
            proxy.tools.extend(page["tools"].as_array().into_iter().flatten().cloned());
            match page.get("nextCursor").filter(|next| next.is_string()) {
                Some(next) => cursor = Some(next.clone()),
                None => break,
            }
        }
        Ok(proxy)
    }

    /// Whether a call to `name` goes to it: one of its tools, as `listed` lists them.
    pub fn answers(&self, name: &str) -> bool {
        let offers = self.tools.iter().any(|spec| spec["name"] == name);
        offers && (REPLACED.contains(&name) || !tools::hangars(name))
    }

    /// Run its tool `name` for `session`: once Studio has the session's file edits, shown in the
    /// window, answered with its result as it gave it (text, images, whether it failed).
    pub fn call(&self, session: &Session, name: &str, args: Value) -> Value {
        // Hangar's barrier, as before its own Studio tools; a session with no lane has nothing to wait on.
        let _ = session.call(&SyncCall::Barrier);
        let _ = session.call(&UsedTool { tool: name.to_string() });
        match self.request("tools/call", json!({"name": name, "arguments": args}), CALL) {
            Ok(result) if result["content"].is_array() => result,
            Ok(_) => {
                json!({"isError": true, "content": [{"type": "text", "text": format!("{} answered with no content", self.name)}]})
            }
            Err(why) => json!({"isError": true, "content": [{"type": "text", "text": why}]}),
        }
    }

    /// Send a request and wait up to `timeout` for its result.
    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, answer) = mpsc::channel();
        lock(&self.waiting).insert(id, sender);
        let sent = send(&self.stdin, &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let message = sent.and_then(|()| match answer.recv_timeout(timeout) {
            Ok(message) => Ok(message),
            Err(RecvTimeoutError::Timeout) => Err(format!("it did not answer {method} in {} s", timeout.as_secs())),
            Err(RecvTimeoutError::Disconnected) => Err("it exited".into()),
        });
        lock(&self.waiting).remove(&id);
        let message = message.map_err(|why| format!("{}: {why}", self.name))?;
        match message.get("error") {
            Some(error) => {
                Err(format!("{} refused {method}: {}", self.name, error["message"].as_str().unwrap_or("no reason")))
            }
            None => Ok(message["result"].clone()),
        }
    }

    /// Ends it as MCP asks a client to: its input closes so it exits by itself, which also ends
    /// what it started (npx runs it under cmd.exe on Windows, and it may relay to a node of its
    /// own, which killing the first process would leave running), and it is killed only if it
    /// has not exited after `STOP`.
    fn stop(&self) {
        lock(&self.stdin).take();
        let mut child = lock(&self.child);
        let deadline = Instant::now() + STOP;
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ends the other server, if this process started one; HangarMCP calls it as it exits, since a
/// static is never dropped.
pub fn end() {
    if let Some(Ok(proxy)) = PROXY.get() {
        proxy.stop();
    }
}

fn send(stdin: &Mutex<Option<ChildStdin>>, message: &Value) -> Result<(), String> {
    let mut stdin = lock(stdin);
    let stdin = stdin.as_mut().ok_or("it has ended")?;
    writeln!(stdin, "{message}").and_then(|()| stdin.flush()).map_err(|_| "it exited".to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_tools_replace_hangars_studio_tools_and_never_a_kept_one() {
        let spec = |name: &str| json!({"name": name});
        let own = vec![spec("task"), spec("run_luau"), spec("tree"), spec("cloud")];
        let theirs = [spec("execute_luau"), spec("cloud"), spec("get_file_tree")];
        let names: Vec<Value> = listed(own, &theirs).into_iter().map(|spec| spec["name"].clone()).collect();
        assert_eq!(names, ["task", "cloud", "execute_luau", "get_file_tree"]);
    }

    /// Run as the other server for `it_starts_the_other_server_and_runs_its_tools`: this test exe,
    /// started again with this word among its arguments.
    const FAKE: &str = "fake-studio-mcp";

    /// A Studio MCP server with its tools on two pages, which asks something of its own before it
    /// answers a call. Does nothing in an ordinary test run.
    #[test]
    fn fake_server() {
        if !std::env::args().any(|arg| arg == FAKE) {
            return;
        }
        let mut out = std::io::stdout().lock();
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            let result = match message["method"].as_str() {
                Some("initialize") => json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}}),
                Some("tools/list") if message["params"]["cursor"].is_null() => {
                    json!({"tools": [{"name": "execute_luau"}], "nextCursor": "2"})
                }
                Some("tools/list") => json!({"tools": [{"name": "cloud"}, {"name": "run_luau"}]}),
                Some("tools/call") => {
                    let _ = writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": "roots", "method": "roots/list"}));
                    let name = message["params"]["name"].as_str().unwrap_or_default();
                    json!({"content": [{"type": "text", "text": format!("ran {name}")}]})
                }
                _ => continue,
            };
            let _ = writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": message["id"], "result": result}));
            let _ = out.flush();
        }
        std::process::exit(0);
    }

    #[test]
    fn it_starts_the_other_server_and_runs_its_tools() {
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        // libtest takes the extra word as a second filter, which matches no test.
        let argv =
            [exe.as_str(), "proxy::tests::fake_server", FAKE, "--exact", "--nocapture", "--quiet"].map(String::from);
        let server = StudioServer { name: "Fake".into(), argv: argv.to_vec() };
        let proxy = Proxy::start(&server, &std::env::temp_dir()).unwrap();
        let names: Vec<&str> = proxy.tools.iter().filter_map(|spec| spec["name"].as_str()).collect();
        assert_eq!(names, ["execute_luau", "cloud", "run_luau"], "it read every page");
        assert!(proxy.answers("execute_luau") && proxy.answers("run_luau"));
        assert!(!proxy.answers("cloud"), "Hangar keeps its own cloud");
        let result = proxy.request("tools/call", json!({"name": "execute_luau", "arguments": {}}), CALL).unwrap();
        assert_eq!(result["content"][0]["text"], "ran execute_luau", "its own request did not hold up the answer");
    }
}

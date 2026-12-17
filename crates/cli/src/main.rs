//! hangar-sync: Hangar Sync without the Hangar app. Serves a Rojo project to Studio through the
//! Hangar bridge plugin, both ways, and builds place files and sourcemaps. The same server, plugin
//! and protocol as the app (`hangar_server`); see docs/sync.md.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use hangar_control::{Client, ClientError, ClientInfo, ControlServer, ImportFolder, Register, SyncCall, SyncReply};
use hangar_core::discover::{project_file, project_files};
use hangar_server::{
    Attach, BRIDGE_PORT, Connection, Event, Host, OutputBatch, Poll, Route, Server, TargetId, hangar_dialect, plugin,
};
use hangar_sync::{Format, PlaceRules, ProjectInfo, Tree, Watcher, is_project_file, project_info};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
hangar-sync: Hangar Sync without the Hangar app

Usage: hangar-sync <command> [options]

Commands:
  serve [project] [--port N]       Sync a Rojo project with Studio, both ways, and keep
                                   sourcemap.json current (port 34881 by default)
  build [project] -o FILE          Build a .rbxl, .rbxlx, .rbxm or .rbxmx
  sourcemap [project] [-o FILE] [--watch] [--include-non-scripts]
                                   Write Rojo's sourcemap.json shape (stdout without -o)
  init [folder]                    Make a new Rojo project
  import [folder] [--port N] [--name NAME] [--studio PLACE]
                                   Make a project from the place open in Studio
  plugin install                   Install the Hangar bridge plugin into Studio

  [project] is a folder with a *.project.json, or the file itself; the current folder by default.
  In Studio, click Hangar in the toolbar, then Connect, with the same port.

Options:
  -h, --help       Show this
  -V, --version    Show the version
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hangar-sync: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((command, rest)) = args.split_first() else {
        print!("{HELP}");
        return Ok(());
    };
    match command.as_str() {
        "serve" => serve(Args::parse(rest, &["--port"], &[])?),
        "build" => build(Args::parse(rest, &["--output"], &[])?),
        "sourcemap" => sourcemap(Args::parse(rest, &["--output"], &["--watch", "--include-non-scripts"])?),
        "init" => init(Args::parse(rest, &[], &[])?.folder()?),
        "import" => import(Args::parse(rest, &["--port", "--name", "--studio"], &[])?),
        "plugin" if rest.first().is_some_and(|sub| sub == "install") => install_plugin(),
        "plugin" => Err("Usage: hangar-sync plugin install".into()),
        "-h" | "--help" | "help" => {
            print!("{HELP}");
            Ok(())
        }
        "-V" | "--version" | "version" => {
            println!("hangar-sync {VERSION}");
            Ok(())
        }
        other => Err(format!("Unknown command {other}. See hangar-sync --help.")),
    }
}

/// A command's arguments: positionals, `--option value`s and `--switch`es. `-o` is `--output`.
#[derive(Debug, Default)]
struct Args {
    positional: Vec<String>,
    values: HashMap<String, String>,
    switches: HashSet<String>,
}

impl Args {
    fn parse(args: &[String], values: &[&str], switches: &[&str]) -> Result<Args, String> {
        let mut parsed = Args::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let name = if arg == "-o" { "--output" } else { arg.as_str() };
            if values.contains(&name) {
                let value = args.next().ok_or_else(|| format!("{name} needs a value"))?;
                parsed.values.insert(name.into(), value.clone());
            } else if switches.contains(&name) {
                parsed.switches.insert(name.into());
            } else if name.starts_with('-') {
                return Err(format!("Unknown option {name}. See hangar-sync --help."));
            } else if !parsed.positional.is_empty() {
                // Every command takes one folder or project at most.
                return Err(format!("Unexpected argument {arg}. See hangar-sync --help."));
            } else {
                parsed.positional.push(arg.clone());
            }
        }
        Ok(parsed)
    }

    /// The first positional as an absolute folder; the current one without it.
    fn folder(&self) -> Result<PathBuf, String> {
        let path = self.positional.first().map_or(".", String::as_str);
        std::path::absolute(path).map_err(|e| format!("{path}: {e}"))
    }

    /// The first positional as a project: a folder with a Rojo project file, or the file. Answers
    /// the folder and the file's name. A folder with several and no default one must be named.
    fn project(&self) -> Result<(PathBuf, String), String> {
        let path = self.folder()?;
        if path.is_file() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !is_project_file(&name) {
                return Err(format!("{} is not a Rojo project file", path.display()));
            }
            let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
            return Ok((folder, name));
        }
        let file = project_file(&path)?;
        let all = project_files(&path);
        if all.len() > 1 && !file.starts_with("default.") {
            let first = path.join(&all[0]);
            return Err(format!(
                "{} has several project files ({}); name one, as in {}",
                path.display(),
                all.join(", "),
                first.display()
            ));
        }
        Ok((path, file))
    }

    fn port(&self) -> Result<u16, String> {
        match self.values.get("--port") {
            None => Ok(BRIDGE_PORT),
            Some(port) => port.parse().ok().filter(|port| *port > 0).ok_or_else(|| format!("{port} is not a port")),
        }
    }
}

/// The data folder, made if it is missing, so a folder that cannot be one (a file, say) is named
/// here rather than failing a write somewhere later without its path.
fn data_dir() -> Result<PathBuf, String> {
    let dir = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not use the data folder {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Where this CLI's servers keep their journals and renders: `cli` in the data folder, which the
/// app's sweep of journals no place or lane of its own uses never reads.
fn server_dir() -> Result<PathBuf, String> {
    Ok(data_dir()?.join("cli"))
}

/// Every Studio that connects syncs the one project served, unless its `servePlaceIds` leaves the
/// Studio's published place out or its `blockedPlaceIds` lists it; such Studios still connect (for
/// import).
struct Cli {
    target: Option<TargetId>,
    name: String,
    /// The project's `servePlaceIds` and `blockedPlaceIds`.
    places: PlaceRules,
    /// Places refused so far, each said once.
    refused: Mutex<HashSet<u64>>,
}

/// Log lines too routine to print; everything else the server logs (errors, Studio edits written
/// back, divergences, Team Create) is.
const QUIET: [&str; 4] = ["Revision ", "Studio matched ", "Hangar sync: watching", "Two-way sync"];

impl Host for Cli {
    fn name(&self) -> String {
        format!("hangar-sync {VERSION}")
    }

    fn label(&self, _: &TargetId) -> String {
        self.name.clone()
    }

    fn emit(&self, event: Event) {
        match event {
            Event::Studio { place, connected, .. } => {
                let place = if place.is_empty() { "a place".to_string() } else { place };
                println!("{} {place}", if connected { "Studio connected:" } else { "Studio left:" });
            }
            Event::Log { line, .. } if !QUIET.iter().any(|quiet| line.text.starts_with(quiet)) => {
                println!("{}", line.text)
            }
            Event::Notice(message) => println!("{message}"),
            _ => {}
        }
    }

    fn route(&self, _: u64, poll: &Poll, _: Option<Connection>) -> Route {
        let refusal = self.places.refusal(poll.place_id);
        if let Some(why) = &refusal
            && self.refused.lock().unwrap_or_else(|p| p.into_inner()).insert(poll.place_id)
        {
            println!("Not syncing place {}: {why}", poll.place_id);
        }
        Route { target: self.target.clone().filter(|_| refusal.is_none()), ..Route::default() }
    }

    fn route_output(&self, _: &OutputBatch, _: Option<Connection>) -> Route {
        Route { target: self.target.clone(), ..Route::default() }
    }
}

fn in_use(port: u16, error: impl std::fmt::Display) -> String {
    format!("Port {port} is taken ({error}). The Hangar app may hold it; pick another with --port.")
}

/// Listens on `port`, refusing it when another program already answers there on any loopback
/// address: listening on 127.0.0.1 succeeds beside one on 0.0.0.0 or ::1, and Studio may reach
/// that one instead. A listener answers at once; Windows takes seconds to refuse a closed port,
/// hence the short wait.
fn listen(server: &Arc<Server>, port: u16) -> Result<(), String> {
    let taken = [SocketAddr::from((Ipv4Addr::LOCALHOST, port)), SocketAddr::from((Ipv6Addr::LOCALHOST, port))]
        .into_iter()
        .find(|address| TcpStream::connect_timeout(address, Duration::from_millis(100)).is_ok());
    if let Some(address) = taken {
        return Err(in_use(port, format!("something answers on {address}")));
    }
    server.listen(port).map_err(|e| in_use(port, e))
}

/// Serve the project until Ctrl+C: two-way sync, a live sourcemap.json, and the control API for
/// agents (see docs/sync.md, Attach).
fn serve(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let port = args.port()?;
    let ProjectInfo { name, places } = project_info(&folder.join(&file))?;
    let id = TargetId::place(&name);
    let cli = Cli { target: Some(id.clone()), name: name.clone(), places, refused: Mutex::default() };
    let server = Server::new(server_dir()?, cli);
    listen(&server, port)?;
    server.add_target(&id, &folder, Some(file.clone()));
    server.start(&id)?;
    let control = ControlServer::start_for_bridge(Arc::new(Attach::new(Arc::clone(&server), id.clone())), port)
        .map_err(|e| format!("Could not start the control API: {e}"))?;
    let control = Mutex::new(Some(control));
    let stopping = Arc::clone(&server);
    ctrlc::set_handler(move || {
        if let Some(control) = control.lock().unwrap_or_else(|p| p.into_inner()).take() {
            control.close();
        }
        stopping.shutdown();
        std::process::exit(0);
    })
    .map_err(|e| e.to_string())?;

    println!("Serving {name} ({file}) on port {port}");
    println!("In Studio: click Hangar in the toolbar, then Connect on port {port}.");
    if let Some(journal) = server.status(&id).and_then(|s| s.sync.journal) {
        println!("Studio edits are written to the files; earlier versions go to {}", journal.display());
    }
    // Sleeps until a Studio is due to time out or something changes.
    while server.prune_and_wait() {}
    Ok(())
}

fn build(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let out = args.values.get("--output").ok_or("build needs -o FILE (.rbxl, .rbxlx, .rbxm or .rbxmx)")?;
    let format =
        Format::of(Path::new(out)).ok_or_else(|| format!("{out}: build writes .rbxl, .rbxlx, .rbxm or .rbxmx"))?;
    let bytes = Tree::open_as(&folder.join(&file), hangar_dialect(&folder))?.build(format)?;
    std::fs::write(out, &bytes).map_err(|e| format!("Could not write {out}: {e}"))?;
    println!("Built {out} ({} KB)", bytes.len().div_ceil(1024));
    Ok(())
}

/// Write the sourcemap, and with --watch again whenever the files change, until Ctrl+C.
fn sourcemap(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let all = args.switches.contains("--include-non-scripts");
    let out = args.values.get("--output").map(PathBuf::from);
    let tree = Tree::open_as(&folder.join(&file), hangar_dialect(&folder))?;
    let write = move |map: &serde_json::Value| match &out {
        Some(out) => {
            std::fs::write(out, map.to_string()).map_err(|e| format!("Could not write {}: {e}", out.display()))
        }
        None => {
            println!("{map}");
            Ok(())
        }
    };
    let first = tree.sourcemap(all);
    write(&first)?;
    if !args.switches.contains("--watch") {
        return Ok(());
    }
    let roots = tree.watched_roots();
    let written = tree.layout_revision();
    let state = Mutex::new((tree, first, written));
    let (moved, roots_changed) = mpsc::channel();
    let watcher = Watcher::new(roots.clone(), move |paths| {
        let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
        let (tree, last, written) = &mut *state;
        tree.refresh(&paths);
        if *written != tree.layout_revision() {
            let map = tree.sourcemap(all);
            if map == *last {
                *written = tree.layout_revision();
            } else if let Err(error) = write(&map) {
                eprintln!("hangar-sync: {error}");
            } else {
                *last = map;
                *written = tree.layout_revision();
            }
        }
        let _ = moved.send(tree.watched_roots());
    })?;
    // A project change can add or drop folders to watch.
    let mut watched = roots;
    for roots in roots_changed {
        if roots != watched {
            watcher.set_roots(roots.clone())?;
            watched = roots;
        }
    }
    Ok(())
}

const PROJECT_TEMPLATE: &str = r#"{
  "name": "NAME",
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": {
      "Shared": { "$path": "src/shared" }
    },
    "ServerScriptService": {
      "Server": { "$path": "src/server" }
    },
    "StarterPlayer": {
      "StarterPlayerScripts": {
        "Client": { "$path": "src/client" }
      }
    }
  }
}
"#;

/// Make a Rojo project in `folder`: a project file and a script each for the server, the client
/// and shared code. Refuses a folder that already has a project.
fn init(folder: PathBuf) -> Result<(), String> {
    if folder.is_file() {
        return Err(format!("{} is a file, not a folder", folder.display()));
    }
    if project_file(&folder).is_ok() {
        return Err(format!("{} already has a Rojo project", folder.display()));
    }
    let name = folder.file_name().map_or_else(|| "MyGame".into(), |n| n.to_string_lossy().into_owned());
    let project = PROJECT_TEMPLATE.replace("NAME", &name.replace(['"', '\\'], ""));
    let files = [
        ("default.project.json", project.as_str()),
        ("src/server/init.server.luau", "print(\"Hello from the server\")\n"),
        ("src/client/init.client.luau", "print(\"Hello from the client\")\n"),
        ("src/shared/Hello.luau", "return function()\n\tprint(\"Hello from shared code\")\nend\n"),
        (".gitignore", "/sourcemap.json\n/*.rbxl\n/*.rbxlx\n/*.rbxm\n/*.rbxmx\n"),
    ];
    for (path, contents) in files {
        let path = folder.join(path);
        if path.exists() {
            continue;
        }
        let parent = path.parent().expect("has a parent");
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not make {}: {e}", parent.display()))?;
        std::fs::write(&path, contents).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    }
    println!("Made {name} in {}. Next: hangar-sync serve", folder.display());
    Ok(())
}

/// Import the place open in Studio as a project in `folder`: through whatever serves the port, or
/// by hosting the bridge until a Studio connects. `--studio` names which (a place name or bridge id)
/// when several are connected.
fn import(args: Args) -> Result<(), String> {
    let folder = args.folder()?;
    let named = folder.file_name().map(|n| n.to_string_lossy().into_owned());
    let name = args.values.get("--name").cloned().or(named).unwrap_or_else(|| "MyGame".into());
    let call = ImportFolder { folder, name, studio: args.values.get("--studio").cloned() };
    let (folder, name) = (&call.folder, &call.name);
    let port = args.port()?;
    if let Some(client) = Client::for_bridge(port) {
        match import_through(&client, &call) {
            Err(ClientError::NotRunning) => {} // a control file left by a host that crashed
            Ok(message) => {
                println!("{message}");
                return Ok(());
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let cli = Cli { target: None, name: name.clone(), places: PlaceRules::default(), refused: Mutex::default() };
    let server = Server::new(server_dir()?, cli);
    listen(&server, port)?;
    println!("Waiting for Studio: click Hangar in its toolbar, then Connect on port {port}.");
    server.wait_until(Duration::from_secs(24 * 3600), || call.pick(&server.studios()).is_ok());
    let studio = call.pick(&server.studios())?;
    let imported = server.import(studio, folder, name)?;
    server.shutdown();
    println!("Imported {name} into {}: {} files", folder.display(), imported.files.len());
    for skipped in &imported.skipped {
        println!("Skipped {}: {}", skipped.instance, skipped.reason);
    }
    Ok(())
}

/// Import through the host that owns the port, from the Studio `call` picks: the app imports into
/// any folder; hangar-sync serve, without `import`, through a session.
fn import_through(client: &Client, call: &ImportFolder) -> Result<String, ClientError> {
    let reply = match client.call(None, call) {
        Err(ClientError::Refused(error)) if error.status == 404 => import_in_session(client, call)?,
        reply => reply?,
    };
    match reply {
        SyncReply::Imported { imported, files, skipped } => {
            let mut message = format!("Imported {} into {}: {files} files", call.name, imported.display());
            skipped.iter().for_each(|line| message.push_str(&format!("\nSkipped {line}")));
            Ok(message)
        }
        _ => Err(ClientError::Unreachable("an unexpected reply".into())),
    }
}

/// Imports through a session of a host without `ImportFolder` (`hangar-sync serve`). The session
/// works in the folder's parent, since an import must land strictly inside its working directory.
fn import_in_session(client: &Client, call: &ImportFolder) -> Result<SyncReply, ClientError> {
    let client_info = ClientInfo { name: "hangar-sync".into(), version: VERSION.into() };
    let cwd = call.folder.parent().unwrap_or(&call.folder).to_path_buf();
    let register = Register { client: client_info, cwd, pid: std::process::id(), resume: None, game: None };
    let session = client.call(None, &register)?.session;
    let SyncReply::Status { studios, .. } = client.call(Some(session), &SyncCall::Status)? else {
        return Err(ClientError::Unreachable("an unexpected reply".into()));
    };
    let refused = |error: String| ClientError::Refused(hangar_control::ControlError::bad(error));
    if studios.is_empty() {
        return Err(refused("No Studio is connected to the server on this port. Connect one first.".into()));
    }
    let studio = call.pick(&studios).map_err(refused)?;
    let import = SyncCall::Import { studio, path: call.folder.clone(), name: Some(call.name.clone()) };
    client.call(Some(session), &import)
}

fn install_plugin() -> Result<(), String> {
    let plugins = plugin::plugins_dir().ok_or("Studio has no plugins folder on this system")?;
    println!("{}", plugin::install_bridge(&plugins, &data_dir()?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_makes_a_project_that_builds_and_refuses_a_second() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("MyGame");
        init(folder.clone()).unwrap();
        let tree = Tree::open(&folder.join("default.project.json")).unwrap();
        assert!(tree.errors().is_empty());
        assert!(!tree.build(Format::Rbxl).unwrap().is_empty());
        assert_eq!(project_info(&folder.join("default.project.json")).unwrap().name, "MyGame");
        assert!(init(folder.clone()).is_err());
        let file = folder.join("default.project.json");
        assert_eq!(init(file.clone()), Err(format!("{} is a file, not a folder", file.display())));
    }

    #[test]
    fn arguments_take_values_switches_and_the_short_output() {
        let args: Vec<String> = ["game", "-o", "map.json", "--watch"].map(String::from).into();
        let parsed = Args::parse(&args, &["--output"], &["--watch"]).unwrap();
        assert_eq!(parsed.positional, ["game"]);
        assert_eq!(parsed.values["--output"], "map.json");
        assert!(parsed.switches.contains("--watch"));
        assert!(Args::parse(&args, &[], &["--watch"]).is_err(), "-o is not an option here");
        assert!(Args::parse(&["--port".into()], &["--port"], &[]).is_err(), "a value is missing");
        assert!(Args::parse(&["game".into(), "extra".into()], &[], &[]).is_err(), "one project at most");
    }

    #[test]
    fn a_folder_of_several_projects_without_a_default_needs_one_named() {
        let dir = tempfile::tempdir().unwrap();
        let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel"}}"#;
        for file in ["lobby.project.json", "match.project.json"] {
            std::fs::write(dir.path().join(file), project).unwrap();
        }
        let args = |path: &Path| Args { positional: vec![path.to_string_lossy().into_owned()], ..Args::default() };
        let error = args(dir.path()).project().unwrap_err();
        assert!(error.contains("lobby.project.json, match.project.json"), "{error}");
        let named = args(&dir.path().join("match.project.json")).project().unwrap();
        assert_eq!(named.1, "match.project.json");
        std::fs::write(dir.path().join("default.project.json"), project).unwrap();
        assert_eq!(args(dir.path()).project().unwrap().1, "default.project.json", "Rojo's default wins");
    }

    #[test]
    fn a_port_held_on_another_loopback_address_is_taken() {
        // Bound to ::1 only, the server's own 127.0.0.1 would bind beside it.
        let Ok(other) = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else { return };
        let port = other.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let cli = Cli { target: None, name: "MyGame".into(), places: PlaceRules::default(), refused: Mutex::default() };
        let error = listen(&Server::new(dir.path().to_path_buf(), cli), port).unwrap_err();
        assert!(error.starts_with(&format!("Port {port} is taken")), "{error}");
    }
}

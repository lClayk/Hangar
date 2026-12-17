//! hangar-sync: Hangar Sync without the Hangar app. Serves a Rojo project to Studio through the
//! Hangar bridge plugin, both ways, builds place files and sourcemaps, and runs Luau and playtests
//! in the Studio it serves. The same server, plugin and protocol as the app (`hangar_server`); see
//! docs/sync.md.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use hangar_control::{
    ActionReply, ActionRequest, Call, Client, ClientError, ClientInfo, CloudCall, ControlServer, EndSession,
    ImportFolder, LuauContext, LuauResult, OutputLine, Playtest, ReadOutput, Register, RunLuau, SessionId, StudioCall,
    StudioTool, SyncCall, SyncReply, VersionType, WaitApproval,
};
use hangar_core::discover::{project_file, project_files};
use hangar_core::{Env, Level};
use hangar_server::{
    Attach, BRIDGE_PORT, Connection, Event, Host, Opened, OutputBatch, Poll, Route, Server, TargetId, hangar_dialect,
    journal_folder, plugin,
};
use hangar_sync::{
    FileAction, FileError, Format, PlaceRules, ProjectInfo, Tree, Watcher, is_project_file, project_info,
    read_syncback_input,
};
use serde_json::{Value, json};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
hangar-sync: Hangar Sync without the Hangar app

Usage: hangar-sync <command> [options]

Commands:
  serve [project] [--port N] [--one-way] [--open-scripts] [--address IP]
                                   Sync a Rojo project with Studio, both ways (files to Studio
                                   only with --one-way), and keep sourcemap.json current (port
                                   34881 by default); --open-scripts opens a synced script you
                                   open in Studio in your default editor instead; --address
                                   also listens at this IPv4 address (0.0.0.0: all) for Studio
                                   on another machine, which needs the code it prints
  build [project] -o FILE [--watch]
                                   Build a .rbxl, .rbxlx, .rbxm or .rbxmx, again on every change
                                   with --watch
  build [project] --plugin NAME [--watch]
                                   Build an .rbxm or .rbxmx into Studio's Plugins folder
  sourcemap [project] [-o FILE] [--watch] [--include-non-scripts] [--absolute]
                                   Write Rojo's sourcemap.json shape (stdout without -o), with
                                   paths from the project's folder, or full with --absolute
  init [folder]                    Make a new Rojo project
  import [folder] [--port N] [--name NAME] [--studio PLACE]
                                   Make a project from the place open in Studio
  run CODE|FILE [--port N] [--context edit|server|client] [--timeout S]
                                   Run Luau in the connected Studio; print what it printed and
                                   returned
  playtest start|stop [--players N] [--port N]
                                   Start or stop a playtest (0 players: the server only; 1 by
                                   default)
  playtest run [CODE|FILE] [--players N] [--port N] [--timeout S]
                                   Start a playtest, run the code in its server, stop it, and
                                   print its Output
  syncback [project] --input FILE [--dry-run]
                                   Write what a .rbxl, .rbxlx, .rbxm or .rbxmx holds that the
                                   files do not, without Studio (--dry-run lists it only)
  upload PLACE --replace [--env live|test] [--saved]
                                   Build the place from its files and publish it, as rojo
                                   upload does, through the Hangar app: its keys and this game's
                                   Publish rule (Ask waits for you in its window); --saved keeps
                                   the new version unpublished
  plugin install                   Install the Hangar bridge plugin into Studio

  [project] is a folder with a *.project.json, or the file itself; the current folder by default.
  In Studio, click Hangar in the toolbar, then Connect, with the same port. run and playtest go
  through what serves the port: hangar-sync serve, or the Hangar app.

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
        "serve" => serve(Args::parse(rest, &["--port", "--address"], &["--one-way", "--open-scripts"])?),
        "build" => build(Args::parse(rest, &["--output", "--plugin"], &["--watch"])?),
        "sourcemap" => {
            sourcemap(Args::parse(rest, &["--output"], &["--watch", "--include-non-scripts", "--absolute"])?)
        }
        "init" => init(Args::parse(rest, &[], &[])?.folder()?),
        "import" => import(Args::parse(rest, &["--port", "--name", "--studio"], &[])?),
        "run" => run_luau(Args::parse(rest, &["--port", "--context", "--timeout"], &[])?),
        "playtest" => playtest(rest),
        "syncback" => syncback(Args::parse(rest, &["--input"], &["--dry-run"])?),
        "upload" => upload(Args::parse(rest, &["--env"], &["--replace", "--saved"])?),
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

    /// The option `name` as a number, when given.
    fn number<T: FromStr>(&self, name: &str) -> Result<Option<T>, String> {
        let parse = |value: &String| value.parse().map_err(|_| format!("{name} takes a number, not {value}"));
        self.values.get(name).map(parse).transpose()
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
    /// Open a synced script the user opens in Studio in the system's editor for it (--open-scripts).
    open_scripts: bool,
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

    /// The user wrote the project's `placeId` and `gameId`, as for `rojo serve`.
    fn sets_place_ids(&self) -> bool {
        true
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

    /// With --open-scripts, as Rojo's Open Scripts Externally: the program the system opens .luau
    /// files with. The server only names files it syncs.
    fn open_script(&self, file: &Path) -> bool {
        if !self.open_scripts {
            return false;
        }
        let opener = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        match std::process::Command::new(opener).arg(file).spawn() {
            Ok(_) => true,
            Err(error) => {
                eprintln!("hangar-sync: could not open {}: {error}", file.display());
                false
            }
        }
    }
}

/// Whether a project's tree is a DataModel, as a place's is. One that cannot be read counts as a
/// place, so serving it names what is wrong with it.
fn is_place(project: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(project) else { return true };
    let Ok(json) = serde_json::from_str::<Value>(&text) else { return true };
    json["tree"]["$className"] == "DataModel"
}

fn in_use(port: u16, error: impl std::fmt::Display) -> String {
    format!("Port {port} is taken ({error}). The Hangar app may hold it; pick another with --port.")
}

/// Listens on `port`, refusing it when another program already answers there on any loopback
/// address: listening on 127.0.0.1 succeeds beside one on 0.0.0.0 or ::1, and Studio may reach
/// that one instead. A listener answers at once; Windows takes seconds to refuse a closed port,
/// hence the short wait.
fn listen(server: &Arc<Server>, port: u16, opened: Option<Opened>) -> Result<(), String> {
    let taken = [SocketAddr::from((Ipv4Addr::LOCALHOST, port)), SocketAddr::from((Ipv6Addr::LOCALHOST, port))]
        .into_iter()
        .find(|address| TcpStream::connect_timeout(address, Duration::from_millis(100)).is_ok());
    if let Some(address) = taken {
        return Err(in_use(port, format!("something answers on {address}")));
    }
    server.listen_opened(port, opened).map_err(|e| in_use(port, e))
}

/// Serve the project until Ctrl+C: two-way sync (files to Studio only with --one-way), a live
/// sourcemap.json, and the control API for agents (see docs/sync.md, Attach).
fn serve(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let port = args.port()?;
    let two_way = !args.switches.contains("--one-way");
    let ProjectInfo { name, places } = project_info(&folder.join(&file))?;
    let id = TargetId::place(&name);
    if !is_place(&folder.join(&file)) {
        return Err(format!(
            "{file} is a model project (its tree is not a DataModel), so there is no place to sync. Build it with \
             hangar-sync build instead."
        ));
    }
    let open_scripts = args.switches.contains("--open-scripts");
    // Opened to other machines only on request, never by a project file a clone brought along.
    let address = args.values.get("--address").map(|address| {
        address
            .parse::<Ipv4Addr>()
            .map_err(|_| format!("--address takes an IPv4 address such as 0.0.0.0, not {address}"))
    });
    let address = address.transpose()?.filter(|address| !address.is_loopback());
    let opened = address.map(Opened::new).transpose().map_err(|e| format!("Could not make a pairing code: {e}"))?;
    let cli = Cli { target: Some(id.clone()), name: name.clone(), places, refused: Mutex::default(), open_scripts };
    let server = Server::new(server_dir()?, cli);
    listen(&server, port, opened.clone())?;
    server.add_target(&id, &folder, Some(file.clone()));
    if !two_way {
        // Before the sync starts, so no Studio ever watches for edits to send.
        server.set_writeback(&id, false)?;
    }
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
    if let Some(Opened { address, code }) = &opened {
        // Studio refuses IP addresses, so another machine goes by this one's name.
        let host = std::env::var("COMPUTERNAME").map(|name| name.to_lowercase()).unwrap_or("this-machine".into());
        println!("Also open to other machines at {address}. Their Studio connects with this machine's name:");
        println!("  {host}:{port} {code}    (or {port} {code} through a port forwarded to localhost)");
        println!("Anyone with the code who reaches this port can read and change the project.");
    }
    if !two_way {
        println!("One-way: Studio edits stay in Studio.");
    } else if let Some(journal) = server.status(&id).and_then(|s| s.sync.journal) {
        println!("Studio edits are written to the files; earlier versions go to {}", journal.display());
    }
    // Sleeps until a Studio is due to time out or something changes.
    while server.prune_and_wait() {}
    Ok(())
}

/// Build the project into a file, refusing while any file has an error; with --watch again on
/// every change, until Ctrl+C.
fn build(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let (out, format) = build_output(&args)?;
    let tree = Tree::open_as(&folder.join(&file), hangar_dialect(&folder))?;
    let built = write_build(&tree, &folder, &out, format);
    if !args.switches.contains("--watch") {
        return built;
    }
    if let Err(error) = built {
        eprintln!("hangar-sync: {error}");
    }
    // A broken file keeps its last good content, so its errors change without the tree.
    let mut last = (tree.revision(), tree.errors());
    watch(tree, move |tree| {
        let now = (tree.revision(), tree.errors());
        if now != last {
            last = now;
            if let Err(error) = write_build(tree, &folder, &out, format) {
                eprintln!("hangar-sync: {error}");
            }
        }
    })
}

/// Where a build goes and in what format: `-o FILE`, or `--plugin NAME`, a model file in Studio's
/// Plugins folder (`HANGAR_PLUGINS_DIR` overrides it), as `rojo build --plugin` writes one.
fn build_output(args: &Args) -> Result<(PathBuf, Format), String> {
    match (args.values.get("--output"), args.values.get("--plugin")) {
        (Some(out), None) => {
            let format = Format::of(Path::new(out))
                .ok_or_else(|| format!("{out}: build writes .rbxl, .rbxlx, .rbxm or .rbxmx"))?;
            Ok((PathBuf::from(out), format))
        }
        (None, Some(name)) => {
            let path = Path::new(name);
            // One file name, so a build never lands outside the Plugins folder.
            if path.file_name() != Some(path.as_os_str()) {
                return Err(format!("{name}: --plugin takes a file name, such as MyPlugin.rbxm"));
            }
            let format = Format::of(path).filter(|format| matches!(format, Format::Rbxm | Format::Rbxmx));
            let format = format.ok_or_else(|| format!("{name}: a plugin is an .rbxm or .rbxmx"))?;
            let plugins = plugin::plugins_dir().ok_or("Studio has no Plugins folder on this system")?;
            Ok((plugins.join(path), format))
        }
        (Some(_), Some(_)) => Err("build takes -o or --plugin, not both".into()),
        (None, None) => Err("build needs -o FILE (.rbxl, .rbxlx, .rbxm or .rbxmx) or --plugin NAME".into()),
    }
}

/// Build `tree` into `out`. Any file error fails it with nothing written, as `rojo build` fails:
/// otherwise the build would silently lack what that file holds.
fn write_build(tree: &Tree, folder: &Path, out: &Path, format: Format) -> Result<(), String> {
    if let Some(errors) = file_errors(&tree.errors(), folder, &format!("{} not built", out.display())) {
        return Err(errors);
    }
    let bytes = tree.build(format)?;
    write_whole(out, &bytes)?;
    println!("Built {} ({} KB)", out.display(), bytes.len().div_ceil(1024));
    Ok(())
}

/// `errors` as one message: `what`, how many, then each as `path: message`, relative to the
/// project's `folder`. None without any.
fn file_errors(errors: &[FileError], folder: &Path, what: &str) -> Option<String> {
    let count = match errors.len() {
        0 => return None,
        1 => "1 file error".to_string(),
        count => format!("{count} file errors"),
    };
    let mut message = format!("{what}: {count}");
    for error in errors {
        let path = error.path.strip_prefix(folder).unwrap_or(&error.path).to_string_lossy().replace('\\', "/");
        message.push_str(&format!("\n  {path}: {}", error.message));
    }
    Some(message)
}

/// Write `bytes` to `path`, making its folder if it is missing. Written beside it first, so Studio,
/// which reloads a plugin whose file changes, never loads half of one.
fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Could not write {}: {e}", path.display());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    std::fs::write(&partial, bytes).and_then(|()| std::fs::rename(&partial, path)).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        failed(e)
    })
}

/// Keep `tree` current as its files change, calling `changed` after each batch, until Ctrl+C.
fn watch(tree: Tree, changed: impl FnMut(&Tree) + Send + 'static) -> Result<(), String> {
    let roots = tree.watched_roots();
    let state = Mutex::new((tree, changed));
    let (moved, roots_changed) = mpsc::channel();
    let watcher = Watcher::new(roots.clone(), move |paths| {
        let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
        let (tree, changed) = &mut *state;
        tree.refresh(&paths);
        changed(tree);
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

/// Write the sourcemap, and with --watch again whenever the files change, until Ctrl+C. File
/// errors are listed but still let the map be written, since luau-lsp is better served by most of
/// one than none; without --watch they fail the command after it.
fn sourcemap(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let all = args.switches.contains("--include-non-scripts");
    let absolute = args.switches.contains("--absolute").then(|| folder.clone());
    let out = args.values.get("--output").map(PathBuf::from);
    let tree = Tree::open_as(&folder.join(&file), hangar_dialect(&folder))?;
    let write = move |map: &serde_json::Value| {
        let map = match &absolute {
            Some(folder) => absolute_paths(map.clone(), folder),
            None => map.clone(),
        };
        match &out {
            Some(out) => {
                std::fs::write(out, map.to_string()).map_err(|e| format!("Could not write {}: {e}", out.display()))
            }
            None => {
                println!("{map}");
                Ok(())
            }
        }
    };
    let first = tree.sourcemap(all);
    write(&first)?;
    let incomplete = move |errors: &[FileError]| file_errors(errors, &folder, "The sourcemap may be incomplete");
    let mut errors = tree.errors();
    if !args.switches.contains("--watch") {
        return incomplete(&errors).map_or(Ok(()), Err);
    }
    if let Some(message) = incomplete(&errors) {
        eprintln!("hangar-sync: {message}");
    }
    let (mut last, mut written) = (first, tree.layout_revision());
    watch(tree, move |tree| {
        if written != tree.layout_revision() {
            let map = tree.sourcemap(all);
            if map == last {
                written = tree.layout_revision();
            } else if let Err(error) = write(&map) {
                eprintln!("hangar-sync: {error}");
            } else {
                last = map;
                written = tree.layout_revision();
            }
        }
        let now = tree.errors();
        if now != errors {
            match incomplete(&now) {
                Some(message) => eprintln!("hangar-sync: {message}"),
                None => eprintln!("Every file loads again"),
            }
            errors = now;
        }
    })
}

/// A sourcemap with each of its `filePaths` made full from the project's `folder`, as `rojo
/// sourcemap --absolute` writes them.
fn absolute_paths(mut map: Value, folder: &Path) -> Value {
    fn full(folder: &Path, path: &str) -> String {
        let mut out = PathBuf::new();
        for part in folder.join(path).components() {
            match part {
                std::path::Component::ParentDir => _ = out.pop(),
                std::path::Component::CurDir => {}
                part => out.push(part),
            }
        }
        out.to_string_lossy().into_owned()
    }
    fn walk(node: &mut Value, folder: &Path) {
        if let Some(paths) = node.get_mut("filePaths").and_then(Value::as_array_mut) {
            for path in paths {
                if let Some(text) = path.as_str() {
                    *path = Value::String(full(folder, text));
                }
            }
        }
        for child in node.get_mut("children").and_then(Value::as_array_mut).into_iter().flatten() {
            walk(child, folder);
        }
    }
    walk(&mut map, folder);
    map
}

const PROJECT_TEMPLATE: &str = r#"{
  "name": "NAME",
  "tree": {
    "$className": "DataModel",
    "Workspace": {
      "Baseplate": {
        "$className": "Part",
        "$properties": {
          "Anchored": true,
          "Locked": true,
          "Size": [512, 16, 512],
          "Position": [0, -8, 0],
          "Color": [0.4, 0.4, 0.4]
        }
      }
    },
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

/// Make a Rojo project in `folder`: a project file with a baseplate to stand on, and a script each
/// for the server, the client and shared code. Refuses a folder that already has a project.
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
        // Studio's lock files beside an open place file too.
        (".gitignore", "/sourcemap.json\n/*.rbxl\n/*.rbxlx\n/*.rbxm\n/*.rbxmx\n*.rbxl.lock\n*.rbxlx.lock\n"),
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
    let cli = Cli {
        target: None,
        name: name.clone(),
        places: PlaceRules::default(),
        refused: Mutex::default(),
        open_scripts: false,
    };
    let server = Server::new(server_dir()?, cli);
    listen(&server, port, None)?;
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
    let session = register(client, call.folder.parent().unwrap_or(&call.folder).to_path_buf())?;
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

/// Opens a session with the host `client` calls, working in `cwd`, as Hangar MCP opens one.
fn register(client: &Client, cwd: PathBuf) -> Result<SessionId, ClientError> {
    let info = ClientInfo { name: "hangar-sync".into(), version: VERSION.into() };
    let register = Register { client: info, cwd, pid: std::process::id(), resume: None, game: None };
    Ok(client.call(None, &register)?.session)
}

/// A session with whatever serves Studio's bridge on a port (hangar-sync serve or the app), for
/// the commands that drive its Studio. Errors read as a person at a terminal needs them.
struct Session {
    client: Client,
    id: SessionId,
    /// What to say when nothing answers (`ClientError::NotRunning`).
    nobody: String,
}

impl Session {
    fn open(port: u16) -> Result<Session, String> {
        let client = Client::for_bridge(port).ok_or_else(|| nobody_serves(port))?;
        Session::with(client, nobody_serves(port))
    }

    /// A session with the Hangar app, which holds the Open Cloud keys and the game's rules.
    fn app() -> Result<Session, String> {
        let nobody = "upload publishes through the Hangar app, which holds your Open Cloud keys, and it is not \
                      running. Open Hangar, then try again.";
        Session::with(Client::locate(), nobody.into())
    }

    /// A session in the current folder with the host `client` calls.
    fn with(client: Client, nobody: String) -> Result<Session, String> {
        let cwd = std::env::current_dir().map_err(|e| format!("No current folder: {e}"))?;
        let id = register(&client, cwd).map_err(|error| said(error, &nobody))?;
        Ok(Session { client, id, nobody })
    }

    fn call<C: Call>(&self, call: &C) -> Result<C::Reply, String> {
        self.client.call(Some(self.id), call).map_err(|error| said(error, &self.nobody))
    }
}

/// Ends the session as the command ends, so the app shows no agent that is gone and closes a lane
/// it opened for the command.
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.client.call(Some(self.id), &EndSession);
    }
}

fn nobody_serves(port: u16) -> String {
    format!("Nothing serves port {port}. Start hangar-sync serve, or name its port with --port.")
}

/// A control API error: `NotRunning` otherwise asks an agent to open the app.
fn said(error: ClientError, nobody: &str) -> String {
    match error {
        ClientError::NotRunning => nobody.into(),
        error => error.to_string(),
    }
}

/// Build a place of the game the current folder is in from its files alone and publish it (or with
/// --saved save it unpublished), as `rojo upload` does. It goes through the Hangar app as an agent's
/// publish does: the key stays in the app, and the game's Publish rule decides, so Ask waits for
/// you in its window. The place becomes only what the files hold, hence --replace.
fn upload(args: Args) -> Result<(), String> {
    let place = args.positional.first().ok_or("upload needs the place's name, as Hangar lists it")?;
    if !args.switches.contains("--replace") {
        return Err(format!(
            "upload replaces all of {place} with a build of its files alone: anything kept only in the published \
             place (map, terrain, lighting, UI made in Studio) is lost. Pass --replace if the files hold all of it."
        ));
    }
    let env = match args.values.get("--env").map(String::as_str) {
        None => None,
        Some("live") => Some(Env::Live),
        Some("test") => Some(Env::Test),
        Some(other) => return Err(format!("--env takes live or test, not {other}")),
    };
    let version_type = if args.switches.contains("--saved") { VersionType::Saved } else { VersionType::Published };
    let session = Session::app()?;
    let (env, result) = publish(&session, place, env, version_type, || {
        println!("Waiting for your approval in Hangar's Inbox...");
    })?;
    let version = result.get("version").map_or_else(String::new, |version| format!(" as version {version}"));
    let how = match version_type {
        VersionType::Published => "Published",
        VersionType::Saved => "Saved",
    };
    println!("{how} {place} on {}{version}", env.label().to_lowercase());
    Ok(())
}

/// Ask the app to publish `place`, then wait for the user's answer when its rule asks them first
/// (`asked` says so once) and for Roblox: the experience it went to and Open Cloud's result.
fn publish(
    session: &Session,
    place: &str,
    env: Option<Env>,
    version_type: VersionType,
    mut asked: impl FnMut(),
) -> Result<(Env, Value), String> {
    let call = CloudCall::Publish { place: place.into(), version_type, replace: true };
    let mut reply = session.call(&ActionRequest { env, call })?;
    let mut told = false;
    loop {
        reply = match reply {
            ActionReply::Done { env, result } => return Ok((env, result)),
            ActionReply::Denied { reason } => return Err(reason),
            ActionReply::Pending { approval } => {
                if !std::mem::replace(&mut told, true) {
                    asked();
                }
                session.call(&WaitApproval { approval })?
            }
            ActionReply::Running { approval } => session.call(&WaitApproval { approval })?,
        };
    }
}

/// The Luau `arg` names: a file's contents when it is one, else `arg` as code. A .lua or .luau name
/// that is no file is refused rather than run as code.
fn luau_source(arg: &str) -> Result<String, String> {
    let path = Path::new(arg);
    if path.is_file() {
        return std::fs::read_to_string(path).map_err(|e| format!("Could not read {arg}: {e}"));
    }
    let script =
        path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lua") || ext.eq_ignore_ascii_case("luau"));
    match script {
        true => Err(format!("{arg}: no such file")),
        false => Ok(arg.to_string()),
    }
}

/// Run Luau in the connected Studio: Edit mode (after the latest file changes reach it), or a
/// running playtest's server or client. Prints what it printed and returned; fails when it does.
fn run_luau(args: Args) -> Result<(), String> {
    let code = luau_source(args.positional.first().ok_or("run needs Luau code or a file of it")?)?;
    let context = match args.values.get("--context").map(String::as_str) {
        None | Some("edit") => LuauContext::Edit,
        Some("server") => LuauContext::Server,
        Some("client") => LuauContext::Client,
        Some(other) => return Err(format!("--context takes edit, server or client, not {other}")),
    };
    let timeout = args.number("--timeout")?;
    let session = Session::open(args.port()?)?;
    ran(session.call(&RunLuau { code, context, player: None, game: false, timeout })?)
}

/// Prints what Luau printed, then what it returned (a string as it is, anything else as JSON), on
/// stdout; notes on what two-way sync wrote for its edits on stderr. Its error when it failed.
fn ran(result: LuauResult) -> Result<(), String> {
    for line in &result.output {
        println!("{}", line.text);
    }
    let text = |value: Value| value.as_str().map_or_else(|| value.to_string(), str::to_string);
    for line in result.wrote.iter().flat_map(|wrote| &wrote.files) {
        eprintln!("Two-way sync {line}");
    }
    for line in result.wrote.iter().flat_map(|wrote| &wrote.skipped) {
        eprintln!("Not written: {line}");
    }
    if let Some(note) = result.unverified {
        eprintln!("{note}");
    }
    match (result.ok, result.value) {
        (false, error) => Err(text(error)),
        (true, Value::Null) => Ok(()),
        (true, value) => {
            println!("{}", text(value));
            Ok(())
        }
    }
}

/// How long `playtest run` waits for its players to spawn before running its code anyway.
const PLAYER_WAIT: u64 = 45;
/// How long `playtest run` lets the last Output reach the server before stopping (the bridge sends
/// it every half second).
const OUTPUT_SETTLE: Duration = Duration::from_millis(700);

/// `playtest start|stop|run` in the connected Studio.
fn playtest(rest: &[String]) -> Result<(), String> {
    let usage = "Usage: hangar-sync playtest start|stop|run [CODE|FILE] [--players N] [--port N] [--timeout S]";
    let Some((action, rest)) = rest.split_first() else { return Err(usage.into()) };
    let args = Args::parse(rest, &["--port", "--players", "--timeout"], &[])?;
    let players = args.number("--players")?.unwrap_or(1);
    let code = match (action.as_str(), args.positional.first()) {
        ("start" | "stop" | "run", None) => None,
        ("run", Some(arg)) => Some(luau_source(arg)?),
        _ => return Err(usage.into()),
    };
    let session = Session::open(args.port()?)?;
    match action.as_str() {
        "start" => {
            let started = session.call(&Playtest::Start { players })?;
            println!("Playtest running, {}", who_plays(players));
            started.unverified.iter().for_each(|note| eprintln!("{note}"));
            Ok(())
        }
        "stop" => {
            session.call(&Playtest::Stop)?;
            println!("Playtest stopped");
            Ok(())
        }
        _ => playtest_run(&session, code, players, args.number("--timeout")?),
    }
}

/// "solo", "with 3 players".
fn who_plays(players: u8) -> String {
    match players {
        0 => "the server only".into(),
        1 => "solo".into(),
        players => format!("with {players} players"),
    }
}

/// One playtest from start to stop: start it, wait for its players to spawn, run `code` in its
/// server, stop it whatever happened, then print how it went, its Output and the code's result.
/// Fails when it does not start or stop, or the code fails; a game that ends the playtest itself
/// is fine.
fn playtest_run(session: &Session, code: Option<String>, players: u8, timeout: Option<u64>) -> Result<(), String> {
    let newest = session.call(&ReadOutput { limit: Some(1), ..ReadOutput::default() })?.lines;
    let mark = newest.last().map_or(0, |line| line.seq);
    if let Err(error) = session.call(&Playtest::Start { players }) {
        // One that got going after all ends too, but never one that was running already.
        if !error.starts_with("A playtest already runs") {
            let _ = session.call(&Playtest::Stop);
        }
        return Err(error);
    }
    if players > 0 {
        // A bridge too old to say when players spawn answers at once, and the code runs anyway.
        let args = json!({ "count": players, "timeout": PLAYER_WAIT });
        let _ = session.call(&StudioCall { tool: StudioTool::Players, args, context: LuauContext::Server });
    }
    let result = code
        .map(|code| session.call(&RunLuau { code, context: LuauContext::Server, player: None, game: false, timeout }));
    std::thread::sleep(OUTPUT_SETTLE);
    let stopped = match session.call(&Playtest::Stop) {
        Ok(_) => Ok(format!("Played {}, then stopped", who_plays(players))),
        // StudioTestService:EndTest, as a test runner calls it.
        Err(error) if error.starts_with("No playtest is running") => {
            Ok(format!("Played {}; the game ended the playtest itself", who_plays(players)))
        }
        Err(error) => Err(format!("The playtest did not stop: {error}")),
    };
    if let Ok(played) = &stopped {
        println!("{played}");
    }
    print_output(session, mark)?;
    let code = result.map_or(Ok(()), |result| result.and_then(ran));
    match stopped {
        Err(error) if code.is_ok() => Err(error),
        Err(error) => {
            eprintln!("hangar-sync: {error}");
            code
        }
        Ok(_) => code,
    }
}

/// Prints the Output after `mark`, oldest first, each line tagged with where it was printed and
/// warnings and errors marked. Lines other plugins printed are left out.
fn print_output(session: &Session, mut mark: u64) -> Result<(), String> {
    loop {
        let read = ReadOutput { after: Some(mark), limit: Some(500), oldest: true, ..ReadOutput::default() };
        let lines = session.call(&read)?.lines;
        let Some(last) = lines.last() else { return Ok(()) };
        mark = last.seq;
        lines.iter().filter(|line| !line.plugin).for_each(|line| println!("{}", output_line(line)));
    }
}

/// "[server] warning: Infinite yield possible".
fn output_line(line: &OutputLine) -> String {
    let context = match line.context {
        LuauContext::Edit => "edit",
        LuauContext::Server => "server",
        LuauContext::Client => "client",
    };
    let level = match line.level {
        Level::Output => "",
        Level::Info => "info: ",
        Level::Warning => "warning: ",
        Level::Error => "error: ",
    };
    format!("[{context}] {level}{}", line.text)
}

/// Write what a place or model file holds that the project's files do not, as Keep Studio writes a
/// Studio's version (see `Tree::syncback`), journaled where `serve` journals this project; with
/// `--dry-run`, list what it would write and write nothing. A project that does not load cleanly
/// is refused: what it fails to read would look missing, and its files be written over.
fn syncback(args: Args) -> Result<(), String> {
    let (folder, file) = args.project()?;
    let input = args.values.get("--input").ok_or("syncback needs --input FILE (.rbxl, .rbxlx, .rbxm or .rbxmx)")?;
    let dry_run = args.switches.contains("--dry-run");
    let (dom, place) = read_syncback_input(Path::new(input))?;
    let project_file = folder.join(&file);
    let mut tree = Tree::open_as(&project_file, hangar_dialect(&folder))?;
    let errors = tree.errors();
    if !errors.is_empty() {
        let lines: Vec<String> = errors.iter().map(|e| format!("  {}: {}", e.path.display(), e.message)).collect();
        return Err(format!("{file} does not load cleanly; fix these first:\n{}", lines.join("\n")));
    }
    let journal = match dry_run {
        true => None,
        false => Some(journal_folder(&server_dir()?, &TargetId::place(&project_info(&project_file)?.name), &folder)),
    };
    let report = tree.syncback(&dom, place, journal.as_deref(), dry_run)?;
    if report.differences == 0 {
        println!("The files already hold {input}; nothing to write");
        return Ok(());
    }
    for change in &report.files {
        let path = change.path.strip_prefix(&folder).unwrap_or(&change.path).display();
        let what = match (&change.action, dry_run) {
            (FileAction::Wrote, false) => "Wrote",
            (FileAction::Wrote, true) => "Would write",
            (FileAction::Created, false) => "Created",
            (FileAction::Created, true) => "Would create",
            (FileAction::Deleted, false) => "Deleted",
            (FileAction::Deleted, true) => "Would delete",
            (FileAction::Moved { .. }, false) => "Moved to",
            (FileAction::Moved { .. }, true) => "Would move to",
        };
        println!("{what} {path}");
    }
    for skipped in &report.skipped {
        println!("Skipped {}: {}", skipped.instance, skipped.reason);
    }
    let (files, differences) = (report.files.len(), report.differences);
    match &journal {
        None => println!("{differences} differences; {files} files would change. Nothing was written."),
        Some(journal) => {
            println!("{differences} differences; {files} files changed. Earlier versions are in {}", journal.display())
        }
    }
    if report.failed {
        return Err("some files could not be written; run syncback again once they can be".into());
    }
    Ok(())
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
        assert!(tree.errors().is_empty(), "{:?}", tree.errors());
        assert!(!tree.build(Format::Rbxl).unwrap().is_empty());
        assert!(tree.sourcemap(true).to_string().contains("\"Baseplate\""), "something to stand on");
        assert_eq!(project_info(&folder.join("default.project.json")).unwrap().name, "MyGame");
        assert!(init(folder.clone()).is_err());
        let file = folder.join("default.project.json");
        assert_eq!(init(file.clone()), Err(format!("{} is a file, not a folder", file.display())));
    }

    /// A new project with a model file that does not parse.
    fn broken_project(dir: &Path) -> PathBuf {
        let folder = dir.join("MyGame");
        init(folder.clone()).unwrap();
        std::fs::write(folder.join("src/shared/Data.model.json"), "{").unwrap();
        folder
    }

    #[test]
    fn a_file_error_fails_the_build_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let folder = broken_project(dir.path());
        let project = folder.join("default.project.json");
        let out = dir.path().join("build").join("MyGame.rbxl");
        let error = write_build(&Tree::open(&project).unwrap(), &folder, &out, Format::Rbxl).unwrap_err();
        assert!(error.contains("not built: 1 file error\n  src/shared/Data.model.json: "), "{error}");
        assert!(!out.exists());
        std::fs::remove_file(folder.join("src/shared/Data.model.json")).unwrap();
        write_build(&Tree::open(&project).unwrap(), &folder, &out, Format::Rbxl).unwrap();
        assert!(out.is_file() && !out.with_extension("rbxl.partial").exists());
    }

    #[test]
    fn a_sourcemap_with_a_file_error_is_still_written_but_fails() {
        let dir = tempfile::tempdir().unwrap();
        let folder = broken_project(dir.path());
        let map = dir.path().join("sourcemap.json");
        let values = HashMap::from([("--output".to_string(), map.to_string_lossy().into_owned())]);
        let args = Args { positional: vec![folder.to_string_lossy().into_owned()], values, ..Args::default() };
        let error = sourcemap(args).unwrap_err();
        assert!(error.contains("src/shared/Data.model.json: "), "{error}");
        let written: Value = serde_json::from_slice(&std::fs::read(&map).unwrap()).unwrap();
        assert_eq!(written["className"], "DataModel");
    }

    #[test]
    fn a_plugin_build_stays_in_the_plugins_folder() {
        let args = |name: &str| Args { values: HashMap::from([("--plugin".into(), name.into())]), ..Args::default() };
        for outside in ["../MyPlugin.rbxm", "Tools/MyPlugin.rbxm", "/MyPlugin.rbxm"] {
            assert!(build_output(&args(outside)).unwrap_err().contains("takes a file name"), "{outside}");
        }
        assert!(build_output(&args("MyPlugin.rbxl")).unwrap_err().contains("an .rbxm or .rbxmx"));
    }

    #[test]
    fn run_takes_a_file_or_code() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Check.luau");
        std::fs::write(&file, "return game.PlaceId").unwrap();
        assert_eq!(luau_source(&file.to_string_lossy()).unwrap(), "return game.PlaceId");
        assert_eq!(luau_source("print(workspace.Gravity)").unwrap(), "print(workspace.Gravity)");
        let missing = dir.path().join("Missing.luau").to_string_lossy().into_owned();
        assert_eq!(luau_source(&missing), Err(format!("{missing}: no such file")), "a typo is not run as code");
    }

    #[test]
    fn an_absolute_sourcemap_names_full_paths_down_the_tree() {
        let map = json!({"name": "MyGame", "filePaths": ["default.project.json"], "children": [
            {"name": "Shared", "filePaths": ["src/shared/init.luau", "../packages/x.luau"]}]});
        let map = absolute_paths(map, Path::new("C:/Work/MyGame"));
        // Compared as paths, whatever separator the system writes.
        let path = |value: &Value| PathBuf::from(value.as_str().unwrap());
        assert_eq!(path(&map["filePaths"][0]), PathBuf::from("C:/Work/MyGame/default.project.json"));
        let shared = &map["children"][0]["filePaths"];
        assert_eq!(path(&shared[0]), PathBuf::from("C:/Work/MyGame/src/shared/init.luau"));
        assert_eq!(path(&shared[1]), PathBuf::from("C:/Work/packages/x.luau"));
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
        let cli = Cli {
            target: None,
            name: "MyGame".into(),
            places: PlaceRules::default(),
            refused: Mutex::default(),
            open_scripts: false,
        };
        let error = listen(&Server::new(dir.path().to_path_buf(), cli), port, None).unwrap_err();
        assert!(error.starts_with(&format!("Port {port} is taken")), "{error}");
    }

    /// A fake app at a control file of its own, answering `request` to a publish.
    fn app(request: ActionReply) -> (tempfile::TempDir, Arc<hangar_control::fake::Fake>, ControlServer, Session) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        let fake = Arc::new(hangar_control::fake::Fake { request, ..Default::default() });
        let notifier = hangar_control::Notifier::default();
        let server = ControlServer::start_at(fake.clone(), notifier, path.clone(), Duration::from_millis(50)).unwrap();
        let session = Session::with(Client::new(path), "closed".into()).unwrap();
        (dir, fake, server, session)
    }

    #[test]
    fn upload_publishes_through_the_app_waiting_for_the_users_answer() {
        let pending = ActionReply::Pending { approval: hangar_control::ApprovalId(1) };
        let (_dir, fake, _server, session) = app(pending);
        let decide = {
            let fake = Arc::clone(&fake);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                let done = ActionReply::Done { env: Env::Test, result: json!({"version": 7}) };
                *fake.decided.lock().unwrap() = Some(done);
            })
        };
        let mut asked = 0;
        let published = publish(&session, "Lobby", None, VersionType::Saved, || asked += 1);
        decide.join().unwrap();
        assert_eq!(published, Ok((Env::Test, json!({"version": 7}))));
        assert_eq!(asked, 1, "said once, however long it waits");
        let calls = fake.calls.lock().unwrap();
        let request = calls.iter().find(|call| call[0] == "request").unwrap();
        assert_eq!(request[2]["action"], "publish");
        assert_eq!(request[2]["params"], json!({"place": "Lobby", "version_type": "saved", "replace": true}));
    }

    #[test]
    fn upload_says_why_the_app_refused() {
        let denied = ActionReply::Denied { reason: "This game's rule denies Publish places on live.".into() };
        let (_dir, _fake, _server, session) = app(denied);
        let refused = publish(&session, "Lobby", Some(Env::Live), VersionType::Published, || {});
        assert_eq!(refused, Err("This game's rule denies Publish places on live.".into()));
    }
}

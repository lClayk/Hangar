//! Hangar MCP: a Roblox Studio MCP server over stdio (newline-delimited JSON-RPC), one process per
//! agent session. It works with whatever owns Studio's bridge port (see `session`): the Hangar app
//! (every tool: tasks, lanes, Open Cloud through the user's rules, skills, Studio and sync), a
//! `hangar-sync serve` (Studio and sync tools), or nothing, in which case it hosts the bridge itself
//! (Studio tools). Studio connects through Hangar's bridge plugin, which `HangarMCP plugin install`
//! puts in Studio's Plugins folder. No key ever reaches this process.

// The cloud tool's params schema is one large json! literal.
#![recursion_limit = "256"]

mod assets;
mod check;
mod docs;
mod download;
mod proxy;
mod rpc;
mod session;
mod studio;
mod studio_skills;
mod tools;

use std::process::ExitCode;

use hangar_server::{BRIDGE_PORT, plugin};

const HELP: &str = "\
Hangar MCP: Roblox Studio tools for coding agents, over MCP (stdio)

Usage:
  HangarMCP [--port N]     Serve MCP on stdin and stdout. Add this line to your agent's MCP settings.
  HangarMCP plugin install Install the Hangar plugin into Studio (then restart Studio)

  It uses the Hangar app or hangar-sync serve when one owns the bridge port (34881, or --port or
  HANGAR_BRIDGE_PORT), and else hosts the port itself. In Studio, click Hangar in the Plugins tab,
  then Connect with the same port.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let port = match args.as_slice() {
        [] => std::env::var("HANGAR_BRIDGE_PORT").ok().and_then(|port| port.parse().ok()).unwrap_or(BRIDGE_PORT),
        ["--port", port] => match port.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => return fail(&format!("{port} is not a port")),
        },
        ["plugin", "install"] => return install_plugin(),
        ["-V" | "--version"] => {
            println!("HangarMCP {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let session = session::Session::new(port, cwd);
    rpc::serve(std::io::stdin().lock(), std::io::stdout(), &session, || {
        // Ending the session drops a bridge this process hosts, which removes its control file.
        let _ = session.end();
        proxy::end();
        std::process::exit(0);
    });
    ExitCode::SUCCESS
}

fn install_plugin() -> ExitCode {
    let installed =
        plugin::plugins_dir().ok_or("Studio has no plugins folder on this system".to_string()).and_then(|plugins| {
            let data = hangar_core::data_dir().ok_or("No data folder found; set HANGAR_DATA_DIR")?;
            plugin::install_bridge(&plugins, &data)
        });
    match installed {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error),
    }
}

fn fail(error: &str) -> ExitCode {
    eprintln!("HangarMCP: {error}");
    ExitCode::FAILURE
}

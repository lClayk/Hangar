//! HangarMCP: one agent session's MCP server, speaking newline-delimited JSON-RPC over stdio.
//!
//! The user adds it to their agent's MCP client (Codex, Claude Code, ...); each process the client
//! starts is one session. At `initialize` it registers with the running Hangar host over the control
//! API (`hangar-control`), giving the client's name and version and its working directory, which the
//! host matches to a workspace. Every tool is a call to the host, which owns all state and decisions;
//! no key ever reaches this process. When the host names an outside Studio MCP, it runs that as a
//! child process and offers its tools under a prefix, reporting each call to the host. Closing stdin
//! ends the session and stops that child.

mod proxy;
mod rpc;
mod session;
mod tools;

fn main() {
    let cwd = std::env::current_dir().unwrap_or_default();
    let session = session::Session::new(hangar_control::Client::locate(), cwd, proxy::Proxy::spawn);
    rpc::serve(std::io::stdin().lock(), std::io::stdout(), &session);
}

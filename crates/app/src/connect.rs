//! Connect an agent (Settings > Agents): adds Hangar MCP to Claude Code and Codex by running their
//! own CLIs, and tells from their config files whether it is there and points at this Hangar's
//! HangarMCP.exe. Claude Code gets it in user scope, so it works in every folder; Codex's servers
//! are always global, and Hangar's entry gets longer timeouts written in. Nothing here polls: the
//! window reads the state when the page opens.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli;

/// The name Hangar's server has in each client's config.
const NAME: &str = "hangar";
/// Node-based CLIs can take a while to start the first time.
const LIMIT: Duration = Duration::from_secs(60);
/// Codex gives a server 10 s to start and a tool call 60 s, less than starting Hangar or opening a
/// Studio can take, so Hangar's entry gets these (seconds) unless it sets its own.
const CODEX_TIMEOUTS: [(&str, u32); 2] = [("startup_timeout_sec", 60), ("tool_timeout_sec", 900)];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Client {
    ClaudeCode,
    Codex,
}

impl Client {
    pub const ALL: [Client; 2] = [Client::ClaudeCode, Client::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::Codex => "Codex",
        }
    }

    /// The command its CLI installs on PATH.
    pub fn cli(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude",
            Client::Codex => "codex",
        }
    }

    /// Where to get it, for the CLI not found state.
    pub fn home(self) -> &'static str {
        match self {
            Client::ClaudeCode => "https://github.com/anthropics/claude-code",
            Client::Codex => "https://github.com/openai/codex",
        }
    }

    fn add_args(self, server: &Path) -> Vec<String> {
        let server = server.display().to_string();
        let args: &[&str] = match self {
            Client::ClaudeCode => &["mcp", "add", "--scope", "user", NAME, "--"],
            Client::Codex => &["mcp", "add", NAME, "--"],
        };
        args.iter().map(|a| a.to_string()).chain([server]).collect()
    }

    fn remove_args(self) -> &'static [&'static str] {
        match self {
            Client::ClaudeCode => &["mcp", "remove", "--scope", "user", NAME],
            Client::Codex => &["mcp", "remove", NAME],
        }
    }

    /// The add line, for running it elsewhere.
    pub fn command_line(self, server: &Path) -> String {
        let args = self.add_args(server);
        let (path, flags) = args.split_last().expect("add has arguments");
        format!("{} {} \"{path}\"", self.cli(), flags.join(" "))
    }

    /// The config file that holds its user-wide MCP servers, honoring its home override.
    fn config(self) -> Option<PathBuf> {
        let home = || std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        match self {
            Client::ClaudeCode => match std::env::var_os("CLAUDE_CONFIG_DIR") {
                Some(dir) => Some(PathBuf::from(dir).join(".claude.json")),
                None => Some(home()?.join(".claude.json")),
            },
            Client::Codex => match std::env::var_os("CODEX_HOME") {
                Some(dir) => Some(PathBuf::from(dir).join("config.toml")),
                None => Some(home()?.join(".codex").join("config.toml")),
            },
        }
    }
}

/// Whether a client has Hangar MCP.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Hookup {
    /// Its CLI is not on PATH.
    Missing,
    NotAdded,
    /// Added, pointing at this HangarMCP.exe.
    Added,
    /// Added, pointing at another one (this path), as after Hangar moved.
    Elsewhere(String),
}

/// What Connect an agent does for a client: Add, Update (remove, then add), or Remove.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hook {
    Add,
    Update,
    Remove,
}

impl Hook {
    pub fn label(self) -> &'static str {
        match self {
            Hook::Add => "Add",
            Hook::Update => "Update",
            Hook::Remove => "Remove",
        }
    }

    /// The button's label while it runs.
    pub fn running(self) -> &'static str {
        match self {
            Hook::Add => "Adding",
            Hook::Update => "Updating",
            Hook::Remove => "Removing",
        }
    }

    /// Runs it, blocking until the CLI finishes.
    pub fn run(self, client: Client, server: &Path) -> Result<(), String> {
        match self {
            Hook::Add => add(client, server),
            Hook::Update => remove(client).and_then(|()| add(client, server)),
            Hook::Remove => remove(client),
        }
    }
}

/// One client's row in the window.
#[derive(Default)]
pub struct Row {
    /// None until read, and when its config could not be read (`error` says why).
    pub hookup: Option<Hookup>,
    /// What is running for it now.
    pub busy: Option<Hook>,
    /// The last failure, in one line.
    pub error: Option<String>,
}

/// This Hangar's HangarMCP.exe (HangarMCP on macOS), beside the running exe.
pub fn server() -> PathBuf {
    let name = format!("HangarMCP{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&name)))
        .unwrap_or_else(|| PathBuf::from(&name))
}

/// What to do when HangarMCP is not beside Hangar: Explorer runs an exe opened inside a ZIP from a
/// temp folder, alone.
pub const EXTRACT: &str = "Extract the whole ZIP first, then run Hangar from that folder.";

/// Whether HangarMCP is beside the running Hangar. When it is not, nothing may point at this exe:
/// not Start with Windows, not an agent's MCP config.
pub fn extracted() -> bool {
    server().is_file()
}

/// Where `client` stands against `server` (this Hangar's HangarMCP.exe). Reads its config file.
pub fn hookup(client: Client, server: &Path) -> Result<Hookup, String> {
    if cli::on_path(client.cli()).is_none() {
        return Ok(Hookup::Missing);
    }
    let Some(config) = client.config() else { return Ok(Hookup::NotAdded) };
    let text = match std::fs::read(&config) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Hookup::NotAdded),
        Err(error) => return Err(format!("Could not read {}: {error}", config.display())),
    };
    let command = match client {
        Client::ClaudeCode => claude_command(&text),
        Client::Codex => codex_command(&text),
    }
    .map_err(|error| format!("Could not read {}: {error}", config.display()))?;
    Ok(match command {
        None => Hookup::NotAdded,
        Some(command) if same_path(&command, &server.display().to_string()) => Hookup::Added,
        Some(command) => Hookup::Elsewhere(command),
    })
}

/// The command of Hangar's server among Claude Code's user-scope servers (`~/.claude.json`).
fn claude_command(json: &str) -> Result<Option<String>, String> {
    let config: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok(config.pointer(&format!("/mcpServers/{NAME}/command")).and_then(|c| c.as_str()).map(String::from))
}

/// The command of Hangar's server in Codex's `config.toml` (`[mcp_servers.hangar]`).
fn codex_command(text: &str) -> Result<Option<String>, String> {
    let config: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_string())?;
    let server = config.get("mcp_servers").and_then(|s| s.get(NAME));
    Ok(server.and_then(|s| s.get("command")).and_then(|c| c.as_str()).map(String::from))
}

/// Whether two Windows paths name the same file: case, slash direction, quotes and `\\?\` aside.
fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let p = p.trim().trim_matches('"').replace('/', "\\");
        p.strip_prefix(r"\\?\").unwrap_or(&p).trim_end_matches('\\').to_lowercase()
    };
    norm(a) == norm(b)
}

fn add(client: Client, server: &Path) -> Result<(), String> {
    if !server.is_file() {
        return Err(EXTRACT.into());
    }
    let args = client.add_args(server);
    run(client, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    match client {
        Client::Codex => give_codex_time(),
        Client::ClaudeCode => Ok(()),
    }
}

/// Writes the `CODEX_TIMEOUTS` Codex's entry for Hangar lacks into its config (see `codex_timeouts`).
fn give_codex_time() -> Result<(), String> {
    let Some(config) = Client::Codex.config() else { return Ok(()) };
    let text = std::fs::read(&config).ok().and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default();
    match codex_timeouts(&text) {
        Some(text) => std::fs::write(&config, text).map_err(|e| format!("Could not write {}: {e}", config.display())),
        None => Ok(()),
    }
}

/// Codex's `config.toml` with `CODEX_TIMEOUTS` the Hangar entry lacks written under its table's
/// header, as `codex mcp add` writes it; None when it has them all or no such table.
fn codex_timeouts(text: &str) -> Option<String> {
    let config: toml::Table = text.parse().ok()?;
    let server = config.get("mcp_servers")?.get(NAME)?;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let missing = CODEX_TIMEOUTS.iter().filter(|(key, _)| server.get(*key).is_none());
    let lines: String = missing.map(|(key, seconds)| format!("{key} = {seconds}{newline}")).collect();
    let header = format!("[mcp_servers.{NAME}]{newline}");
    let at = text.find(header.as_str())? + header.len();
    (!lines.is_empty()).then(|| format!("{}{lines}{}", &text[..at], &text[at..]))
}

fn remove(client: Client) -> Result<(), String> {
    run(client, client.remove_args())
}

fn run(client: Client, args: &[&str]) -> Result<(), String> {
    let cli = cli::on_path(client.cli()).ok_or_else(|| format!("{} is not installed", client.label()))?;
    let out = cli::run(&cli, args, LIMIT)?;
    if out.ok { Ok(()) } else { Err(out.message()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_name_the_server_command() {
        let claude = r#"{"numStartups": 3, "mcpServers": {"other": {"command": "x"},
            "hangar": {"type": "stdio", "command": "C:\\Apps\\Hangar\\HangarMCP.exe", "args": []}},
            "projects": {"C:/work": {"mcpServers": {"hangar": {"command": "D:\\old\\HangarMCP.exe"}}}}}"#;
        assert_eq!(claude_command(claude).unwrap().as_deref(), Some(r"C:\Apps\Hangar\HangarMCP.exe"));
        // A project-scope entry is not the user-wide one.
        assert_eq!(claude_command(r#"{"projects": {"a": {"mcpServers": {"hangar": {"command": "x"}}}}}"#), Ok(None));
        assert!(claude_command("{not json").is_err());

        let codex = "model = \"o3\"\n\n[mcp_servers.other]\ncommand = 'x'\n\n[mcp_servers.hangar]\ncommand = \
                     'C:\\Apps\\Hangar\\HangarMCP.exe'\n\n[mcp_servers.hangar.env]\nA = \"1\"\n";
        assert_eq!(codex_command(codex).unwrap().as_deref(), Some(r"C:\Apps\Hangar\HangarMCP.exe"));
        let basic = "[mcp_servers.hangar]\ncommand = \"C:\\\\Apps\\\\HangarMCP.exe\"\n";
        assert_eq!(codex_command(basic).unwrap().as_deref(), Some(r"C:\Apps\HangarMCP.exe"));
        assert_eq!(codex_command("[mcp_servers.other]\ncommand = 'x'\n"), Ok(None));
    }

    #[test]
    fn codex_gets_time_to_start_hangar_and_open_studio() {
        let added = "model = \"o3\"\r\n\r\n[mcp_servers.hangar]\r\ncommand = 'x'\r\ntool_timeout_sec = 30\r\n";
        let timed = codex_timeouts(added).unwrap();
        let header = "[mcp_servers.hangar]\r\nstartup_timeout_sec = 60\r\ncommand = 'x'\r\ntool_timeout_sec = 30\r\n";
        assert_eq!(timed, format!("model = \"o3\"\r\n\r\n{header}"), "a timeout the user set stays");
        assert_eq!(codex_timeouts(&timed), None);
        assert_eq!(codex_timeouts("[mcp_servers.other]\ncommand = 'x'\n"), None);
    }

    #[test]
    fn paths_compare_like_windows() {
        assert!(same_path(r"C:\Apps\Hangar\HangarMCP.exe", r"c:/apps/hangar/hangarmcp.exe"));
        assert!(same_path(r#""C:\Apps\HangarMCP.exe""#, r"\\?\C:\Apps\HangarMCP.exe"));
        assert!(!same_path(r"C:\Apps\HangarMCP.exe", r"D:\Apps\HangarMCP.exe"));
    }

    #[test]
    fn the_add_line_scopes_claude_to_the_user() {
        let server = Path::new(r"C:\Code & Tools\HangarMCP.exe");
        assert_eq!(
            Client::ClaudeCode.command_line(server),
            r#"claude mcp add --scope user hangar -- "C:\Code & Tools\HangarMCP.exe""#
        );
        assert_eq!(Client::Codex.command_line(server), r#"codex mcp add hangar -- "C:\Code & Tools\HangarMCP.exe""#);
    }
}

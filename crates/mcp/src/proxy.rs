//! An outside Studio MCP run as a child process. Its tools are offered under a prefix and calls to
//! them are forwarded over its stdio.

use std::io::{self, BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use hangar_control::StudioMcp;
use serde_json::{Value, json};

/// Starting may install the MCP first (npx and the like).
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// The agent's own client times out long calls first.
const CALL_TIMEOUT: Duration = Duration::from_secs(600);

pub struct Proxy {
    prefix: String,
    /// The child's tool specs, renamed with the prefix.
    tools: Vec<Value>,
    /// One call at a time: replies are matched by id, and anything else the child sends is skipped.
    link: Mutex<Link>,
    child: Option<Child>,
}

struct Link {
    input: Box<dyn Write + Send>,
    messages: Receiver<Value>,
    last_id: u64,
}

impl Proxy {
    /// Runs the MCP's command line without a console window and lists its tools.
    pub fn spawn(mcp: &StudioMcp) -> io::Result<Proxy> {
        let mut command = Command::new(&mcp.program);
        command.args(&mcp.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("No stdio for the outside Studio MCP"));
        };
        Proxy::start(&mcp.name, BufReader::new(output), input, Some(child))
    }

    /// Initializes the MCP behind `output` and `input` and lists its tools. `child` is killed when
    /// the proxy drops.
    pub fn start(
        name: &str,
        output: impl BufRead + Send + 'static,
        input: impl Write + Send + 'static,
        child: Option<Child>,
    ) -> io::Result<Proxy> {
        let (send, messages) = mpsc::channel();
        thread::spawn(move || {
            for line in output.split(b'\n') {
                let Ok(line) = line else { break };
                if let Ok(message) = serde_json::from_slice::<Value>(&line)
                    && send.send(message).is_err()
                {
                    break;
                }
            }
        });
        let link = Mutex::new(Link { input: Box::new(input), messages, last_id: 0 });
        // On failure the proxy drops here, killing the child.
        let mut proxy = Proxy { prefix: prefix(name), tools: Vec::new(), link, child };
        let client = json!({"name": "hangar", "version": env!("CARGO_PKG_VERSION")});
        let init = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client});
        proxy.request("initialize", init, START_TIMEOUT).map_err(io::Error::other)?;
        proxy.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        let mut cursor: Option<String> = None;
        loop {
            let params = cursor.map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let page = proxy.request("tools/list", params, START_TIMEOUT).map_err(io::Error::other)?;
            for tool in page.get("tools").and_then(Value::as_array).into_iter().flatten() {
                let (Some(name), Value::Object(mut tool)) = (tool.get("name").and_then(Value::as_str), tool.clone())
                else {
                    continue;
                };
                tool.insert("name".into(), json!(format!("{}{name}", proxy.prefix)));
                proxy.tools.push(Value::Object(tool));
            }
            cursor = page.get("nextCursor").and_then(Value::as_str).map(String::from);
            if cursor.is_none() {
                return Ok(proxy);
            }
        }
    }

    pub fn tools(&self) -> &[Value] {
        &self.tools
    }

    /// The outside MCP's own name for `name`, when `name` is one of its prefixed tools.
    pub fn tool<'a>(&self, name: &'a str) -> Option<&'a str> {
        let tool = name.strip_prefix(&self.prefix)?;
        self.tools.iter().any(|spec| spec["name"] == name).then_some(tool)
    }

    /// Forwards a tools/call and returns its result as the outside MCP gave it.
    pub fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        self.request("tools/call", json!({"name": tool, "arguments": arguments}), CALL_TIMEOUT)
    }

    fn send(&self, message: &Value) -> io::Result<()> {
        let mut link = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        writeln!(link.input, "{message}").and_then(|()| link.input.flush())
    }

    /// Sends a request and waits for its reply. Requests the child makes meanwhile are refused so
    /// it never waits on us; notifications and late replies to timed-out calls are skipped.
    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let gone = || "The outside Studio MCP exited".to_string();
        let mut link = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        link.last_id += 1;
        let id = json!(link.last_id);
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(link.input, "{request}").and_then(|()| link.input.flush()).map_err(|_| gone())?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let message = link.messages.recv_timeout(left).map_err(|error| match error {
                RecvTimeoutError::Timeout => format!("The outside Studio MCP did not answer {method} in time"),
                RecvTimeoutError::Disconnected => gone(),
            })?;
            if message.get("method").is_some() {
                if let Some(their_id) = message.get("id") {
                    let refusal = json!({"jsonrpc": "2.0", "id": their_id,
                        "error": {"code": -32601, "message": "Method not found"}});
                    writeln!(link.input, "{refusal}").and_then(|()| link.input.flush()).map_err(|_| gone())?;
                }
                continue;
            }
            if message.get("id") != Some(&id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(error.get("message").and_then(Value::as_str).unwrap_or("Unknown error").to_string());
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

impl Drop for Proxy {
    /// Closes the child's stdin so it (and anything it started) can exit on its own, then kills
    /// only that child.
    fn drop(&mut self) {
        self.link.get_mut().unwrap_or_else(PoisonError::into_inner).input = Box::new(io::sink());
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `<name>_`, with anything but ASCII letters and digits made `_`, so tool names stay valid.
pub(crate) fn prefix(name: &str) -> String {
    let clean: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    format!("{}_", if clean.is_empty() { "studio" } else { &clean })
}

/// A proxy to a tiny in-process MCP with one tool, echo, which answers with its call's params.
/// Before answering a call it sends a request and a notification the proxy must skip.
#[cfg(test)]
pub fn fake(mcp: &StudioMcp) -> io::Result<Proxy> {
    let (child_in, proxy_out) = io::pipe()?;
    let (proxy_in, mut child_out) = io::pipe()?;
    thread::spawn(move || {
        let mut send = |message: Value| writeln!(child_out, "{message}").and_then(|()| child_out.flush());
        for line in BufReader::new(child_in).lines() {
            let message: Value = serde_json::from_str(&line?).unwrap();
            let (Some(id), Some(method)) = (message.get("id"), message.get("method").and_then(Value::as_str)) else {
                continue;
            };
            let result = match method {
                "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}}),
                "tools/list" => json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}),
                _ => {
                    send(json!({"jsonrpc": "2.0", "id": "roots", "method": "roots/list"}))?;
                    send(json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}}))?;
                    json!({"content": [{"type": "text", "text": message["params"].to_string()}]})
                }
            };
            send(json!({"jsonrpc": "2.0", "id": id, "result": result}))?;
        }
        io::Result::Ok(())
    });
    Proxy::start(&mcp.name, BufReader::new(proxy_in), proxy_out, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_are_prefixed_and_calls_forwarded_under_their_own_name() {
        let mcp = StudioMcp { name: "Roblox Studio".into(), program: String::new(), args: Vec::new() };
        let proxy = fake(&mcp).unwrap();
        assert_eq!(proxy.tools()[0]["name"], "roblox_studio_echo");
        assert_eq!(proxy.tool("roblox_studio_echo"), Some("echo"));
        assert_eq!(proxy.tool("roblox_studio_other"), None);
        assert_eq!(proxy.tool("echo"), None);
        // The echo is compared parsed: key order depends on serde_json's preserve_order, which a
        // workspace build turns on through other crates.
        let echoed =
            |result: Value| serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap();
        let result = proxy.call("echo", json!({"x": 1})).unwrap();
        assert_eq!(echoed(result), json!({"name": "echo", "arguments": {"x": 1}}));
        // The skipped request and notification leave the next call's reply matched to it.
        assert_eq!(echoed(proxy.call("echo", json!({})).unwrap()), json!({"name": "echo", "arguments": {}}));
    }
}

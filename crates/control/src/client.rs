//! The agent side: blocking typed calls to a running host.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::protocol::{Call, SessionId};
use crate::{ControlError, bridge_control_path, control_path};

/// A live host's port accepts at once (the system completes the handshake), while Windows takes
/// 2 s to refuse a connection to a port nothing listens on, as after a host crashed.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub enum ClientError {
    /// No control.json, or nothing answers at its port: Hangar is closed.
    NotRunning,
    /// control.json is unreadable, or the host broke off or sent something that is not a reply.
    Unreachable(String),
    /// The host took the call but did not answer within its `Call::timeout`: it may still run.
    TimedOut(Duration),
    /// The host refused the call.
    Refused(ControlError),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotRunning => {
                f.write_str("Hangar is not running. Ask the user to open Hangar, then try again.")
            }
            ClientError::Unreachable(message) => write!(f, "Could not reach Hangar: {message}"),
            ClientError::TimedOut(limit) => write!(
                f,
                "Hangar did not answer within {} s. The call may still finish there, so check what it did before \
                 trying it again.",
                limit.as_secs()
            ),
            ClientError::Refused(error) => f.write_str(&error.message),
        }
    }
}

impl std::error::Error for ClientError {}

/// Calls the host recorded in a control.json. It is read on every call, so a host that restarted
/// on a new port is found again.
#[derive(Clone)]
pub struct Client {
    path: Option<PathBuf>,
}

impl Client {
    /// The client for Hangar's own control.json ([`control_path`]).
    pub fn locate() -> Client {
        Client { path: control_path() }
    }

    pub fn new(path: PathBuf) -> Client {
        Client { path: Some(path) }
    }

    /// The client for whichever host owns Studio's bridge port `port`: hangar-sync serve's
    /// control file, else the app's when it owns that port. None when no control file names it;
    /// one left by a host that crashed answers `NotRunning`.
    pub fn for_bridge(port: u16) -> Option<Client> {
        let own = bridge_control_path(port)?;
        if own.is_file() {
            return Some(Client::new(own));
        }
        let app = control_path()?;
        let info: Value = serde_json::from_slice(&std::fs::read(&app).ok()?).ok()?;
        (info.get("bridge").and_then(Value::as_u64) == Some(u64::from(port))).then(|| Client::new(app))
    }

    /// Sends `call` for `session` (None only for `register`), as the owner this thread runs as
    /// (`crate::owner`), and waits up to its `Call::timeout`.
    pub fn call<C: Call>(&self, session: Option<SessionId>, call: &C) -> Result<C::Reply, ClientError> {
        let path = self.path.as_ref().ok_or(ClientError::NotRunning)?;
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(ClientError::NotRunning),
            Err(error) => return Err(ClientError::Unreachable(error.to_string())),
        };
        let info: Value = serde_json::from_slice(&data).map_err(|error| ClientError::Unreachable(error.to_string()))?;
        let port = info.get("port").and_then(Value::as_u64).and_then(|port| u16::try_from(port).ok());
        let (Some(port), Some(token)) = (port, info.get("token").and_then(Value::as_str)) else {
            return Err(ClientError::Unreachable("control.json has no port and token".into()));
        };
        let envelope = Envelope { op: C::OP, session, owner: crate::owner(), args: call };
        let body = serde_json::to_vec(&envelope).map_err(|error| ClientError::Unreachable(error.to_string()))?;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|error| match error.kind() {
            io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut => ClientError::NotRunning,
            _ => ClientError::Unreachable(error.to_string()),
        })?;
        let (status, reply) = post(stream, port, token, &body, call.timeout()).map_err(|error| match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => ClientError::TimedOut(call.timeout()),
            _ => ClientError::Unreachable(error.to_string()),
        })?;
        if (200..300).contains(&status) {
            return serde_json::from_slice(&reply).map_err(|error| ClientError::Unreachable(error.to_string()));
        }
        let message = serde_json::from_slice::<Value>(&reply)
            .ok()
            .and_then(|reply| Some(reply.get("error")?.as_str()?.to_string()))
            .unwrap_or_else(|| format!("HTTP {status}"));
        Err(ClientError::Refused(ControlError::new(message, status)))
    }
}

/// A call as it goes on the wire (see `protocol`), serialized straight from the call, so a large one
/// (a model file, long Luau) is not copied into a `Value` first.
#[derive(Serialize)]
struct Envelope<'a, C> {
    op: &'static str,
    session: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    args: &'a C,
}

/// One `POST /call` on `stream`, connected to 127.0.0.1:`port`; the server closes the connection
/// after its reply.
fn post(stream: TcpStream, port: u16, token: &str, body: &[u8], timeout: Duration) -> io::Result<(u16, Vec<u8>)> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.set_nodelay(true)?;
    let head = format!(
        "POST /call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut message = head.into_bytes();
    message.extend_from_slice(body);
    (&stream).write_all(&message)?;
    let mut response = Vec::new();
    (&stream).read_to_end(&mut response)?;

    let bad = || io::Error::new(io::ErrorKind::InvalidData, "Not an HTTP reply");
    let split = response.windows(4).position(|window| window == b"\r\n\r\n").ok_or_else(bad)?;
    let head = String::from_utf8_lossy(&response[..split]);
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).ok_or_else(bad)?;
    Ok((status, response.split_off(split + 4)))
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Slow;

    impl Call for Slow {
        const OP: &'static str = "slow";
        const TIMEOUT: Duration = Duration::from_millis(200);
        type Reply = Value;
    }

    #[test]
    fn a_call_the_host_never_answers_times_out_saying_so() {
        // A host that takes the call and never answers, as one stuck on Studio does.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let held = std::thread::spawn(move || listener.accept().map(|(stream, _)| stream));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.json");
        std::fs::write(&path, json!({"port": port, "token": "t"}).to_string()).unwrap();
        let error = Client::new(path).call(Some(SessionId(1)), &Slow).unwrap_err();
        assert!(matches!(error, ClientError::TimedOut(limit) if limit == Slow::TIMEOUT), "{error}");
        assert!(error.to_string().starts_with("Hangar did not answer within"), "{error}");
        drop(held.join());
    }
}

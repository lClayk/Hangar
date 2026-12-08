//! Luau execution in a place's server, headless.
//! Docs: create.roblox.com/docs/cloud/reference/features/luau-execution
//! (Cloud_CreateLuauExecutionSessionTask, Cloud_GetLuauExecutionSessionTask,
//! Cloud_ListLuauExecutionSessionTaskLogs).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::http::Method;

use crate::client::{Error, enc};
use crate::{ApiKey, Client};

/// Roblox's default script timeout when none is given, and the longest it takes.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
/// Extra time the task may spend queued before we stop polling.
const QUEUE_ALLOWANCE: Duration = Duration::from_secs(120);
/// The failure code of a task Hangar stopped following before it finished: it may still run.
pub const STILL_RUNNING: &str = "STILL_RUNNING";

/// A script once Roblox took it: what it returned, or why it failed, plus everything it printed;
/// None when Roblox's logs could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct LuauRun {
    pub result: Result<Vec<Value>, LuauFailure>,
    pub logs: Option<Vec<String>>,
}

/// Roblox's failure code (`SCRIPT_ERROR`, `DEADLINE_EXCEEDED`, `OUTPUT_SIZE_LIMIT_EXCEEDED`,
/// `INTERNAL_ERROR`, or `CANCELLED`), or [`STILL_RUNNING`], and message.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LuauFailure {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Serialize)]
struct CreateTask<'a> {
    script: &'a str,
    timeout: String,
}

#[derive(Deserialize)]
struct Task {
    path: String,
    #[serde(default)]
    state: String,
    error: Option<LuauFailure>,
    output: Option<Output>,
}

#[derive(Deserialize)]
struct Output {
    #[serde(default)]
    results: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Logs {
    #[serde(default)]
    luau_execution_session_task_logs: Vec<LogChunk>,
}

#[derive(Deserialize)]
struct LogChunk {
    #[serde(default)]
    messages: Vec<String>,
}

impl Client {
    /// Runs `script` in a place (its latest version, or `version`) and waits for it to finish.
    /// `timeout` is the script's own limit, 1 s to 5 min; Roblox defaults to 5 minutes. Once
    /// Roblox took the task this never fails, since the script may have changed things: a task
    /// it lost track of is [`STILL_RUNNING`], and logs it could not read are None.
    pub fn run_luau(
        &self,
        key: &ApiKey,
        universe_id: u64,
        place_id: u64,
        version: Option<u64>,
        script: &str,
        timeout: Option<Duration>,
    ) -> Result<LuauRun, Error> {
        let timeout = timeout.unwrap_or(DEFAULT_TIMEOUT).clamp(Duration::from_secs(1), DEFAULT_TIMEOUT);
        let mut path = format!("/cloud/v2/universes/{universe_id}/places/{place_id}");
        if let Some(version) = version {
            path.push_str(&format!("/versions/{version}"));
        }
        path.push_str("/luau-execution-session-tasks");
        let body = CreateTask { script, timeout: format!("{}s", timeout.as_secs()) };
        let created: Task = self.send_json(key, Method::POST, &path, &body)?;

        // The task's own path (`universes/../tasks/..`) is where its state and logs live.
        let task_path = format!("/cloud/v2/{}", created.path.split('/').map(enc).collect::<Vec<_>>().join("/"));
        let task = self.poll(timeout + QUEUE_ALLOWANCE, || {
            let task: Task = self.get(key, &task_path)?;
            Ok(matches!(task.state.as_str(), "COMPLETE" | "FAILED" | "CANCELLED").then_some(task))
        });
        let task = match task {
            Ok(task) => task,
            Err(error) => {
                let message = format!(
                    "Hangar stopped following task {} ({error}). It may still run, and what it changes sticks.",
                    created.path
                );
                return Ok(LuauRun { result: Err(LuauFailure { code: STILL_RUNNING.into(), message }), logs: None });
            }
        };

        let logs: Option<Logs> = self.get(key, &format!("{task_path}/logs?maxPageSize=10000")).ok();
        let logs = logs.map(|l| l.luau_execution_session_task_logs.into_iter().flat_map(|c| c.messages).collect());
        let result = match task.state.as_str() {
            "COMPLETE" => Ok(task.output.map(|output| output.results).unwrap_or_default()),
            "CANCELLED" => Err(LuauFailure { code: "CANCELLED".into(), message: "The task was cancelled".into() }),
            _ => Err(task.error.unwrap_or(LuauFailure { code: "UNKNOWN".into(), message: String::new() })),
        };
        Ok(LuauRun { result, logs })
    }
}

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

/// A finished script: what it returned, or why it failed, plus everything it printed.
#[derive(Debug, Clone, PartialEq)]
pub struct LuauRun {
    pub result: Result<Vec<Value>, LuauFailure>,
    pub logs: Vec<String>,
}

/// Roblox's failure code (`SCRIPT_ERROR`, `DEADLINE_EXCEEDED`, `OUTPUT_SIZE_LIMIT_EXCEEDED`,
/// `INTERNAL_ERROR`, or `CANCELLED`) and message.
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
    /// `timeout` is the script's own limit, 1 s to 5 min; Roblox defaults to 5 minutes.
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
        })?;

        let logs: Logs = self.get(key, &format!("{task_path}/logs?maxPageSize=10000"))?;
        let logs = logs.luau_execution_session_task_logs.into_iter().flat_map(|chunk| chunk.messages).collect();
        let result = match task.state.as_str() {
            "COMPLETE" => Ok(task.output.map(|output| output.results).unwrap_or_default()),
            "CANCELLED" => Err(LuauFailure { code: "CANCELLED".into(), message: "The task was cancelled".into() }),
            _ => Err(task.error.unwrap_or(LuauFailure { code: "UNKNOWN".into(), message: String::new() })),
        };
        Ok(LuauRun { result, logs })
    }
}

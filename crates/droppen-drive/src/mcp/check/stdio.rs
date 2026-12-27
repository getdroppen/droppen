//! Local `stdio` MCP server connectivity check: process-group lifecycle,
//! bounded line-delimited JSON-RPC I/O, and streaming stderr redaction.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};

use super::super::store::{McpServer, McpServerCheck, McpServerCheckState, MAX_HEADER_VALUE};
use super::{
    extract_jsonrpc_by_id, initialize_request, initialized_notification, parse_initialize_response, parse_tools_response, ready_check,
    tools_list_request, JsonRpc, MAX_RESPONSE_BYTES,
};

/// Maximum stderr bytes retained from a stdio server check.
pub(super) const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Longest stderr line kept raw while it is still arriving (see [`StderrTail`]).
pub(super) const STDERR_REDACT_WINDOW: usize = MAX_STDERR_BYTES + MAX_HEADER_VALUE;
/// How long a stdio server's process group gets between `SIGTERM` and `SIGKILL`.
const STDIO_STOP_GRACE: Duration = Duration::from_millis(200);
/// Maximum JSON-RPC lines read from a stdio server before giving up.
const MAX_STDIO_LINES: usize = 64;

pub(super) async fn check_stdio(
    server: &McpServer,
    home: &std::path::Path,
    timeout: Duration,
    redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
) -> McpServerCheck {
    let env = clean_env(server.env.iter().map(|var| (var.key.as_str(), var.value.as_str())));
    let Some(resolved) = resolve_on_path(&server.command, &env) else {
        return McpServerCheck::ended(
            McpServerCheckState::Unreachable,
            Some(redact(&format!("executable \"{}\" was not found on PATH", server.command))),
        );
    };

    let mut command = Command::new(&resolved);
    command
        .args(&server.args)
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Isolate the stdio server in its own process group so wrapper scripts
    // (`sh -c`, `npx`, `uvx`) and all their grandchildren are terminated cleanly
    // on completion or timeout.
    #[cfg(unix)]
    command.process_group(0);
    apply_env(&mut command, &env);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return McpServerCheck::ended(
                McpServerCheckState::Failed,
                Some(redact(&format!("cannot start MCP server: {error}"))),
            );
        }
    };
    let child_pid = child.id();
    // Declared after `child`, so dropped before it: a check its caller gave up
    // on ends mid-await, and `kill_on_drop` reaches only the group's leader.
    let mut group = GroupGuard(child_pid);

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let mut tail = StderrTail::new(Arc::clone(&redact));
    let mut stderr_task = tokio::spawn(async move {
        let mut reader = stderr;
        let mut chunk = [0u8; 1024];
        while let Ok(n) = reader.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            tail.push(&chunk[..n]);
        }
        tail.finish()
    });

    let deadline = tokio::time::Instant::now() + timeout;
    let mut lines = BufReader::new(stdout);

    let outcome: Result<McpServerCheck, (McpServerCheckState, String)> = async {
        write_stdio_json(&mut stdin, &initialize_request(), deadline).await?;
        let init_msg = read_stdio_jsonrpc(&mut lines, 1, deadline).await?;
        let init = parse_initialize_response(&init_msg, redact.as_ref()).map_err(|check| {
            (
                check.state,
                check.error.0.unwrap_or_else(|| "MCP initialize failed".to_string()),
            )
        })?;

        write_stdio_json(&mut stdin, &initialized_notification(), deadline).await?;
        write_stdio_json(&mut stdin, &tools_list_request(), deadline).await?;
        let tools_msg = read_stdio_jsonrpc(&mut lines, 2, deadline).await?;
        let (count, names) = parse_tools_response(&tools_msg, redact.as_ref()).map_err(|check| {
            (
                check.state,
                check.error.0.unwrap_or_else(|| "MCP tools/list failed".to_string()),
            )
        })?;
        Ok(ready_check(init, count, names))
    }
    .await;

    // Close stdin, then stop the whole process group so a wrapper's children
    // (`sh -c`, `npx`, `uvx`) never outlive the check as orphans.
    drop(stdin);
    if outcome.is_ok() {
        let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
    }
    #[cfg(unix)]
    if let Some(pid) = child_pid {
        droppen_base::procs::stop_group(pid, STDIO_STOP_GRACE).await;
    }
    group.0 = None;
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;

    // Join the stderr task; if something outside the group still holds the
    // pipe past 1 s, abort it and wait for the abort so no task is left behind.
    let stderr_tail = match tokio::time::timeout(Duration::from_secs(1), &mut stderr_task).await {
        Ok(Ok(tail)) => tail,
        Ok(Err(_)) => String::new(),
        Err(_) => {
            stderr_task.abort();
            let _ = stderr_task.await;
            String::new()
        }
    };

    match outcome {
        Ok(check) => check,
        Err((state, base_error)) => {
            let full = if stderr_tail.is_empty() {
                redact(&base_error)
            } else {
                redact(&format!("{base_error}\nstderr: {stderr_tail}"))
            };
            McpServerCheck::ended(state, Some(full))
        }
    }
}

/// Kills a check's process group if the check ends before stopping it itself.
struct GroupGuard(Option<u32>);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.take() {
            droppen_base::procs::kill_group(pid);
        }
    }
}

/// The redacted tail of a stdio server's stderr, bounded while it streams.
///
/// Nothing is dropped before it is redacted, so a cut never leaves a readable
/// piece of a secret behind. Complete lines are redacted as they arrive and
/// only then trimmed to the last [`MAX_STDERR_BYTES`]; the line still arriving
/// stays raw until its newline. No stored secret spans a newline (header
/// values, env values and URLs are single-line), and neither does a `sk-…`
/// key the pattern layer catches, so each is redacted whole. A single line
/// longer than [`STDERR_REDACT_WINDOW`] is settled at its last whitespace; a
/// run that long with no whitespace in it is left out whole, the rest of its
/// line included, and [`LONG_RUN_OMITTED`] said in its place, so no piece of a
/// value in it is kept: not even of one with spaces in it (a passphrase) that
/// starts in the run and goes on past it. Settling at a whitespace can still
/// cut such a value in two, each half redacted on its own; that boundary is
/// in the module docs.
pub(super) struct StderrTail {
    redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// Redacted text, trimmed to [`MAX_STDERR_BYTES`] after each settle.
    settled: String,
    /// Raw bytes since the last settle: whole lines, then the one arriving.
    pending: Vec<u8>,
    /// Index of the last newline in `pending`, if any.
    last_newline: Option<usize>,
    /// Dropping the rest of a line whose run was too long to keep.
    skipping: bool,
}

/// What a stderr tail says in place of a run with no whitespace too long to keep.
pub(super) const LONG_RUN_OMITTED: &str = "[long line omitted]";

impl StderrTail {
    pub(super) fn new(redact: Arc<dyn Fn(&str) -> String + Send + Sync>) -> Self {
        Self {
            redact,
            settled: String::new(),
            pending: Vec::new(),
            last_newline: None,
            skipping: false,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        let bytes = if self.skipping {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(at) => {
                    self.skipping = false;
                    &bytes[at..]
                }
                None => return,
            }
        } else {
            bytes
        };
        if let Some(newline) = bytes.iter().rposition(|&b| b == b'\n') {
            self.last_newline = Some(self.pending.len() + newline);
        }
        self.pending.extend_from_slice(bytes);
        if self.pending.len() <= MAX_STDERR_BYTES {
            return;
        }
        let split = match self.last_newline {
            Some(newline) => newline + 1,
            None if self.pending.len() > STDERR_REDACT_WINDOW => match self.pending.iter().rposition(u8::is_ascii_whitespace) {
                Some(space) => space + 1,
                None => {
                    // Cut anywhere, a value in it would leave a piece behind.
                    self.pending.clear();
                    self.settled.push_str(LONG_RUN_OMITTED);
                    self.settled = trim_tail_utf8(&self.settled, MAX_STDERR_BYTES);
                    self.skipping = true;
                    return;
                }
            },
            None => return,
        };
        self.last_newline = None;
        let rest = self.pending.split_off(split);
        let lines = std::mem::replace(&mut self.pending, rest);
        self.settled.push_str(&(self.redact)(&String::from_utf8_lossy(&lines)));
        self.settled = trim_tail_utf8(&self.settled, MAX_STDERR_BYTES);
    }

    pub(super) fn finish(mut self) -> String {
        let last = std::mem::take(&mut self.pending);
        self.settled.push_str(&(self.redact)(&String::from_utf8_lossy(&last)));
        trim_tail_utf8(&self.settled, MAX_STDERR_BYTES).trim().to_string()
    }
}

/// Keep the trailing at-most `max_bytes` of `text` on a valid UTF-8 boundary.
fn trim_tail_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

async fn write_stdio_json(
    stdin: &mut tokio::process::ChildStdin,
    payload: &JsonRpc,
    deadline: tokio::time::Instant,
) -> Result<(), (McpServerCheckState, String)> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err((McpServerCheckState::Unreachable, "MCP server check timed out".into()));
    }
    let mut line = serde_json::to_string(payload).map_err(|e| (McpServerCheckState::Failed, e.to_string()))?;
    line.push('\n');
    tokio::time::timeout(remaining, async {
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await
    })
    .await
    .map_err(|_| (McpServerCheckState::Unreachable, "MCP server check timed out".into()))?
    .map_err(|error| (McpServerCheckState::Failed, format!("cannot write to MCP server stdin: {error}")))
}

async fn read_stdio_jsonrpc(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    expected_id: i64,
    deadline: tokio::time::Instant,
) -> Result<Value, (McpServerCheckState, String)> {
    for _ in 0..MAX_STDIO_LINES {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err((McpServerCheckState::Unreachable, "MCP server check timed out".into()));
        }
        let mut line = String::new();
        let read = {
            let mut limited = (&mut *reader).take((MAX_RESPONSE_BYTES + 1) as u64);
            tokio::time::timeout(remaining, limited.read_line(&mut line))
                .await
                .map_err(|_| (McpServerCheckState::Unreachable, "MCP server check timed out".into()))?
                .map_err(|error| (McpServerCheckState::Failed, format!("cannot read MCP server stdout: {error}")))?
        };
        if read == 0 {
            return Err((
                McpServerCheckState::Failed,
                "MCP server exited before answering JSON-RPC request".into(),
            ));
        }
        if line.len() > MAX_RESPONSE_BYTES {
            return Err((
                McpServerCheckState::ProtocolError,
                "MCP server stdout line exceeded maximum size".into(),
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            return Err((
                McpServerCheckState::ProtocolError,
                "MCP server wrote non-JSON output to stdout".into(),
            ));
        };
        if let Some(matched) = extract_jsonrpc_by_id(value, expected_id) {
            return Ok(matched);
        }
    }
    Err((
        McpServerCheckState::ProtocolError,
        "MCP server sent too many messages without answering request".into(),
    ))
}

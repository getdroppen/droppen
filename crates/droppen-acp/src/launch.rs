//! Shared ACP child-process launcher and graceful shutdown helpers.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use droppen_base::process_env::{apply_env, resolve_on_path, Env};
use droppen_provider::InjectError;

use crate::client::{Client, FsGuard};
use crate::conn::Conn;
use crate::runtime::{Process, StderrTail};

/// A started ACP child process with its JSON-RPC connection and stderr tail.
pub struct StartedAcp {
    /// Live child process handle (killed on drop).
    pub process: Process,
    /// Rolling stderr capture for error diagnostics.
    pub stderr: StderrTail,
    /// ACP client handler attached to this connection.
    pub client: Arc<Client>,
    /// Active JSON-RPC connection over stdin/stdout.
    pub conn: Conn,
}

impl StartedAcp {
    /// Stop a child process that did not get as far as a driver, quietly.
    pub async fn end(mut self) {
        self.client.kill_all();
        self.process.kill().await;
    }

    /// Stop a child process that failed before a driver adopted it, appending
    /// its settled stderr tail and running `redact` on the final message.
    pub async fn fail(mut self, label: &str, reason: String, redact: impl Fn(&str) -> String) -> InjectError {
        self.client.kill_all();
        self.process.kill().await;
        let tail = self.stderr.settled().await;
        let said = if tail.is_empty() { reason } else { format!("{reason}\n{tail}") };
        InjectError::message(redact(&format!("cannot start {label}: {said}")))
    }

    /// Politely close the connection and wait up to `grace` for the process to exit.
    pub async fn shutdown(mut self, grace: Duration) {
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(grace).await;
    }

    /// Open a throwaway session in `workdir` to read what options, models, and
    /// modes the agent advertises, then close the session and shut the child
    /// down cleanly. On timeout or open failure, kills the child and returns
    /// an error including its redacted stderr tail.
    pub async fn probe_options(
        mut self,
        workdir: &Path,
        open_timeout: Duration,
        close_grace: Duration,
        label: &str,
        redact: impl Fn(&str) -> String,
    ) -> Result<crate::option_cache::Offered, InjectError> {
        // Only answers are read: discard unsolicited session updates.
        self.conn.events.close();
        let opened = match tokio::time::timeout(open_timeout, self.conn.open(None, workdir, Vec::new(), Vec::new(), open_timeout)).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(error)) => return Err(self.fail(label, error.to_string(), redact).await),
            Err(_) => return Err(self.fail(label, format!("{label} did not open a session in time"), redact).await),
        };
        let _ = tokio::time::timeout(close_grace, self.conn.close_session(&opened.id)).await;
        self.shutdown(close_grace).await;
        Ok(crate::option_cache::Offered {
            options: opened.options,
            available_models: opened.available_models,
            modes: opened.modes,
            found_nothing: None,
        })
    }
}

/// Parameters for launching one ACP agent process over stdio.
pub struct LaunchSpec<'a> {
    /// Display name used in error messages (e.g., agent name or `"Antigravity"`).
    pub label: &'a str,
    /// Executable name or path to resolve on `PATH`.
    pub program: &'a str,
    /// Arguments passed to the executable.
    pub args: &'a [String],
    /// Working directory for the spawned process.
    pub workdir: &'a Path,
    /// Primary environment (checked first when resolving `program`).
    pub base_env: Env,
    /// Optional fallback environment (e.g. with augmented search `PATH`).
    pub fallback_env: Option<Env>,
    /// Error message returned when `program` is missing from both `PATH`s;
    /// if `None`, attempts to spawn `program` directly and surfaces the OS error.
    pub not_found_error: Option<&'a str>,
    /// Optional install hint appended to spawn failure messages.
    pub install_hint: Option<&'a str>,
    /// What the agent's file requests may reach ([`FsGuard`]).
    pub guard: FsGuard,
}

/// Resolve and spawn an ACP child process, wiring its stdio to [`Conn`] and [`StderrTail`].
pub async fn launch_acp(spec: LaunchSpec<'_>) -> Result<StartedAcp, InjectError> {
    let trimmed = spec.program.trim();
    if trimmed.is_empty() {
        let suffix = spec.install_hint.map(|h| format!(". {h}")).unwrap_or_default();
        return Err(InjectError::message(format!("{} has no executable{suffix}", spec.label)));
    }
    let (resolved, env) = match resolve_on_path(trimmed, &spec.base_env) {
        Some(path) => (path, spec.base_env),
        None => match spec.fallback_env {
            Some(fallback) => match resolve_on_path(trimmed, &fallback) {
                Some(path) => (path, fallback),
                None => {
                    if let Some(msg) = spec.not_found_error {
                        return Err(InjectError::message(msg.to_string()));
                    }
                    (trimmed.into(), spec.base_env)
                }
            },
            None => {
                if let Some(msg) = spec.not_found_error {
                    return Err(InjectError::message(msg.to_string()));
                }
                (trimmed.into(), spec.base_env)
            }
        },
    };

    let mut command = tokio::process::Command::new(&resolved);
    command
        .args(spec.args)
        .current_dir(spec.workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    apply_env(&mut command, &env);

    let mut child = command.spawn().map_err(|error| {
        let suffix = spec.install_hint.map(|h| format!(". {h}")).unwrap_or_default();
        InjectError::message(format!("cannot start {} ({trimmed}): {error}{suffix}", spec.label))
    })?;
    let stdin = child.stdin.take().ok_or_else(|| InjectError::Internal("ACP stdin missing".into()))?;
    let stdout = child.stdout.take().ok_or_else(|| InjectError::Internal("ACP stdout missing".into()))?;
    let stderr = child.stderr.take().ok_or_else(|| InjectError::Internal("ACP stderr missing".into()))?;

    let stderr = StderrTail::follow(stderr);
    let client = Client::new(spec.workdir.to_path_buf(), env, spec.guard);
    let conn = Conn::start(stdin, stdout, client.clone()).await?;
    Ok(StartedAcp {
        process: Process::new(child),
        stderr,
        client,
        conn,
    })
}

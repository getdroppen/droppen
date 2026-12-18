//! Spawning embedded app instances, readiness probing, and child supervision.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gotcha::axum::body::Body;
use gotcha::axum::http::{Request, StatusCode};
use tokio::process::Command;
use tokio::sync::oneshot;

use droppen_base::process_env::{self, Env};

use super::{
    app_env, extensions_dir, spawn_error, AppError, AppInfo, AppType, Occupant, Registry, COMMAND, HEALTH, HEALTH_CAP, LOG_CAP, LOG_TAIL, READY_POLL,
    READY_PROBE_TIMEOUT, READY_TIMEOUT, REAP_AFTER,
};

impl Registry {
    /// Start an app and wait for it to answer.
    pub async fn create_app(self: &Arc<Self>, kind: AppType) -> Result<AppInfo, AppError> {
        // One arm today; `match` rather than `let` so a second `AppType` cannot
        // be added without this deciding what to run for it.
        let AppType::Vscode = kind;
        // Looked up before a port is reserved or a directory made, on the very
        // `PATH` the spawn below is handed: a program that is not there is the
        // usual way for this to fail, and this is what lets the answer say so
        // rather than "No such file or directory". Asked on every create, not
        // once at boot, so an editor installed while the server runs works on
        // the next click with no restart.
        let env = app_env();
        if process_env::resolve_on_path(kind.program(), &env).is_none() {
            tracing::warn!(
                program = kind.program(),
                path = env.get("PATH").map_or("", String::as_str),
                "cannot start an app: its program is not on the PATH apps are started with"
            );
            return Err(AppError::Missing(kind));
        }
        let (info, port, exited) = self.reserve(kind)?;
        match self.launch(&info, port, exited, &env).await {
            Ok(()) => Ok(info),
            Err(error) => {
                // A launch that failed *after* the spawn may still have a
                // process attached — a `code-server` that came up too slowly is
                // the everyday case — so this is the full stop, not a forget.
                self.close_app(&info.id).await;
                Err(error)
            }
        }
    }

    /// Spawn the child with `env` and wait for `/healthz`, leaving the instance
    /// listed.
    async fn launch(self: &Arc<Self>, info: &AppInfo, port: u16, exited: Arc<AtomicBool>, env: &Env) -> Result<(), AppError> {
        let user_data_dir = self.app_dir(&info.id);
        tokio::fs::create_dir_all(&user_data_dir).await.map_err(|error| {
            tracing::warn!(%error, dir = %user_data_dir.display(), "cannot create the app's state directory");
            AppError::opaque()
        })?;

        let mut command = Command::new(COMMAND);
        command.args([
            "--bind-addr".into(),
            format!("127.0.0.1:{port}"),
            "--auth".into(),
            "none".into(),
            "--disable-telemetry".into(),
            "--disable-update-check".into(),
            "--disable-workspace-trust".into(),
            "--user-data-dir".into(),
            user_data_dir.to_string_lossy().into_owned(),
            "--extensions-dir".into(),
            extensions_dir(&self.home).to_string_lossy().into_owned(),
            self.home.to_string_lossy().into_owned(),
        ]);
        process_env::apply_env(&mut command, env);

        // Every flag below is what makes the app outlive this server.
        // `process_group(0)` takes it out of the server's group, so a `kill`
        // aimed at the server — or a shell signalling the whole group on
        // Ctrl-C — does not take the user's editor with it. `kill_on_drop`
        // keeps tokio from tidying it away when the handle goes. And the stdio
        // is a file, so nothing the app writes depends on a pipe this process
        // holds open: a piped stdout that nobody reads fills and stalls a chatty
        // `code-server`.
        let (out, err) = self.open_log(&info.id);
        command.stdin(std::process::Stdio::null());
        command.stdout(out);
        command.stderr(err);
        command.kill_on_drop(false);
        command.process_group(0);

        let child = command.spawn().map_err(|error| spawn_error(info.kind, &error))?;
        self.attach_pid(&info.id, child.id());

        let (exit_tx, exit_rx) = oneshot::channel::<Option<i32>>();
        tokio::spawn(supervise(child, exited, exit_tx, Arc::clone(self), info.id.clone(), user_data_dir));

        let log = self.log_path(&info.id);
        tokio::select! {
            ready = self.wait_ready(port) => ready,
            code = exit_rx => {
                let code = code.ok().flatten().map_or("null".to_string(), |code| code.to_string());
                Err(AppError::new(format!("{COMMAND} exited early (code {code}): {}", log_tail(&log))))
            }
        }
    }

    /// The two stdio handles an app's log file is opened as.
    ///
    /// Both ends of the same freshly truncated file — the id is a uuid, so
    /// there is never anything there worth keeping — falling back to `/dev/null`
    /// rather than failing the launch, because a missing log costs debugging
    /// information and a refused launch costs the user their editor.
    fn open_log(&self, id: &str) -> (std::process::Stdio, std::process::Stdio) {
        let path = self.log_path(id);
        let opened = path
            .parent()
            .ok_or_else(|| std::io::Error::other("no parent"))
            .and_then(std::fs::create_dir_all)
            .and_then(|()| std::fs::File::create(&path))
            .and_then(|file| Ok((file.try_clone()?, file)));
        match opened {
            Ok((out, err)) => (out.into(), err.into()),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "cannot open the app log; its output goes nowhere");
                (std::process::Stdio::null(), std::process::Stdio::null())
            }
        }
    }

    /// Poll `/healthz` until it answers something that is not a server error.
    ///
    /// Deliberately laxer than [`Registry::occupant`], which asks about a port
    /// nobody vouches for. Here the process is this server's own child and is
    /// watched for exit at the same time, so the only open question is *when* it
    /// is up — not *whether* the thing on the port is the thing we started.
    async fn wait_ready(&self, port: u16) -> Result<(), AppError> {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        let uri = format!("http://127.0.0.1:{port}{HEALTH}");
        while tokio::time::Instant::now() < deadline {
            let request = Request::builder().uri(&uri).body(Body::empty());
            if let Ok(request) = request {
                if let Ok(Ok(response)) = tokio::time::timeout(READY_PROBE_TIMEOUT, self.client.request(request)).await {
                    if response.status().as_u16() < 500 {
                        return Ok(());
                    }
                }
            }
            tokio::time::sleep(READY_POLL).await;
        }
        Err(AppError::new("app did not become ready in time"))
    }

    /// What is listening on a loopback port a record points at.
    ///
    /// `code-server` answers `/healthz` with a JSON object
    /// (`{"status":"alive","lastHeartbeat":…}`). Requiring *an object* rather
    /// than those exact keys is the deliberate middle: it tells an editor apart
    /// from the unrelated services that plausibly hold a port in this range —
    /// which answer HTML, a `404`, or nothing at all — without making adoption
    /// break the day `code-server` renames a field. And when it is wrong it is
    /// wrong in the safe direction: an unrecognised answer means "leave it
    /// alone", never "kill it".
    pub(super) async fn occupant(&self, port: u16) -> Occupant {
        let uri = format!("http://127.0.0.1:{port}{HEALTH}");
        let Ok(request) = Request::builder().uri(&uri).body(Body::empty()) else {
            return Occupant::Foreign;
        };
        let response = match tokio::time::timeout(READY_PROBE_TIMEOUT, self.client.request(request)).await {
            Ok(Ok(response)) => response,
            // A refused connection is the one unambiguous answer: nothing holds
            // the port, so there is nothing to mistake for the app.
            Ok(Err(error)) if error.is_connect() => return Occupant::Nobody,
            // Anything else — a timeout, a socket that accepts and says
            // nothing, a protocol error — is *something*, and something that
            // will not answer is not an app of ours.
            _ => return Occupant::Foreign,
        };
        if response.status() != StatusCode::OK {
            return Occupant::Foreign;
        }
        let Ok(body) = gotcha::axum::body::to_bytes(Body::new(response.into_body()), HEALTH_CAP).await else {
            return Occupant::Foreign;
        };
        match serde_json::from_slice::<serde_json::Value>(&body) {
            Ok(serde_json::Value::Object(_)) => Occupant::Ours,
            _ => Occupant::Foreign,
        }
    }
}

/// Own the child until it exits, then announce it and tidy up after it.
pub(super) async fn supervise(
    mut child: tokio::process::Child,
    exited: Arc<AtomicBool>,
    exit: oneshot::Sender<Option<i32>>,
    registry: Arc<Registry>,
    id: String,
    user_data_dir: PathBuf,
) {
    let code = child.wait().await.ok().and_then(|status| status.code());
    exited.store(true, Ordering::SeqCst);
    // The record goes the moment the process does: a pid that has been reaped
    // is a pid the kernel may hand to somebody else.
    registry.refresh();
    // Nobody is listening once the instance is up; the failure path is.
    let _ = exit.send(code);
    tracing::info!(app = %id, ?code, "app exited");
    let _ = tokio::fs::remove_dir_all(&user_data_dir).await;
    tokio::time::sleep(REAP_AFTER).await;
    registry.forget(&id);
}

/// The last [`LOG_TAIL`] characters of an app's log, for the error that says why
/// it would not start.
pub(super) fn log_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    // Only the end of it: a `code-server` that logged for an hour before falling
    // over must not be read into memory to quote three hundred characters.
    if file.seek(SeekFrom::Start(length.saturating_sub(LOG_CAP as u64))).is_err() {
        return String::new();
    }
    let mut raw = Vec::new();
    if file.read_to_end(&mut raw).is_err() {
        return String::new();
    }
    // Lossy, and the seek above may well have landed mid-character: this is a
    // diagnostic quote, not a transcript.
    let text = String::from_utf8_lossy(&raw);
    let characters: Vec<char> = text.trim_end().chars().collect();
    characters[characters.len().saturating_sub(LOG_TAIL)..].iter().collect()
}

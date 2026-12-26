//! The Claude model list, asked of the CLI over its control protocol.
//!
//! The CLI does publish what *this account* may run, but not as a file: a
//! `claude` started in stream-json mode answers a `control_request` of subtype
//! `initialize` with, among other things, the models the picker in the CLI's own
//! UI offers. That is the only list on this machine that is account-scoped and
//! current — the static aliases in the parent module are a guess about tiers,
//! and the usage history remote-hand used to read for concrete ids is a file the
//! CLI no longer writes.
//!
//! Asking costs a CLI startup, so it is asked rarely: one probe per
//! [`MODELS_TTL`] **per config root**, concurrent callers share the one in
//! flight, and the last good answer outlives a failure. A request never pays for
//! more than one probe, and never waits at all once anything has been read.
//!
//! Per config root, because the answer is per *login*: a session bound to a
//! stored account runs under that account's root, and the models it is entitled
//! to are not the ones the user's own `~/.claude` is entitled to. Probing one
//! root and showing the answer to every session is how a picker offers a model
//! the session cannot run and hides one it can.
//!
//! # Security
//!
//! The same `initialize` response also carries an `account` object — the signed
//! in email, organisation and plan. None of it is read past the one `models`
//! lookup below: it is not stored, not logged, and not quoted in any error. The
//! probe's failure path says "the probe answered nothing", never *what* it
//! answered, for exactly that reason.
//!
//! # Stability
//!
//! The control protocol is the CLI's own, undocumented and unversioned, so this
//! is written to degrade rather than to trust: anything unexpected — a missing
//! key, an error subtype, a CLI that is not installed, one that never answers —
//! ends as `None` and the caller falls back to the alias list and reports
//! [`ModelListSource::Fallback`], which the picker already shows as a warning.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::{claude_fallback, ModelInfo, ModelListSource, CLAUDE_DEFAULT_EFFORT};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_base::process_env::{apply_env, claude_env};

/// A CLI that speaks stream-json on both sides, which is the only mode that
/// takes a control request — and the invocation the Agent SDK itself uses.
///
/// `--print` is **not** redundant here, however obviously a handshake that never
/// sends a prompt is not printing anything. It is what makes
/// `--no-session-persistence` apply at all: the CLI's own help says that flag
/// "only works with --print", and without it every probe leaves an empty
/// directory behind in `~/.claude/session-env/`. At one spawn per
/// [`MODELS_TTL`] per server that is ~100 directories a day, for ever. Measured,
/// not reasoned: without `--print` the count went up by one per probe, with it
/// by none, and the control response is identical either way.
const PROBE_ARGS: [&str; 7] = [
    "--print",
    "--no-session-persistence",
    "--output-format",
    "stream-json",
    "--verbose",
    "--input-format",
    "stream-json",
];
/// The one line written to the child. The id is arbitrary and only ever matched
/// by the CLI echoing it back, which this does not check: one request is in
/// flight, so the first control response is the answer to it.
const INITIALIZE: &str = r#"{"type":"control_request","request_id":"remote-hand-models","request":{"subtype":"initialize"}}"#;
/// How long the child gets to answer before it is killed.
///
/// The real CLI answers in ~300 ms, so this is generous by an order of
/// magnitude; it is a ceiling on the one request that finds the cache cold, not
/// a budget anything is expected to spend.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an answer — or a failure — is reused for.
///
/// The list changes when Anthropic ships a model or the account's plan changes,
/// neither of which is a thing a picker has to notice within the minute. Half an
/// hour is one CLI startup per browser session rather than one per page load.
pub const MODELS_TTL: Duration = Duration::from_secs(30 * 60);
/// A ceiling on what is read from the child before giving up, so a CLI that
/// streams something unexpected cannot grow this process's memory.
const MAX_PROBE_OUTPUT: u64 = 4 * 1024 * 1024;
/// The alias the CLI offers for "whatever this account should use by default".
const DEFAULT_ALIAS: &str = "default";

// ---------------------------------------------------------------- the protocol

/// The models named by one `control_response` line, or `None` when the line does
/// not carry any.
///
/// Both nestings are accepted: the live CLI wraps the payload as
/// `response.response`, and a flatter `response` is what the same message would
/// look like if that ever changed.
///
/// **Only `models` is read.** See the module's security note: the sibling
/// `account` object never leaves this function.
fn control_response_models(msg: &Value) -> Option<Vec<ModelInfo>> {
    let response = msg.get("response")?;
    // The CLI marks a refused request with a subtype; only a success carries a
    // payload, and an error's `error` string is not ours to quote.
    if response.get("subtype").and_then(Value::as_str).is_some_and(|kind| kind != "success") {
        return None;
    }
    let payload = response.get("response").unwrap_or(response);
    let rows: Vec<ModelInfo> = payload.get("models")?.as_array()?.iter().filter_map(model_row).collect();
    if rows.is_empty() {
        return None;
    }
    Some(drop_redundant_default(rows))
}

/// One published model as the picker takes it.
///
/// The **alias** is kept as the id, not the concrete model it currently resolves
/// to: `opus[1m]` tracks whatever the newest 1M-context opus is, and pinning the
/// resolved id here would freeze the picker to today's model until this cache
/// expired. The concrete id becomes the *label* instead, because reading which
/// model an alias currently means is the whole reason to ask the CLI at all.
fn model_row(entry: &Value) -> Option<ModelInfo> {
    let entry = entry.as_object()?;
    let id = entry.get("value").and_then(Value::as_str).filter(|value| !value.is_empty())?;
    let resolved = entry.get("resolvedModel").and_then(Value::as_str).filter(|resolved| !resolved.is_empty());
    let efforts = published_efforts(entry);
    // The protocol publishes no default rung, so this is the same one the static
    // list uses — and only where there is a ladder to pick it from.
    let default_effort = efforts
        .as_ref()
        .is_some_and(|ladder| !ladder.is_empty())
        .then(|| CLAUDE_DEFAULT_EFFORT.to_string());
    Some(ModelInfo {
        id: id.to_string(),
        label: Nullable(resolved.map(str::to_owned)),
        efforts: Nullable(efforts),
        default_effort: Nullable(default_effort),
    })
}

/// The effort ladder a published entry describes.
///
/// `[]` and `None` are different answers and the picker reads them differently:
/// `[]` hides the effort control outright, `None` means "this list says nothing"
/// and leaves the CLI's whole ladder on offer. So the empty list is only
/// returned where the payload *states* it — `supportsEffort: false`, or the
/// shape the haiku row actually has, which is neither key at all — and anything
/// ambiguous (an entry that claims efforts but names none) stays unknown.
fn published_efforts(entry: &serde_json::Map<String, Value>) -> Option<Vec<String>> {
    let listed = entry.get("supportedEffortLevels");
    if let Some(levels) = listed.and_then(Value::as_array) {
        let ladder: Vec<String> = levels.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        if !ladder.is_empty() {
            return Some(ladder);
        }
    }
    match entry.get("supportsEffort").and_then(Value::as_bool) {
        Some(false) => Some(Vec::new()),
        None if listed.is_none() => Some(Vec::new()),
        _ => None,
    }
}

/// Drop the `default` row when another row already names the same model.
///
/// The CLI lists `default` beside the alias it currently resolves to, which
/// under labels that *are* the resolved id is two rows reading
/// `claude-opus-5[1m]`. The named alias wins: it says which model it is, while
/// `default` only says the account has not chosen. A `default` that resolves to
/// something no other row names is kept — then it is the only way to reach that
/// model.
fn drop_redundant_default(rows: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let named: HashSet<&str> = rows
        .iter()
        .filter(|row| row.id != DEFAULT_ALIAS)
        .filter_map(|row| row.label.0.as_deref())
        .collect();
    let redundant: Vec<bool> = rows
        .iter()
        .map(|row| row.id == DEFAULT_ALIAS && row.label.0.as_deref().is_some_and(|label| named.contains(label)))
        .collect();
    rows.into_iter().zip(redundant).filter(|(_, drop)| !drop).map(|(row, _)| row).collect()
}

// ------------------------------------------------------------------- the probe

/// Start a `claude`, ask it once, and take the model list out of its answer.
///
/// `config_dir` `None` means the user's own login (whatever the CLI picks up by
/// itself); anything else is an account's probe directory, asked for exactly the
/// way [`crate::quota::ClaudeUsageProbeExt::claude_usage`] asks it — `CLAUDE_CONFIG_DIR` set
/// *and* the directory as the cwd, so the child adopts no project of the user's.
/// Without the variable the child falls back to `$HOME/.claude` and answers for
/// the wrong login, which is the whole bug this argument exists for.
///
/// `None` for every failure there is: no CLI, a CLI that will not start, one
/// that never answers, an answer that is not JSON, an answer with no models in
/// it. The caller's fallback is the same list a machine with no CLI at all gets,
/// so none of these need telling apart.
///
/// Every Claude config root — both an account's usage directory and the user's
/// own `~/.claude` (`config_dir: None`) — holds a rotating refresh token, and
/// this CLI is as able to refresh it as the quota probe is — two processes
/// doing so at once is how such a login gets revoked. So every probe takes the
/// login's machine-wide lock ([`droppen_accounts::quota::readings::ProbeLock`])
/// for as long as the child lives (including its graceful shutdown), and a
/// login somebody else is probing answers `None` rather than racing them for
/// the token.
async fn probe_claude_models(paths: &Paths, config_dir: Option<&Path>) -> (Option<Vec<ModelInfo>>, Option<JoinHandle<()>>) {
    probe_claude_models_with(Path::new("claude"), paths, config_dir).await
}

/// Inner body of [`probe_claude_models`], parameterised on `program` so unit
/// tests can drive a fake CLI directly without mutating process `PATH`.
///
/// Returns the parsed models as soon as the `control_response` arrives (or
/// `PROBE_TIMEOUT` elapses), together with a background handle that finishes
/// the child's graceful `EOF → SIGTERM → SIGKILL` shutdown while holding its
/// [`droppen_accounts::quota::readings::ProbeLock`] and draining stdout until
/// the process is reaped. Callers can publish the models immediately without
/// waiting out the shutdown grace period.
async fn probe_claude_models_with(program: &Path, paths: &Paths, config_dir: Option<&Path>) -> (Option<Vec<ModelInfo>>, Option<JoinHandle<()>>) {
    use droppen_accounts::quota::readings::{probe_lock_path, ProbeLock, UsageLogin};
    let lock_path = match config_dir {
        Some(dir) => probe_lock_path(dir),
        None => UsageLogin::Local
            .probe_target(paths)
            .map(|target| target.lock)
            .unwrap_or_else(|| paths.data_dir().join("local-usage.probe.lock")),
    };
    let lock = match ProbeLock::try_acquire(&lock_path) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            tracing::debug!("another process is probing this login; the picker keeps what it had");
            return (None, None);
        }
        Err(error) => {
            tracing::debug!(%error, "cannot take this login's probe lock; not probing it");
            return (None, None);
        }
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(PROBE_ARGS)
        .current_dir(config_dir.map(Path::to_path_buf).unwrap_or_else(|| paths.home.clone()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Nothing here reads stderr, and an unread pipe that fills would wedge
        // the child against a timeout instead of an answer.
        .stderr(Stdio::null())
        // Managed by `GracefulChild` so cancellation/drop runs EOF → SIGTERM →
        // SIGKILL instead of immediate SIGKILL.
        .kill_on_drop(false);
    // `claude_env` is what strips `CLAUDECODE` and the rest of the harness
    // variables. Without that the CLI refuses to start at all inside a Claude
    // session, which is exactly where a remote-hand server often runs. It also
    // strips the inherited `CLAUDE_CONFIG_DIR`, so an account's root has to be
    // put back explicitly — the same two-armed match the usage probe uses.
    let env = match config_dir {
        Some(dir) => claude_env([
            ("CLAUDE_CONFIG_DIR".to_string(), dir.to_string_lossy().into_owned()),
            ("TZ".to_string(), "UTC".to_string()),
        ]),
        None => claude_env([("TZ", "UTC")]),
    };
    apply_env(&mut command, &env);

    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, "no claude to ask for a model list");
            return (None, None);
        }
    };
    let mut guard = crate::probe_proc::GracefulChild::new(child, crate::probe_proc::EOF_GRACE, crate::probe_proc::TERM_GRACE);
    guard.hold_lock(lock);

    let (tx, rx) = oneshot::channel();
    if let Some(stdout) = guard.child_mut().stdout.take() {
        let drain = tokio::spawn(read_and_drain_stdout(stdout, tx));
        guard.keep_draining(drain.abort_handle());
    } else {
        drop(tx);
    }

    let asked = match guard.child_mut().stdin.take() {
        Some(stdin) => tokio::time::timeout(PROBE_TIMEOUT, ask(stdin, rx)).await.ok().flatten(),
        None => None,
    };
    // `ask` took and dropped `stdin` on the way out (sending EOF). Hand the
    // graceful exit window (EOF → SIGTERM → SIGKILL) off to a background task
    // that keeps draining stdout and keeps `ProbeLock` held until the child is
    // reaped, so the cold model picker gets its answer immediately.
    let shutdown = guard.terminate_in_background();
    if asked.is_none() {
        tracing::debug!("the claude model probe answered nothing; the picker falls back to the aliases");
    }
    (asked, Some(shutdown))
}

/// Write the one request and wait for the stdout reader to deliver the
/// `control_response`.
///
/// `stdin` is held for the whole wait rather than dropped after the write: a
/// CLI whose input closes may decide the conversation is over before it has
/// replied.
async fn ask(mut stdin: ChildStdin, rx: oneshot::Receiver<Option<Vec<ModelInfo>>>) -> Option<Vec<ModelInfo>> {
    stdin.write_all(INITIALIZE.as_bytes()).await.ok()?;
    stdin.write_all(b"\n").await.ok()?;
    stdin.flush().await.ok()?;
    rx.await.ok().flatten()
}

/// Parse stdout for the first `control_response` (within `MAX_PROBE_OUTPUT`),
/// then keep draining stdout to EOF so shutdown writes never hit `EPIPE`.
async fn read_and_drain_stdout(stdout: ChildStdout, tx: oneshot::Sender<Option<Vec<ModelInfo>>>) {
    let mut reader = BufReader::new(stdout);
    let mut tx = Some(tx);
    let mut read_bytes: u64 = 0;
    let mut line = String::new();

    while tx.is_some() && read_bytes < MAX_PROBE_OUTPUT {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                read_bytes = read_bytes.saturating_add(n as u64);
                let Ok(msg) = serde_json::from_str::<Value>(line.trim_end()) else {
                    continue;
                };
                if msg.get("type").and_then(Value::as_str) != Some("control_response") {
                    continue;
                }
                if let Some(sender) = tx.take() {
                    let _ = sender.send(control_response_models(&msg));
                }
            }
        }
    }
    // Signal completion if EOF or byte cap arrived before a control_response.
    if let Some(sender) = tx.take() {
        let _ = sender.send(None);
    }
    // Keep draining stdout until the child closes it on exit so graceful
    // shutdown writes never receive EPIPE.
    let mut discard = [0u8; 8192];
    while matches!(reader.read(&mut discard).await, Ok(n) if n > 0) {}
}

// ------------------------------------------------------------------- the cache

/// A probe that is already running; awaiting it is free.
type Pending = Shared<BoxFuture<'static, ()>>;

/// One reading, successful or not.
#[derive(Debug, Clone)]
struct CacheEntry {
    /// When the last attempt finished: this is what [`MODELS_TTL`] governs, so a
    /// CLI that fails costs one probe per TTL rather than one per request.
    at: Instant,
    /// The last list actually published, kept across a later failure.
    models: Option<Vec<ModelInfo>>,
}

/// The Claude model lists, cached for the process — one per config root.
///
/// Keyed by the config **directory**, exactly as [`droppen_accounts::quota::QuotaCache`] is
/// keyed, so each login gets its own list, its own TTL and its own in-flight
/// dedup. The key is a path and never a credential: see the module's security
/// note, and keep it that way.
///
/// The cost is one CLI startup per root per [`MODELS_TTL`] rather than one per
/// server, and only for roots something actually asks about — a root nobody
/// opens a picker for is never probed.
pub struct ClaudeModelCache {
    paths: Arc<Paths>,
    entries: Mutex<HashMap<String, CacheEntry>>,
    in_flight: Mutex<HashMap<String, Pending>>,
}

/// `None` is the user's own login; the same key [`droppen_accounts::quota`] spells `"local"`.
fn cache_key(config_dir: Option<&Path>) -> String {
    config_dir
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_else(|| "local".to_string())
}

impl ClaudeModelCache {
    /// An empty cache for one server instance.
    pub fn new(paths: Arc<Paths>) -> Self {
        Self {
            paths,
            entries: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
        }
    }

    /// The list to show for one config root, and where it came from.
    ///
    /// Only the very first call *for that root* can wait, and only for as long
    /// as [`PROBE_TIMEOUT`] allows: a cold cache that answered with the aliases
    /// would show `(latest)` guesses on the one page load the user is most
    /// likely to be looking at. Every call after that reads the cached list and
    /// lets an expired one refresh behind it.
    pub async fn models(self: &Arc<Self>, config_dir: Option<&Path>) -> (Vec<ModelInfo>, ModelListSource) {
        let key = cache_key(config_dir);
        let pending = self.refresh(config_dir);
        if !self.entries.lock().expect("claude model cache poisoned").contains_key(&key) {
            if let Some(pending) = pending {
                pending.await;
            }
        }
        let cached = self
            .entries
            .lock()
            .expect("claude model cache poisoned")
            .get(&key)
            .and_then(|entry| entry.models.clone());
        match cached {
            Some(models) if !models.is_empty() => (models, ModelListSource::Cache),
            _ => (claude_fallback(), ModelListSource::Fallback),
        }
    }

    /// The cached list for one config root, without starting a new CLI probe.
    ///
    /// If another caller already has a probe in flight for `config_dir`, waits
    /// at most `wait` for it to finish; otherwise returns immediately with
    /// whatever is already cached (`None` on a cold cache).
    pub(crate) async fn cached_models(&self, config_dir: Option<&Path>, wait: Duration) -> Option<Vec<ModelInfo>> {
        let key = cache_key(config_dir);
        let cached = {
            let entries = self.entries.lock().expect("claude model cache poisoned");
            entries.get(&key).and_then(|entry| entry.models.clone())
        };
        if let Some(models) = cached.filter(|models| !models.is_empty()) {
            return Some(models);
        }
        let pending = {
            let in_flight = self.in_flight.lock().expect("claude model probe poisoned");
            in_flight.get(&key).cloned()
        };
        if let Some(pending) = pending {
            let _ = tokio::time::timeout(wait, pending).await;
            let entries = self.entries.lock().expect("claude model cache poisoned");
            return entries
                .get(&key)
                .and_then(|entry| entry.models.clone())
                .filter(|models| !models.is_empty());
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn seed_for_test(&self, config_dir: Option<&Path>, models: Option<Vec<ModelInfo>>) {
        self.store(&cache_key(config_dir), models);
    }

    /// Start a probe when this root's reading has aged out, and hand back the
    /// run in flight so a caller can wait for it — or not.
    ///
    /// Concurrent callers collapse onto one child *per root*: N tabs opening the
    /// composer of one account at once is one CLI startup, not N.
    fn refresh(self: &Arc<Self>, config_dir: Option<&Path>) -> Option<Pending> {
        let key = cache_key(config_dir);
        if let Some(entry) = self.entries.lock().expect("claude model cache poisoned").get(&key) {
            if entry.at.elapsed() < MODELS_TTL {
                return None;
            }
        }
        let mut in_flight = self.in_flight.lock().expect("claude model probe poisoned");
        if let Some(running) = in_flight.get(&key) {
            return Some(running.clone());
        }

        let cache = self.clone();
        let dir: Option<PathBuf> = config_dir.map(Path::to_path_buf);
        let probe_key = key.clone();
        let pending: Pending = async move {
            let (models, _shutdown) = probe_claude_models(&cache.paths, dir.as_deref()).await;
            cache.store(&probe_key, models);
            cache.in_flight.lock().expect("claude model probe poisoned").remove(&probe_key);
        }
        .boxed()
        .shared();

        // Driven even if nobody awaits it: a caller that already had a list
        // still wants the fresh one ready for the next request.
        tokio::spawn(pending.clone());
        in_flight.insert(key, pending.clone());
        Some(pending)
    }

    /// Record a reading for one root, keeping that root's last good list behind
    /// a failure. One key is never written from another's probe.
    fn store(&self, key: &str, models: Option<Vec<ModelInfo>>) {
        let mut entries = self.entries.lock().expect("claude model cache poisoned");
        let kept = models.or_else(|| entries.get(key).and_then(|previous| previous.models.clone()));
        entries.insert(
            key.to_string(),
            CacheEntry {
                at: Instant::now(),
                models: kept,
            },
        );
    }
}

#[cfg(test)]
mod tests;

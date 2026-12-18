//! Embedded app instances: one VS Code server per app, framed by the web UI.
//!
//! The supervision and the three `/api/apps` routes live here. The transport
//! half — the `/embed/{id}/*` reverse proxy the iframe actually talks to — is
//! [`embed`]: it is the router's fallback, composed in `app` outside
//! the gotcha app, so it appears in no spec.
//!
//! The shape here is one supervisor task per instance, owning the
//! [`tokio::process::Child`], plus a [`std::sync::Mutex`]-guarded list that is
//! the whole of the shared state. The list doubles as the port reservation: a
//! port is claimed under the same lock that scans for a free one, which closes
//! the race a probe-then-claim design has — two overlapping creates awaiting
//! per-port probes can otherwise pick the same port.
//!
//! # Surviving the server
//!
//! An app is a *detached* process: its own process group, `kill_on_drop(false)`,
//! stdio to a log file rather than to a pipe this server owns. So a restart —
//! deploy, crash, `SIGKILL` — leaves the user's editor running, with its unsaved
//! buffers and its language servers, and the next boot picks it back up. Which
//! makes three things load-bearing:
//!
//! * **[`record`]** — the `apps` table in the instance database is the only
//!   thing that says an app was ours. Nothing else distinguishes a `code-server`
//!   we started from one the user started by hand.
//! * **[`Registry::readopt_all`]** — the boot's probe-and-adopt: alive *and*
//!   answering means adopt, and every other combination is cleaned up rather
//!   than guessed at.
//! * **[`droppen_base::procs`]** — the guard in front of every signal. A recorded pid
//!   may have been recycled by the kernel, and killing a stranger is far worse
//!   than leaking an editor.
//!
//! Shutdown therefore *detaches* rather than kills ([`Registry::shutdown_all`]),
//! exactly as the web terminals do one layer down.

pub mod embed;
pub mod record;
mod launch;
mod lifecycle;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use gotcha::axum::body::Body;
use gotcha::axum::http::{Request, StatusCode};
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::oneshot;

use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::SendResult;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_base::process_env::{self, Env};
use droppen_base::procs;
use droppen_base::time::iso8601;

use record::AppRecord;

/// The loopback ports an app may be given, inclusive.
const PORT_RANGE: std::ops::RangeInclusive<u16> = 8710..=8899;
/// How long a fresh instance has to answer `/healthz`.
const READY_TIMEOUT: Duration = Duration::from_secs(25);
/// How long each readiness probe waits before being abandoned.
const READY_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long the readiness loop sleeps between probes.
const READY_POLL: Duration = Duration::from_millis(400);
/// How long an exited instance stays listed, so a client that is mid-poll sees
/// it disappear rather than blink out under a request in flight.
const REAP_AFTER: Duration = Duration::from_secs(5);
/// How often an *adopted* app's pid is checked; see [`watch`].
const WATCH_POLL: Duration = Duration::from_secs(5);
/// How much of a failing instance's log is read back.
const LOG_CAP: usize = 4096;
/// How much of it is quoted in the error.
const LOG_TAIL: usize = 300;
/// The most of a `/healthz` answer that is read before judging it.
const HEALTH_CAP: usize = 64 * 1024;
/// The path both probes ask on.
const HEALTH: &str = "/healthz";
/// The program an app of type `vscode` runs.
const COMMAND: &str = "code-server";
/// The `error` of the `409` for a `vscode` app when [`COMMAND`] is not on the
/// `PATH` it would be started with.
pub const CODE_SERVER_MISSING: &str = "code_server_missing";

/// One running app, as the API describes it.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    /// Opaque id; also the `/embed/{id}/` path segment.
    pub id: String,
    /// Which kind of app this is.
    #[serde(rename = "type")]
    pub kind: AppType,
    /// Display name.
    pub title: String,
    /// When it was started, ISO-8601.
    pub created_at: String,
}

/// The kinds of app that can be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum AppType {
    /// A `code-server` instance.
    Vscode,
}

impl AppType {
    /// The program this kind of app runs, and so the name its command line must
    /// carry before anything of ours signals its pid.
    fn program(self) -> &'static str {
        match self {
            AppType::Vscode => COMMAND,
        }
    }

    /// The `error` a `409` carries when [`Self::program`] is not installed.
    fn missing(self) -> &'static str {
        match self {
            AppType::Vscode => CODE_SERVER_MISSING,
        }
    }
}

/// The `GET /api/apps` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct AppList {
    /// Every instance whose process is still running.
    pub apps: Vec<AppInfo>,
}

/// The `POST /api/apps` body.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Schematic)]
pub struct AppCreate {
    /// Which kind of app to start.
    #[serde(rename = "type")]
    pub kind: AppType,
}

/// Why an app could not be started.
///
/// For every failure but one the message is the contract: the route answers
/// `409` with it verbatim. The one is a program that
/// is not installed, which is also the commonest — `code-server` is an optional
/// prerequisite nothing installs for the user — and the only one a person fixes
/// on the device rather than by trying again; see [`AppError::into_api`].
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The program an app of this type runs is not on the `PATH` it would be
    /// started with.
    #[error("{} is not installed on this device, or is not on the server's PATH", .0.program())]
    Missing(AppType),
    /// Anything else, said as it is.
    #[error("{0}")]
    Failed(String),
}

impl AppError {
    fn new(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// What the route says when the failure was not one this module named.
    fn opaque() -> Self {
        Self::new("cannot start app")
    }

    /// The `409` this failure is answered with.
    ///
    /// A missing program is a token beside a sentence,
    /// `{"error":"code_server_missing","hint":…}` — the shape of every refusal
    /// a client is meant to act on (`attachment_missing`, `provider_mismatch`)
    /// — so the web app can say what to install, in the reader's language and
    /// with a link, instead of quoting an `os error 2`. Everything else is the
    /// sentence alone.
    fn into_api(self) -> ApiError {
        let message = self.to_string();
        match self {
            AppError::Missing(kind) => ApiError::hinted(StatusCode::CONFLICT, kind.missing(), &message),
            AppError::Failed(_) => ApiError::conflict(message),
        }
    }
}

/// What a spawn of `kind`'s program that failed with `error` says.
///
/// `NotFound` is the program missing after all: [`Registry::create_app`] looked
/// on the same `PATH` a moment earlier, but it can be uninstalled in between,
/// and an `exec` whose `#!` interpreter is gone fails the same way — a broken
/// install, which is close enough to none. Anything else (a permission, a limit
/// on processes) is said as it is.
fn spawn_error(kind: AppType, error: &std::io::Error) -> AppError {
    if error.kind() == std::io::ErrorKind::NotFound {
        return AppError::Missing(kind);
    }
    AppError::new(format!("cannot launch {}: {error}", kind.program()))
}

/// Where the apps keep their files inside the instance directory.
trait AppDataRootExt {
    fn app_data_root(&self) -> PathBuf;
}

impl AppDataRootExt for InstanceDirs {
    /// Per-app state (settings DB, "last opened folder", UI layout) and logs, under
    /// the directory this server exclusively owns.
    ///
    /// Without a directory of its own every `code-server` shares one state directory
    /// and instances hijack each other's folder on reload. Hanging the root off the
    /// *instance* rather than off `$HOME` settles the same question one level up: two
    /// servers on one home are two instances by construction, holding two different
    /// locks over two disjoint trees, so neither can be handed a path the other has
    /// an editor sitting on.
    fn app_data_root(&self) -> PathBuf {
        self.root().join("apps")
    }
}

/// Extensions stay in `code-server`'s default directory, so they are installed
/// once and appear in every instance.
fn extensions_dir(home: &Path) -> PathBuf {
    home.join(".local").join("share").join("code-server").join("extensions")
}

/// The environment an app is spawned with.
///
/// `code-server` lets `PORT`/`HOST` override `--bind-addr`, so ours must not
/// leak in — the rest is [`process_env::clean_env`]'s scrubbed environment.
fn app_env() -> Env {
    let mut env = process_env::clean_env_bare();
    env.remove("PORT");
    env.remove("HOST");
    env
}

/// How an instance came to be in the list, and so whether its pid may be
/// signalled on sight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// This process spawned it and still holds its [`tokio::process::Child`].
    /// The pid cannot have been recycled: it is unreaped until the supervisor
    /// says otherwise, and the supervisor sets `exited` the instant it does.
    Spawned,
    /// Read out of the instance database at boot. The pid is a claim, not a
    /// handle.
    Adopted,
}

/// One live (or just-exited) instance.
struct Instance {
    info: AppInfo,
    port: u16,
    /// Set by the supervisor (or [`watch`]) the moment the process is gone.
    exited: Arc<AtomicBool>,
    /// `None` for an upstream registered by [`Registry::register_upstream`],
    /// which this process did not start and must not signal.
    pid: Option<u32>,
    /// What `pid` meant when it was learned, so a later boot can tell the app
    /// apart from whatever the kernel handed that number next. `None` for an
    /// instance with no process, and for one adopted from a record written
    /// before the guard existed.
    pid_token: Option<String>,
    /// The folder the app was opened on, carried so a later boot can put the
    /// record back the way it found it.
    cwd: Option<String>,
    origin: Origin,
}

impl Instance {
    /// What the record should say about this instance, if anything.
    ///
    /// An instance with no pid is a registered upstream — a test seam with no
    /// process behind it — and an exited one is a pid a later boot must not be
    /// handed. Neither belongs in a record whose whole purpose is to be acted
    /// on.
    fn record(&self) -> Option<AppRecord> {
        let pid = self.pid?;
        if self.exited.load(Ordering::SeqCst) {
            return None;
        }
        Some(AppRecord {
            id: self.info.id.clone(),
            kind: self.info.kind,
            pid,
            port: self.port,
            pid_token: self.pid_token.clone(),
            cwd: self.cwd.clone(),
            started_at: self.info.created_at.clone(),
        })
    }
}

/// What is answering on a recorded port when a boot goes looking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Occupant {
    /// Something that answers `/healthz` the way `code-server` does.
    Ours,
    /// Something is listening, but it is not an app of ours. It may be an
    /// unrelated service that took the port while we were gone.
    Foreign,
    /// Nothing is listening at all.
    Nobody,
}

/// What became of a record between one boot and the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Survivor {
    /// Pid alive, port answering: the app is still there.
    Alive,
    /// Pid alive, port dead: a half-dead app serving nobody.
    Stranded,
    /// The port belongs to something that is not this app. Hands off both.
    Usurped,
    /// Nothing is left of it.
    Dead,
}

/// Every app this server started or adopted, and the ports they listen on.
pub struct Registry {
    home: PathBuf,
    /// The instance directory this server owns; `apps.json` and the per-app
    /// logs live in it.
    instance: Arc<InstanceDirs>,
    instances: Mutex<Vec<Instance>>,
    /// Set by [`Registry::shutdown_all`]. Once this server has let go of its
    /// apps, nothing it does afterwards may rewrite the file the next boot
    /// adopts from — a late supervisor callback would otherwise erase a record
    /// for an app that is still running.
    detached: AtomicBool,
    counter: AtomicU64,
    client: embed::HttpClient,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry").field("home", &self.home).finish_non_exhaustive()
    }
}

impl Registry {
    /// A registry rooted at `paths`' home directory, owning `instance`.
    ///
    /// Nothing is read or swept here. Both are [`Registry::readopt_all`]'s job,
    /// which the application calls only for a server that holds the instance
    /// lock — the state of a running app is not a throwaway server's to touch.
    pub fn new(paths: Arc<Paths>, instance: Arc<InstanceDirs>) -> Arc<Self> {
        Arc::new(Self {
            home: paths.home.clone(),
            instance,
            instances: Mutex::new(Vec::new()),
            detached: AtomicBool::new(false),
            counter: AtomicU64::new(0),
            client: embed::client(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Instance>> {
        self.instances.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Where an app's stdout and stderr go.
    ///
    /// A file rather than `/dev/null`, because a `code-server` that will not
    /// start says why exactly once and this is the only place it can say it: the
    /// process is detached, so there is no pipe of ours for it to talk into, and
    /// it may fail long after the request that created it has been answered.
    fn log_path(&self, id: &str) -> PathBuf {
        self.instance.app_data_root().join(format!("{id}.log"))
    }

    /// The `--user-data-dir` an app is given, beside its log.
    fn app_dir(&self, id: &str) -> PathBuf {
        self.instance.app_data_root().join(id)
    }

    /// Rewrite `apps.json` from `instances`.
    ///
    /// Called with the list's lock held, which is what makes the rewrite
    /// serialisable: two concurrent changes cannot interleave into a file that
    /// describes neither. The write is blocking, and deliberately so — it is a
    /// few hundred bytes, and doing it anywhere else would open a window in
    /// which the file disagrees with the list.
    fn persist(&self, instances: &[Instance]) {
        if self.detached.load(Ordering::SeqCst) {
            return;
        }
        let records: Vec<AppRecord> = instances.iter().filter_map(Instance::record).collect();
        record::save(&self.instance.apps_file(), &records);
    }

    /// Rewrite `apps.json` from the current list.
    fn refresh(&self) {
        let instances = self.lock();
        self.persist(&instances);
    }

    /// Every instance whose process is still running.
    pub fn list(&self) -> Vec<AppInfo> {
        self.lock()
            .iter()
            .filter(|instance| !instance.exited.load(Ordering::SeqCst))
            .map(|instance| instance.info.clone())
            .collect()
    }

    /// The loopback port `id` is reachable on, or `None` if it is unknown or
    /// its process is gone. The one question [`embed`] asks.
    pub fn port(&self, id: &str) -> Option<u16> {
        self.lock()
            .iter()
            .find(|instance| instance.info.id == id && !instance.exited.load(Ordering::SeqCst))
            .map(|instance| instance.port)
    }

    /// Whether `id` is still listed at all, exited or not.
    fn holds(&self, id: &str) -> bool {
        self.lock().iter().any(|instance| instance.info.id == id)
    }

    /// Claim a free port and list the instance against it, under one lock.
    ///
    /// Listing before the spawn is what makes the reservation real: a second
    /// `create_app` racing this one sees the port taken. Adopted instances are
    /// in the same list, so an app that survived a restart keeps its port too.
    fn reserve(&self, kind: AppType) -> Result<(AppInfo, u16, Arc<AtomicBool>), AppError> {
        let mut instances = self.lock();
        let used: HashSet<u16> = instances.iter().map(|instance| instance.port).collect();
        let port = PORT_RANGE
            .clone()
            .find(|port| !used.contains(port) && std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
            .ok_or_else(|| AppError::new("no free port for a new app"))?;

        let counter = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let info = AppInfo {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            title: format!("vscode {counter}"),
            created_at: iso8601(std::time::SystemTime::now()),
        };
        let exited = Arc::new(AtomicBool::new(false));
        instances.push(Instance {
            info: info.clone(),
            port,
            exited: exited.clone(),
            pid: None,
            pid_token: None,
            cwd: Some(self.home.to_string_lossy().into_owned()),
            origin: Origin::Spawned,
        });
        Ok((info, port, exited))
    }

    /// Attach the spawned child's pid to a reserved instance, and write it down.
    ///
    /// The record lands here — after the spawn, before the app is ready —
    /// because this is the first moment there is a pid to record and the last
    /// moment before a crash could leave one running with nothing pointing at
    /// it. An app that never becomes ready is removed again by `create_app`.
    fn attach_pid(&self, id: &str, pid: Option<u32>) {
        let mut instances = self.lock();
        if let Some(instance) = instances.iter_mut().find(|instance| instance.info.id == id) {
            instance.pid = pid;
            // Taken here rather than before the spawn because there is no pid to
            // take it for before it exists. The window in between is a child that
            // exited and had its number recycled between `spawn` and this line,
            // which is not reachable in practice.
            instance.pid_token = pid.and_then(procs::start_token);
        }
        self.persist(&instances);
    }

    /// Take an instance out of the list, and out of `apps.json` with it.
    fn take(&self, id: &str) -> Option<Instance> {
        let mut instances = self.lock();
        let position = instances.iter().position(|instance| instance.info.id == id)?;
        let instance = instances.remove(position);
        self.persist(&instances);
        Some(instance)
    }

    /// Drop an instance from the list without signalling anything.
    fn forget(&self, id: &str) {
        let mut instances = self.lock();
        instances.retain(|instance| instance.info.id != id);
        self.persist(&instances);
    }
}

/// What the app routes use of the server's state: the registry of running apps.
#[derive(Clone)]
pub struct AppsState {
    /// Every running embedded app.
    pub apps: Arc<Registry>,
}
droppen_http::substate!(AppsState);

/// Running embedded app instances.
#[api(id = "list_apps", group = "apps", summary = "List apps", responses(200 = "Running embedded app instances"))]
pub async fn list_apps(State(state): State<AppsState>) -> Json<AppList> {
    Json(AppList { apps: state.apps.list() })
}

/// Start an app instance and wait for it to come up.
#[api(
    id = "create_app",
    group = "apps",
    summary = "Create an app",
    responses(200 = "App started; embed via /embed/{id}/"),
    errors(409 = "App could not be started; `code_server_missing` (with a `hint`) when code-server is not on the server's PATH")
)]
pub async fn create_app(State(state): State<AppsState>, ApiJson(body): ApiJson<AppCreate>) -> Result<Json<AppInfo>, ApiError> {
    state
        .apps
        .create_app(body.kind)
        .await
        .map(Json)
        .map_err(AppError::into_api)
}

/// Stop an app instance.
#[api(id = "close_app", group = "apps", summary = "Close an app", responses(200 = "App closed"), errors(404 = "App not found"))]
pub async fn close_app(State(state): State<AppsState>, ApiPath(id): ApiPath<String>) -> Result<Json<SendResult>, ApiError> {
    if !state.apps.close_app(&id).await {
        return Err(ApiError::not_found("app not found"));
    }
    Ok(Json(SendResult { accepted: true }))
}

impl AppsState {
    /// Register every app route.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        AppsState: FromRef<S>,
    {
        router
            .get("/api/apps", list_apps)
            .post("/api/apps", create_app)
            .delete("/api/apps/{id}", close_app)
    }
}

#[cfg(test)]
mod tests {
    /// A missing program is a `409` with a code the web app turns into words
    /// and the sentence beside it, byte for byte.
    #[test]
    fn a_missing_program_is_a_conflict_with_a_code_and_a_hint() {
        let refused = super::AppError::Missing(super::AppType::Vscode).into_api();
        assert_eq!(refused.status(), gotcha::axum::http::StatusCode::CONFLICT);
        assert_eq!(
            refused.body().to_string(),
            r#"{"error":"code_server_missing","hint":"code-server is not installed on this device, or is not on the server's PATH"}"#
        );
    }

    use super::*;

    /// A registry on a throwaway home and instance.
    fn registry(home: &Path, instance: &str) -> Arc<Registry> {
        let paths = Arc::new(Paths::new(home.to_path_buf()));
        let dirs = InstanceDirs::new(&paths.data_dir(), instance).expect("instance name");
        dirs.create().expect("create instance dirs");
        Registry::new(paths, Arc::new(dirs))
    }

    /// A record for an app that is not there any more: the pid is above every
    /// platform's `pid_max`, so no test can be unlucky enough to have it.
    fn record_of(id: &str, port: u16) -> AppRecord {
        AppRecord {
            id: id.to_string(),
            kind: AppType::Vscode,
            pid: u32::MAX - 1,
            port,
            cwd: None,
            started_at: "2026-01-01T00:00:00.000Z".to_string(),
            pid_token: None,
        }
    }

    #[test]
    fn the_state_directories_hang_off_the_instance_that_owns_them() {
        let dirs = InstanceDirs::new(Path::new("/tmp/data"), "ci-1").expect("instance name");
        assert_eq!(dirs.app_data_root(), dirs.root().join("apps"));
        assert!(
            dirs.app_data_root().starts_with(dirs.root()),
            "an app's state must be somewhere no other instance can reach"
        );

        let home = Path::new("/tmp/home");
        assert!(extensions_dir(home).ends_with(".local/share/code-server/extensions"));
    }

    #[tokio::test]
    async fn one_instances_sweep_never_deletes_another_instances_app_data() {
        let home = tempfile::tempdir().expect("tempdir");

        // Instance A: an editor the user has open right now, with its state in
        // A's own instance directory.
        let live = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let a = registry(home.path(), "a");
        let a_state = a.app_dir(live);
        std::fs::create_dir_all(&a_state).expect("A's state directory");

        // Instance B, on the same home, with a journal of its own. The one app
        // it remembers is long dead, so B's own leftovers are litter.
        let mine = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        let b = registry(home.path(), "b");
        let b_state = b.app_dir(mine);
        std::fs::create_dir_all(&b_state).expect("B's state directory");
        let b_log = b.log_path(mine);
        std::fs::create_dir_all(b_log.parent().expect("the log has a directory")).expect("B's log directory");
        std::fs::write(&b_log, b"listen EADDRINUSE").expect("B's log");
        record::save(&b.instance.apps_file(), &[record_of(mine, 8710)]);

        assert_eq!(b.readopt_all().await, 0, "B has nothing left to adopt");

        assert!(a_state.is_dir(), "B must not sweep the instance directory A is using");

        // The sweep still does its job on what is demonstrably this instance's.
        assert!(!b_state.exists(), "B's own dead app leaves no state behind");
        assert!(!b_log.exists(), "nor a log");
    }

    #[test]
    fn the_spawn_environment_drops_the_servers_own_port_and_host() {
        // `clean_env` reads the live process environment, so assert on what
        // this function can guarantee no matter what was inherited.
        let env = app_env();
        assert!(!env.contains_key("PORT"), "PORT would override --bind-addr");
        assert!(!env.contains_key("HOST"), "HOST would override --bind-addr");
        assert!(!env.keys().any(|key| key.starts_with("CLAUDE_")), "the harness strip still applies");
    }

    #[test]
    fn the_log_tail_is_the_last_three_hundred_characters_of_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("app.log");
        assert_eq!(log_tail(&path), "", "a log that was never opened quotes nothing");

        std::fs::write(&path, "listen EADDRINUSE\n").expect("write");
        assert_eq!(log_tail(&path), "listen EADDRINUSE");

        // A long log is read from the end, not from the start.
        let mut long = "x".repeat(LOG_CAP * 3);
        long.push_str("the last thing it said");
        std::fs::write(&path, &long).expect("write");
        let tail = log_tail(&path);
        assert_eq!(tail.chars().count(), LOG_TAIL);
        assert!(tail.ends_with("the last thing it said"), "{tail}");
    }

    #[test]
    fn every_app_type_names_the_program_its_pid_must_be_running() {
        assert_eq!(AppType::Vscode.program(), COMMAND);
        assert_eq!(AppType::Vscode.missing(), CODE_SERVER_MISSING);
    }

    #[test]
    fn a_program_that_is_not_installed_is_a_409_with_a_token_beside_the_sentence() {
        let missing = AppError::Missing(AppType::Vscode).into_api();
        assert_eq!(missing.status(), StatusCode::CONFLICT, "still a 409, as it always was");
        assert_eq!(missing.body()["error"], CODE_SERVER_MISSING, "the token the web app acts on");
        let hint = missing.body()["hint"].as_str().expect("a sentence beside it");
        assert_eq!(hint, "code-server is not installed on this device, or is not on the server's PATH");

        // Every other failure keeps its sentence, and nothing else.
        let other = AppError::new("app did not become ready in time").into_api();
        assert_eq!(other.status(), StatusCode::CONFLICT);
        assert_eq!(other.body(), &serde_json::json!({ "error": "app did not become ready in time" }));
    }

    #[test]
    fn a_spawn_that_finds_no_program_is_the_program_missing() {
        let not_found = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(matches!(spawn_error(AppType::Vscode, &not_found), AppError::Missing(AppType::Vscode)));

        // Not every spawn failure is a missing program, and the others say what
        // they were rather than guessing at an install.
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let error = spawn_error(AppType::Vscode, &denied);
        assert!(
            matches!(&error, AppError::Failed(message) if message.starts_with("cannot launch code-server: ")),
            "{error}"
        );
    }

    #[tokio::test]
    async fn an_app_whose_program_is_not_on_the_path_is_refused_before_anything_is_reserved() {
        // The override is this test thread's own (`process_env`), so the empty
        // `PATH` is seen by this create and by no test running beside it.
        let _guard = droppen_base::process_env::ChildPathGuard::take();
        let empty = tempfile::tempdir().expect("a PATH directory with nothing in it");
        process_env::set_child_path(Some(empty.path().to_string_lossy().into_owned()));

        let home = tempfile::tempdir().expect("tempdir");
        let registry = registry(home.path(), "missing");
        let result = registry.create_app(AppType::Vscode).await;

        assert!(matches!(result, Err(AppError::Missing(AppType::Vscode))), "{result:?}");
        assert!(registry.list().is_empty(), "nothing is listed");
        assert!(
            !registry.instance.app_data_root().exists(),
            "and nothing was made for an app that never had a program to run"
        );
    }

    #[test]
    fn a_recorded_instance_is_one_with_a_process_that_has_not_exited() {
        let mut instance = Instance {
            info: AppInfo {
                id: "abc".into(),
                kind: AppType::Vscode,
                title: "vscode 1".into(),
                created_at: "2026-01-01T00:00:00.000Z".into(),
            },
            port: 8710,
            exited: Arc::new(AtomicBool::new(false)),
            pid: None,
            pid_token: None,
            cwd: Some("/home/user".into()),
            origin: Origin::Spawned,
        };
        assert!(instance.record().is_none(), "a registered upstream has no process to record");

        instance.pid = Some(4242);
        let record = instance.record().expect("a spawned app is recorded");
        assert_eq!(record.pid, 4242);
        assert_eq!(record.port, 8710);
        assert_eq!(record.id, "abc");
        assert_eq!(record.started_at, "2026-01-01T00:00:00.000Z", "the record carries the original start");

        instance.exited.store(true, Ordering::SeqCst);
        assert!(instance.record().is_none(), "a pid that has been reaped is never written down");
    }

    #[test]
    fn the_wire_names_match_the_zod_contract() {
        let info = AppInfo {
            id: "abc".into(),
            kind: AppType::Vscode,
            title: "vscode 1".into(),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        };
        let encoded = serde_json::to_value(&info).expect("encode");
        assert_eq!(encoded["type"], "vscode", "the field is `type`, not `kind`");
        assert_eq!(encoded["createdAt"], "2026-01-01T00:00:00.000Z");

        let create: AppCreate = serde_json::from_str(r#"{"type":"vscode"}"#).expect("decode");
        assert_eq!(create.kind, AppType::Vscode);
        assert!(serde_json::from_str::<AppCreate>(r#"{"type":"emacs"}"#).is_err(), "one kind only");
    }
}

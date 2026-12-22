//! The application: configuration, state, routes, and a serve loop that can be
//! stopped.
//!
//! Routes are registered with gotcha's [`Gotcha`] builder (the `GotchaApp`
//! trait is deprecated in 0.5), and that builder assembles the router.
//! `/openapi.json` and `/scalar` are gotcha's own documentation endpoints —
//! opt-in in 0.5, and enabled here — and `/redoc` is our redirect to
//! `/scalar` ([`redoc_to_scalar`]). The listener is the server's own rather
//! than one `Gotcha::run`/`bind` binds. Those can attach `ConnectInfo` since
//! gotcha 0.5.2, but their shutdown is not this server's (see
//! [`crate::shutdown`]), and `bind` takes only an IP address and rewrites
//! `config.server` to it, which the host guard reads.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gotcha::axum::extract::FromRef;
use gotcha::axum::response::Redirect;
use gotcha::{ConfigWrapper, Gotcha, GotchaContext, GotchaError, GotchaResult, OpenApiEndpoints};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use droppen_provider_agy::login::AgyLogin;
use droppen_provider_claude_code::login::ClaudeCodeLogin;
use droppen_provider_codex::login::CodexLogin;
use droppen_accounts::login::Logins;
use crate::api::AppState;
use droppen_http::config::AppConfig;
use droppen_drive::feed::global::GlobalFeed;
use droppen_drive::feed::FeedRegistry;
use droppen_provider::{InjectionRegistry, ProviderRegistry};
use droppen_instance::instance::{InstanceDirs, InstanceLock};
use droppen_instance::paths::Paths;
use droppen_sessions::account::{RotationOutcome, RotationTrigger};
use droppen_sessions::{DriverStates, InjectionRunState, Source, TranscriptSources};
use crate::shutdown::{self, Cleanups};
use droppen_base::time::iso8601;

mod capabilities;
pub(crate) use capabilities::loopback_credentials;

/// How long a shutdown waits for in-flight requests before giving up.
const DRAIN_GRACE: Duration = Duration::from_secs(5);

/// The Droppen server.
#[derive(Debug, Default)]
pub struct RemoteHandApp {
    /// Overrides `home_dir` from the config file (used by tests).
    pub home_override: Option<std::path::PathBuf>,
    /// Overrides `[server].port` (used by tests, which bind port 0).
    pub port_override: Option<u16>,
    /// Overrides `instance` (used by tests, which cannot share one process
    /// environment between servers that must not see each other, and by
    /// `agent run`, whose instance is the enrolled one).
    pub instance_override: Option<String>,
    /// Skip the instance lock. The tests' in-process servers set this, unit and
    /// integration (`tests/pty_shim.rs`) alike: one
    /// must not refuse to run because another — or a real server — owns the
    /// instance, and it must not adopt or sweep anything the owner has.
    pub skip_lock: bool,
    /// Overrides `auth.enabled` from the configuration (used by tests, which
    /// cannot set `APP_AUTH__ENABLED` for one server without setting it for
    /// every server in the process). `Some(false)` is the explicit open mode
    /// most integration tests run in, so only the ones about authentication
    /// have to log in; `None` leaves the configuration alone.
    pub auth_enabled_override: Option<bool>,
    /// Overrides whether the desktop app runs this server (`DROPPEN_DESKTOP_APP`,
    /// [`crate::desktop_app`]) — for tests, which cannot set the variable for
    /// one server without setting it for every server in the process.
    pub desktop_app_override: Option<bool>,
}

/// Send a reader of the old `/redoc` page to `/scalar`.
///
/// gotcha 0.5's bundled Redoc refuses an OpenAPI 3.2 document, so the page it
/// would render is dead; the path itself is not — the desktop app, the manual
/// and the guard's own tests name it — so it stays a URL and forwards. 307,
/// not 308: it preserves the method, and a temporary redirect is not cached
/// for ever, so this can change again without visitors' browsers remembering
/// the old answer.
async fn redoc_to_scalar() -> Redirect {
    Redirect::temporary("/scalar")
}

impl RemoteHandApp {
    /// The configuration this server runs with: the file and environment
    /// (`GOTCHA_ACTIVE_PROFILE` included), then the overrides this value
    /// carries.
    pub(crate) async fn config(&self) -> GotchaResult<ConfigWrapper<AppConfig>> {
        let mut config = droppen_http::config::load(std::env::var("GOTCHA_ACTIVE_PROFILE").ok())?;
        if let Some(home) = self.home_override.clone() {
            config.app.home_dir = Some(home.to_string_lossy().into_owned());
        }
        if let Some(port) = self.port_override {
            config.server.port = port;
        }
        if let Some(instance) = self.instance_override.clone() {
            config.app.instance = Some(instance);
        }
        if let Some(enabled) = self.auth_enabled_override {
            config.app.auth.enabled = Some(enabled);
        }
        Ok(config)
    }

    /// Everything a handler needs, built from `config` and the overrides this
    /// value carries.
    pub(crate) async fn state(&self, config: &ConfigWrapper<AppConfig>) -> GotchaResult<AppState> {
        let home = config.app.home();
        let instance = config.app.instance();
        let auth_settings = config.app.auth.clone();
        let plugins_config = config.app.plugins.clone();
        // The instance is part of the path set: the Claude root this server
        // owns lives inside its instance directory, so a `Paths` that did not
        // know the name would hand every server the same one.
        let paths = Arc::new(Paths::for_instance(home, &instance));
        // Derived here rather than handed in, so the instance `prepare`
        // locked and the one the handlers see agree by construction: both
        // read the same two config fields.
        let instance = Arc::new(InstanceDirs::new(&paths.data_dir(), &instance).map_err(GotchaError::message)?);
        let cancel = CancellationToken::new();
        // Attachments uploaded but never sent accumulate; sweep stale unsent
        // staging uploads at boot and periodically while the server runs, off
        // the startup path so a slow disk cannot delay the listener. Sent
        // uploads carry a marker and stay with their sessions.
        tokio::spawn({
            let roots = droppen_workbench::files::FileRoots::of(&paths);
            let paths = paths.clone();
            let cancel = cancel.clone();
            async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(6 * 60 * 60));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        _ = ticker.tick() => {
                            roots.sweep_uploads().await;
                            // A chat delivery row whose uploads are missing can show
                            // neither a thumbnail nor a chip; drop it with them.
                            droppen_sessions::chat_delivery::prune_missing(&paths);
                        }
                    }
                }
            }
        });
        let auth = droppen_auth::Auth::new(&paths, &instance, &auth_settings, false, loopback_credentials());
        let logins = logins();
        let drive = droppen_drive::Drive::new(paths.clone(), &instance, auth, transcript_sources(), register_providers, logins.clone(), NotifyDecoration::offering(paths.clone(), instance.as_ref().clone(), config.app.agents.schedules()));
        drive.agents.configure(&config.app.agents);
        drive.agent_status.configure(&config.app.agents);
        let feeds = FeedRegistry::new();
        let global = GlobalFeed::new();
        // A session's driver changes things no file shows — an automatic
        // account rotation above all — and has to be able to say so to the
        // two feeds that would otherwise only notice on their next poll.
        let refresh = droppen_http::refresh::Refresh::new(global.clone());
        drive.injections.host.attach_listeners(feeds.clone(), refresh.clone());
        // The phone's alerts, untouched, with the agent bus's status receipts
        // beside them: a session that stops tells the sessions watching it;
        // and a session a schedule started tells that schedule's run how its
        // first turn ended.
        drive
            .injections
            .host
            .attach_alerts(droppen_drive::schedule::alerts::alerts(droppen_drive::agents::status::alerts(
                Arc::new(PushAlerts {
                    transcripts: drive.transcripts.clone(),
                }),
                &drive,
            )));
        // Exits and long waits raise no alert; they are looked for.
        droppen_drive::agents::status::watch(&drive, cancel.clone());
        // Found once, here: an entry that registers no ACP provider fails
        // to start rather than on the first request for an agent.
        let acp_agents = droppen_provider_acp::agents::AcpAgentState::new(drive.providers.clone())
            .ok_or_else(|| GotchaError::message("no ACP provider is registered"))?;
        let acp_registry = droppen_provider_acp::agents::AcpAgentRegistry::of(&paths);
        droppen_drive::mcp::attach::register_custom_acp_checker(droppen_provider_acp::agents::is_shadowed_by_custom_acp);
        for reserved in droppen_provider_acp::agents::RESERVED_AGENT_IDS {
            if acp_registry.get(reserved).is_some() {
                tracing::warn!(
                    agent_id = reserved,
                    "legacy custom ACP agent uses a reserved built-in provider id; explicit MCP agent filters naming this id remain scoped to the custom ACP agent until it is removed"
                );
            }
        }
        Ok(AppState {
            acp_agents,
            cloud: crate::cloud::Cloud::new(paths.as_ref().clone()),
            // Touches nothing yet: the installed packages are read by the
            // first status, the instance database by the first switch or
            // store, and `boot` below.
            plugins: droppen_plugins::Plugins::load(&paths, &plugins_config, Some(refresh.clone())),
            chats: droppen_drive::chats::Chats::new(paths.clone()),
            drive,
            wizards: droppen_provider_claude_code::setup_token::Captures::new(),
            usage_logins: droppen_provider_claude_code::usage_login::UsageLogins::new(),
            terminals: droppen_workbench::terminals::Registry::new(paths.clone(), instance.clone()),
            apps: droppen_workbench::apps::Registry::new(paths.clone(), instance.clone()),
            setup: crate::setup::Setup::new(paths.clone(), &logins),
            listen_port: Arc::new(std::sync::OnceLock::new()),
            paths,
            instance,
            started_at: Arc::from(iso8601(std::time::SystemTime::now()).as_str()),
            feeds,
            global,
            refresh,
            cancel,
            lock: Arc::new(std::sync::OnceLock::new()),
            desktop_app: self.desktop_app_override.unwrap_or_else(crate::desktop_app::from_env),
            send_limit: droppen_http::SEND_LIMIT,
        })
    }
}

/// The instance claims [`Prepared::claim_for_process`] keeps. A static is never
/// dropped, so these are released by the process exiting and by nothing else.
static PROCESS_CLAIMS: std::sync::Mutex<Vec<Arc<InstanceLock>>> = std::sync::Mutex::new(Vec::new());

/// A fully assembled application: bound listener, router, and the token that
/// stops both.
pub struct Prepared {
    /// The address the listener actually bound (resolved, so port 0 is usable).
    pub addr: SocketAddr,
    listener: TcpListener,
    router: gotcha::axum::Router,
    cancel: CancellationToken,
    cleanups: Cleanups,
    /// Held so a setup code can die with the server that minted it.
    auth: Arc<droppen_auth::Auth>,
    /// This server's claim on its instance directory. Held for the whole of
    /// `serve`; dropping it would let a second server adopt what this one owns.
    /// Shared, weakly, with [`crate::api::AppState`] so the self-upgrade handler
    /// can ask whether the claim still means anything before replacing the
    /// binary. The serve task holds it, and a production server also keeps it
    /// for the rest of its process: see [`Prepared::claim_for_process`].
    _lock: Option<Arc<InstanceLock>>,
}

/// The route module the server mounts: [`crate::api::routes`], plus `/redoc`
/// as an unannotated business route — so the guard covers it and it stays out
/// of `openapi.json`, while the path the desktop app and the manual name keeps
/// answering.
///
/// [`RemoteHandApp::builder`] and `export-openapi` both call this, so the
/// served document and the exported one come from the same registration.
pub(crate) fn routes(router: crate::api::ApiRouter) -> crate::api::ApiRouter {
    crate::api::routes(router).get("/redoc", redoc_to_scalar)
}

impl RemoteHandApp {
    /// The routes and documentation endpoints, as gotcha's builder takes them,
    /// for callers that already have the state.
    pub(crate) fn builder(context: &GotchaContext<AppState, AppConfig>) -> Gotcha<AppState, AppConfig> {
        Gotcha::from_context(context.clone())
            .routes(routes)
            // gotcha 0.5 mounts no documentation from the `openapi` feature
            // alone, and its bundled Redoc cannot render the OpenAPI 3.2
            // document it now generates; this keeps `/openapi.json` (for
            // clients and `export-openapi`) and `/scalar` where they already
            // find them. `/redoc` is a redirect of ours — see
            // [`redoc_to_scalar`].
            .openapi_endpoints(Some(OpenApiEndpoints::default()))
    }

    /// The router the server serves: [`Self::builder`], plus the `/embed`
    /// fallback and the two guards in front of it.
    ///
    /// The extra pieces are mounted in `finish_router`, after the documented
    /// endpoints, because they need the state the routes did not have.
    pub(crate) fn router(context: GotchaContext<AppState, AppConfig>) -> GotchaResult<gotcha::axum::Router> {
        Self::builder(&context)
            .finish_router(|router, context| {
                // The `/embed/{id}/*` proxy is composed here rather than in
                // [`crate::api::routes`] for two reasons: it needs the apps
                // registry, which only exists with the state, and it needs the
                // raw request — websocket upgrades included — which only a
                // tower `Service` sees. Re-registering the fallback puts it in
                // front of the SPA service, which it delegates every non-embed
                // path to, so the static-file behaviour is exactly what
                // `api::routes` set up.
                let router = router.fallback_service(droppen_workbench::apps::embed::fallback(
                    context.state.apps.clone(),
                    crate::static_files::service(),
                ));
                // The authentication guard goes on **here**, after the last
                // `fallback_service`, and that ordering is the whole point.
                // `axum::Router::layer` wraps the routes and the fallback *as
                // they stand when it is called*; mounting the guard inside
                // `crate::api::routes` — where `droppen_http::origin`'s sits —
                // would cover the documented routes and leave `/openapi.json`,
                // `/redoc`, `/scalar`, the SPA fallback and the `/embed/{id}/*`
                // proxy outside it. Those are the first paths anyone without a
                // token would try.
                //
                // Being the outermost layer also puts it in front of the origin
                // guard, which is why it hands `OPTIONS` straight through: a
                // browser sends no credentials on a preflight, and a `401` there
                // would break every cross-origin request before the real one was
                // made.
                let router = router.layer(droppen_plugins::routes::cloud_plugin_layer(context.state.plugins.clone()));
                let router = router.layer(droppen_auth::layer(context.state.drive.auth.clone()));
                // Outside even that: a request addressed to a name this server
                // does not answer to (`droppen_http::origin`, "Which names the
                // server answers to") reaches nothing, the exempt sign-in routes
                // included.
                router.layer(droppen_http::origin::host_layer(Arc::new(droppen_http::origin::HostPolicy::from_env(
                    &context.config.server.host,
                ))))
            })
            .into_router(context)
    }

    /// Bind, serve, and stop on the first SIGINT/SIGTERM.
    pub async fn run_server(self) -> GotchaResult<()> {
        self.prepare().await?.serve_until_signalled().await
    }

    /// Load configuration, build state and routes, and bind the listener.
    ///
    /// Split out of `run_server` so the integration tests can take the address
    /// the server actually got — which `serve_until_signalled` keeps to itself.
    pub async fn prepare(self) -> GotchaResult<Prepared> {
        gotcha::default_logger()?;
        let config = self.config().await?;

        // Ownership first, before anything reads — let alone adopts — a shim
        // socket, a cursor file or a run record. A second server on the same
        // instance stops here with a message naming the holder — and, because
        // the error stays typed rather than becoming a message, with the exit
        // code `up` reads as "wait for the holder" instead of "bad binary".
        let paths = Paths::for_instance(config.app.home(), &config.app.instance());
        let dirs = InstanceDirs::new(&paths.data_dir(), &config.app.instance()).map_err(GotchaError::message)?;
        let lock = if self.skip_lock {
            None
        } else {
            let lock = InstanceLock::acquire(&dirs).map_err(crate::supervisor::typed_instance_error)?;
            tracing::info!(instance = dirs.name(), lock = %lock.path().display(), "instance locked");
            Some(Arc::new(lock))
        };
        // `skip_lock` still needs the tree to exist: `state` builds a terminal
        // registry rooted in it either way.
        dirs.create().map_err(GotchaError::message)?;

        let state = self.state(&config).await?;
        if let Some(lock) = &lock {
            // The handler that replaces the binary needs to ask whether this
            // claim still holds; a state built without a lock (the tests'
            // in-process servers) leaves the cell empty and that handler
            // refuses.
            let _ = state.lock.set(Arc::downgrade(lock));
        }
        // Adoption is the first thing the *owner* does, and it happens before
        // the listener exists: `GET /api/terminals` must never answer from a
        // half-scanned instance directory.
        //
        // "Before the listener" is bounded, though, and deliberately so.
        // [`droppen_workbench::terminals::Registry::readopt_all`] gives the whole instance
        // directory one budget and lets whatever is still handshaking outlive
        // it; a shim that has wedged costs seconds, and a boot that waited for
        // all of them is a server that never starts. The terminals that land
        // late register themselves and simply show up a moment after the first
        // list — which is the trade this makes: a tab that appears late, rather
        // than a server that does not appear at all.
        //
        // It is also gated on the lock, and that gate is load-bearing rather
        // than tidy. A test's throwaway server runs in-process, often on a
        // developer's machine while the real one is up; without the gate it
        // would attach to that server's live shims, advance their cursors and
        // sweep the sidecars of any it could not reach. Adoption without
        // ownership is exactly the thing this whole module exists to prevent.
        if let Some(held) = &lock {
            // The flock is on the inode; a deleted or replaced lock file means
            // the claim no longer keeps anyone else out. Adopting under a lost
            // claim is how two servers end up owning one shim, so a lost lock
            // skips adoption entirely — the server still serves, it just
            // touches nothing that needs ownership.
            if let Err(lost) = held.verify_still_held() {
                tracing::error!(%lost, "instance lock lost before adoption; skipping all adoption");
            } else {
                // Also gated on the lock, and for the same reason everything below
                // is: a throwaway server sweeping `<data>/bin` would delete the
                // staging file of an upgrade the real server has in flight. At
                // boot as well as before each upgrade, because the two catch
                // different things: this one clears a file left by a process that
                // was killed outright, and the per-upgrade one keeps a server that
                // is never restarted from accumulating them.
                crate::selfupdate::store::BinStore::new(&paths).sweep_staging();
                // An adoption by an earlier build, interrupted between its copy
                // and its rename, leaves a full transcript nothing will ever
                // list.
                droppen_provider_claude_code::sessions::claude::continuation::sweep_partial_continuations(&paths);
                // Who this server is, minted once and kept for ever after.
                // Under the lock like everything else here: it writes to the
                // instance's database, and a throwaway in-process server must
                // not mint an identity into the real one's file. The composer
                // store tells this server's runs from another's by its uuid
                // (below); see [`droppen_instance::identity`] for the rest.
                let identity = droppen_instance::identity::ensure(&paths);
                // The directories the user adopted for a CLI found off the
                // PATH, back on every child's PATH. Under the lock because the
                // PATH is the whole process's: a throwaway in-process server
                // must not rewrite it.
                state.setup.apply_overlay();
                // A codex thread this instance made before claims existed has a
                // registry entry and no claim, which is exactly a thread the
                // sibling instances still list. Mirroring the registry out here
                // means each instance's own boot is what withdraws its threads
                // from everybody else's list; pruning then runs concurrently
                // with adoption so boot completes with stale claims already dropped.
                droppen_provider_codex::sessions::codex_claims::migrate(&paths).await;
                // What an earlier run that died left of the extra MCP servers'
                // processes: nothing adopts them (their clients went with it),
                // so they are stopped, before anything below can start one. An
                // owner's move, like the adoptions: a throwaway server must not
                // stop the real one's.
                state.drive.mcp.reclaim_hosted();
                // What an earlier run of this server that died left counted
                // of the messages it had on their way: never settled, it would
                // keep their sessions' composer marks for ever. An owner's move
                // too: only with the lock held have this server's other runs
                // surely ended. They are told from another server's by its
                // identity, not its name, which a server with a data directory
                // of its own can share; without one, nothing is forgotten.
                match &identity {
                    Some(identity) => {
                        let reclaimed = state.drive.composer.reclaim_exited_runs(&identity.uuid);
                        if reclaimed > 0 {
                            tracing::info!(sessions = reclaimed, "forgot the messages an earlier run left on their way");
                        }
                    }
                    None => tracing::warn!("this server's identity is unknown; what its earlier runs left on their way is kept"),
                }
                let (adopted_terminals, runs, adopted_apps, _) = tokio::join!(
                    state.terminals.readopt_all(),
                    state.drive.providers.adopt_all(),
                    state.apps.readopt_all(),
                    droppen_provider_codex::sessions::codex_claims::prune(&paths),
                );
                if adopted_terminals > 0 {
                    tracing::info!(adopted = adopted_terminals, "re-adopted surviving terminals");
                }
                if !runs.is_empty() {
                    tracing::info!(
                        recovered = runs.recovered,
                        finished = runs.finished,
                        deferred = runs.deferred,
                        "re-adopted surviving agent runs"
                    );
                }
                if adopted_apps > 0 {
                    tracing::info!(adopted = adopted_apps, "re-adopted surviving apps");
                }
                // Snapshot pre-boot owned Claude ids BEFORE the server starts
                // accepting requests so the background boot prune below can
                // never race a freshly spawned session whose transcript has
                // not hit disk yet.
                let pre_boot_claude_owned = droppen_provider_claude_code::sessions::claude::ClaudeCodeSessions
                    .owned_ids(&paths)
                    .await;
                // After `adopt_all` so live residents are visible: drop
                // confirmed-orphan per-session `composer_prefs` and
                // `agent_names` rows in capped batches in the background, and
                // then tidy `owned_sessions` ONLY for pre-boot sessions whose
                // metadata has already been cleared (so deferred batches keep
                // ownership across subsequent boots until fully drained).
                {
                    let drive = state.drive.clone();
                    let prune_paths = paths.clone();
                    let cancel = state.cancel.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            () = cancel.cancelled() => {}
                            () = async move {
                                let _ = drive.prune_orphaned_session_metadata().await;
                                let mut keep_claude_ids: std::collections::HashSet<String> =
                                    std::collections::HashSet::new();
                                for key in drive
                                    .composer
                                    .session_keys()
                                    .into_iter()
                                    .chain(droppen_sessions::agent_names::all(&prune_paths).into_keys())
                                    .chain(drive.providers.driver_states().local_resident_keys())
                                {
                                    if let Some(id) = key.strip_prefix("claude/") {
                                        keep_claude_ids.insert(id.to_string());
                                    }
                                }
                                droppen_provider_claude_code::sessions::claude::ClaudeCodeSessions
                                    .prune_owned_candidates(&prune_paths, &pre_boot_claude_owned, &keep_claude_ids)
                                    .await;
                            } => {}
                        }
                    });
                }
                // Inside the lock for the same reason every adoption above is,
                // and it is the sharpest case of the rule: this loop *starts
                // CLIs*. Every integration test builds a throwaway in-process
                // server on a developer's machine; a runner outside this gate
                // would have each of them fire the user's real nine-o'clock
                // task. Acting on a schedule without owning the instance is
                // exactly the thing this block exists to prevent.
                //
                // Awaited, because it first takes in the tasks an older
                // binary left and gives each schedule its next time: the
                // listener is bound further down, so no request sees the list
                // from before that.
                droppen_drive::schedule::runner::spawn(&droppen_drive::schedule::ScheduleState::from_ref(&state)).await;
                // The quota fallback probe starts CLIs as well — against the
                // usage logins every instance on this machine shares — so it
                // sits behind the same gate. It only probes a login nothing has
                // read for a while, and never one another process is probing.
                droppen_accounts::quota::spawn_fallback_ticker(state.drive.quota.clone(), state.drive.accounts.clone(), state.cancel.clone());
                // And the retention pass, which deletes archived session data
                // once its window has passed. Under the same lock: two servers
                // deleting one transcript is avoidable, and the pass also has
                // to stop when the claim is lost.
                crate::archived_retention::spawn(
                    held.clone(),
                    state.paths.clone(),
                    state.drive.providers.clone(),
                    state.refresh.clone(),
                    state.cancel.clone(),
                );
            }
        }
        let cancel = state.cancel.clone();
        let desktop_app = state.desktop_app;
        let auth_for_link = state.drive.auth.clone();
        let host = config.server.host.clone();
        let cloud = state.cloud.control.clone();
        let link_settings = state.cloud.clone();
        let drive_for_link = state.drive.clone();
        let aggregator_switch = state.cloud.aggregator_switch();
        let listen_port = state.listen_port.clone();
        let cleanups = Cleanups {
            feeds: state.feeds.clone(),
            global: state.global.clone(),
            terminals: state.terminals.clone(),
            apps: state.apps.clone(),
            mcp: state.drive.mcp.clone(),
        };

        // The router, assembled the way gotcha assembles it: the documented
        // routes, then — in `finish_router`, now that the state exists — the
        // `/embed` fallback and the authentication and host guards. See
        // [`RemoteHandApp::router`].
        let router = Self::router(GotchaContext::new(state, config.clone()))?;

        let bind = format!("{}:{}", config.server.host, config.server.port);
        let listener = TcpListener::bind(&bind)
            .await
            .map_err(|source| GotchaError::Bind { addr: bind.clone(), source })?;
        let addr = listener.local_addr().map_err(GotchaError::Io)?;
        // The address the desktop app's window is at, `127.0.0.1:<port>`, is
        // what the first-run guide's install routes check a request against
        // (`http::app_window`). Recorded once, here; before this, nothing
        // counts as the app's window.
        listen_port
            .set(addr.port())
            .expect("the listen port is recorded once, by the boot that bound it");
        // Same rule: the port file says where *the owner* is listening, and a
        // throwaway server writing its own would send every reader somewhere
        // that is about to stop existing.
        if lock.is_some() {
            dirs.write_port(addr.port());
            // Who may use the page, said where the person starting the server
            // reads: a loud warning when nobody is asked, and — when there is
            // no account yet — the one-time setup code for the first one.
            // Only the owner: a throwaway server must not mint a code into the
            // real one's file, nor shout about a port nobody will use.
            let url = droppen_auth::setup::local_url(&host, addr.port());
            if auth_for_link.is_off() {
                warn_auth_off(&url);
            } else {
                // Not on the desktop app's instance, which never leaves its
                // setup state (its account is app-internal): a code on file
                // there would let any process of that user make an account. Its
                // first account is made on a page the app opens as the owner
                // (`droppen_auth::local_open`, "Not on the desktop app's
                // instance").
                if desktop_app {
                    droppen_auth::setup::remove_code_file(&droppen_auth::setup::code_file(&paths));
                } else {
                    auth_for_link.setup.arm_for(&paths, url);
                }
                auth_for_link.in_setup().await;
                // The local capability: `remote-hand-server open` asks this
                // socket — which only the OS user running this server can
                // reach — for a one-time token that opens the page signed in
                // as this device's owner (`droppen_auth::local_open`).
                let page = droppen_auth::local_open::page_url(addr);
                if let Err(error) = droppen_auth::local_open::ControlSocket::of(&paths).serve(auth_for_link.clone(), page, desktop_app, cancel.clone()) {
                    tracing::error!(%error, "{}", control_socket_failure(droppen_base::program::Name::invoked()));
                }
                // And again every few seconds, so that an account made or
                // removed with the CLI while this server runs ends — or
                // begins — the setup state's code without any request having
                // to change state to notice. Leaving the setup state (and
                // booting outside it) is also when the device's owner stops
                // being one: its sessions go — so that removing every account
                // later cannot bring an old one back — and a Droppen link it
                // signed in passes to the first account.
                tokio::spawn({
                    let auth = auth_for_link.clone();
                    let link_settings = link_settings.clone();
                    let cancel = cancel.clone();
                    async move {
                        let mut tick = tokio::time::interval(droppen_auth::SETUP_TICK);
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        let mut was_setup = None;
                        loop {
                            tokio::select! {
                                () = cancel.cancelled() => break,
                                _ = tick.tick() => {
                                    let setup = auth.in_setup().await;
                                    if !setup && was_setup != Some(false) {
                                        let ended = auth.sessions.revoke_user(droppen_auth::LOCAL_OWNER, None).await;
                                        if ended > 0 {
                                            tracing::info!(ended, "this device has an account: the owner's open pages are signed out");
                                        }
                                        link_settings.hand_over_from_local_owner(&auth.users).await;
                                    }
                                    was_setup = Some(setup);
                                }
                            }
                        }
                    }
                });
            }
            // The cloud agent's link to its hub — only by the owner (never a
            // throwaway in-process server), and at boot only for an enrolled
            // instance: one that was never enrolled starts nothing here. From
            // now on the local settings can enroll it, and start or stop the
            // link, without a restart.
            cloud.attach(droppen_agent::link::LinkEnv {
                addr,
                credential: auth_for_link.internal_credential().to_string(),
                streams: Arc::new(crate::stream_source::SessionStreams::new(
                    drive_for_link.paths.clone(),
                    drive_for_link.transcripts.clone(),
                    drive_for_link,
                )),
                host: Arc::new(PushLinkHost),
                cancel: cancel.clone(),
                aggregator_switch,
            });
            // A device linked to Droppen reaches other devices from its page;
            // with authentication off that page answers anyone, so the link
            // stays down until it is back on.
            if auth_for_link.is_off() {
                tracing::warn!("authentication is off: not connecting this device's Droppen link");
            } else {
                cloud.start_if_enrolled().await;
            }
        }
        Ok(Prepared {
            addr,
            listener,
            router,
            cancel,
            cleanups,
            auth: auth_for_link,
            _lock: lock,
        })
    }
}

impl Prepared {
    /// The token that stops this server; also lives in every handler's state.
    pub fn cancel(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// The live session feeds, so a caller driving the server itself can assert
    /// they were torn down.
    pub fn feeds(&self) -> std::sync::Arc<FeedRegistry> {
        self.cleanups.feeds.clone()
    }

    /// The shared session-list feed, for the same reason.
    pub fn global(&self) -> std::sync::Arc<GlobalFeed> {
        self.cleanups.global.clone()
    }

    /// Everything the shutdown supervisor would tear down. A caller driving the
    /// server itself (the integration tests) reaches the subsystem registries
    /// through this, and can run the teardown by hand.
    pub fn cleanups(&self) -> Cleanups {
        self.cleanups.clone()
    }

    /// Serve in a task, and stop on the first SIGINT/SIGTERM.
    ///
    /// The instance stays claimed until this process exits, not merely until
    /// the serve task ends; see [`Prepared::claim_for_process`].
    pub async fn serve_until_signalled(self) -> GotchaResult<()> {
        self.claim_for_process();
        tracing::info!(addr = %self.addr, "Droppen server listening");
        let cancel = self.cancel.clone();
        let cleanups = self.cleanups.clone();
        let mut server = tokio::spawn(self.serve_task());

        tokio::select! {
            // The server stopped on its own (bind lost, accept loop failed).
            result = &mut server => return join(result),
            () = shutdown::supervise(cancel, cleanups) => {}
        }

        // Cancelled: let in-flight requests finish, but never hang on one.
        match tokio::time::timeout(DRAIN_GRACE, server).await {
            Ok(result) => join(result),
            Err(_) => {
                tracing::warn!("drain timed out; exiting anyway");
                Ok(())
            }
        }
    }

    /// Keep this server's instance claim until the process exits.
    ///
    /// The serve task lets go of its claim when it returns. That suits a server
    /// stopped inside a process that goes on running, which is what the
    /// integration tests do between a halt and the next boot, after
    /// cancelling it and running its cleanups. It does not suit the production
    /// server, whose process can go on for a while after the serve task has
    /// returned. When the serve task fails on its own, nothing has cancelled
    /// the background tasks, and the scheduler's `fire` writes the instance
    /// directory. Meanwhile `up` (`crate::supervisor`) starts a successor as
    /// soon as the flock is free, because it counts on the flock going only
    /// when its holder dies. Held here, it does.
    ///
    /// A static rather than a handle for `main` to keep: both callers of
    /// [`RemoteHandApp::run_server`] (`serve` and `agent run`) return straight
    /// into the end of `main`, so "until the process exits" is the lifetime
    /// needed either way, and a static cannot be dropped early by a caller.
    fn claim_for_process(&self) {
        if let Some(lock) = &self._lock {
            PROCESS_CLAIMS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(lock.clone());
        }
    }

    /// Serve until the token is cancelled, without installing a signal handler.
    /// Used by the integration tests.
    pub fn serve_task(self) -> impl std::future::Future<Output = std::io::Result<()>> + Send {
        let Prepared {
            listener,
            router,
            cancel,
            auth,
            _lock,
            ..
        } = self;
        async move {
            // `_lock` is moved in deliberately: the instance stays claimed for
            // as long as this server is serving. A production server keeps it
            // past that, until its process exits (`claim_for_process`).
            let _lock = _lock;
            // With the peer address, which `auth::guard` needs to accept the
            // cloud agent's bridge only from loopback.
            let served = gotcha::axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move { cancel.cancelled().await })
                .await;
            // A deletion of the other devices' copies still running (the
            // aggregator turned off just before) gets a moment to finish.
            droppen_agent::aggregator::finish_deletions(std::time::Duration::from_secs(5)).await;
            // A setup code is only good while its server runs; the file must
            // not outlive it and be read back as if it still worked.
            auth.setup.disarm();
            served
        }
    }
}

/// The warning a server with authentication switched off starts with: on
/// standard error, where the person who started it looks, and in the log.
fn warn_auth_off(url: &str) {
    let rule = "!".repeat(72);
    eprintln!(
        "\n{rule}\n  Droppen: LOCAL AUTHENTICATION IS OFF (auth.enabled = false).\n\n  Anyone who can reach {url}\n  has full access to this device: its files, its shells and the AI\n  CLIs it runs, with no login. This is for development and tests only.\n  Remove auth.enabled / APP_AUTH__ENABLED to require a login.\n{rule}\n"
    );
    tracing::warn!(
        url,
        "local authentication is off (auth.enabled = false): every route answers anyone who can reach the port"
    );
}

fn join(result: Result<std::io::Result<()>, tokio::task::JoinError>) -> GotchaResult<()> {
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(GotchaError::Io(error)),
        Err(error) => Err(GotchaError::message(error)),
    }
}

/// Every CLI's transcripts, for whatever lists or reads sessions. Each reader
/// names its own [`Source`]; this is the one place that names all of them.
pub fn transcript_sources() -> TranscriptSources {
    let mut sources = TranscriptSources::default();
    sources.register(Arc::new(droppen_provider_claude_code::sessions::claude::ClaudeCodeSessions));
    sources.register(Arc::new(droppen_provider_codex::sessions::codex::CodexSessions));
    sources.register(Arc::new(droppen_provider_agy::sessions::sessions()));
    sources.register(Arc::new(droppen_provider_acp::sessions::sessions()));
    sources
}

/// Every CLI this server drives, over the runs they read their state from.
/// Each provider names its own [`Source`]; this is the one place that names
/// all of them.
pub fn register_providers(providers: &mut ProviderRegistry, registry: &Arc<InjectionRegistry>) {
    providers.register(Arc::new(droppen_provider_claude_code::resident::ClaudeCode::new(registry.clone())));
    providers.register(Arc::new(droppen_provider_codex::app_server::Codex::new(registry.clone())));
    providers.register(Arc::new(droppen_provider_agy::Agy::new(registry.clone())));
    providers.register(Arc::new(droppen_provider_acp::Acp::new(registry.clone())));
}

/// Every CLI's login, as the accounts are handed them: the one place that
/// names each provider's own implementation.
pub fn logins() -> Logins {
    Logins {
        claude: Arc::new(ClaudeCodeLogin),
        codex: Arc::new(CodexLogin),
        agy: Arc::new(AgyLogin),
    }
}

/// The drivers' alerts, sent by [`droppen_notify::push`]: Web Push to every subscribed
/// browser, and the Bark endpoint too for a question or a rotation. Each push
/// function spawns its sending and returns, as [`droppen_provider::Alerts`] asks.
struct PushAlerts {
    /// What the alerts read the session's row through.
    transcripts: TranscriptSources,
}

impl droppen_provider::Alerts for PushAlerts {
    fn turn(&self, paths: Arc<Paths>, source: Source, id: String, outcome: InjectionRunState, error: Option<String>, _interrupted: bool, driver: DriverStates) {
        droppen_notify::push::notify_turn(paths, self.transcripts.clone(), source, id, outcome, error, driver);
    }

    fn question(&self, paths: Arc<Paths>, source: Source, id: String, question: String) {
        droppen_notify::push::notify_question(paths, self.transcripts.clone(), source, id, question);
    }

    fn rotation(&self, paths: Arc<Paths>, source: Source, id: String, outcome: RotationOutcome, trigger: RotationTrigger, text: String) {
        droppen_notify::push::notify_rotation(paths, self.transcripts.clone(), source, id, outcome, trigger, text);
    }

    fn retire_timeout(&self, paths: Arc<Paths>, source: Source, id: String, message: String) {
        droppen_notify::push::notify_retire_timeout(paths, self.transcripts.clone(), source, id, message);
    }
}

/// The link's push channels, as [`droppen_notify::push`] runs them: the VAPID renewal
/// in the instance's state database, and the account alerts to Web Push and
/// Bark. `notify_account_change` spawns its sending and returns, as
/// [`droppen_agent::link::LinkHost::account_change`] asks.
pub(crate) struct PushLinkHost;

impl droppen_agent::link::LinkHost for PushLinkHost {
    fn renew_push_keys<'a>(&'a self, paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
        Box::pin(droppen_notify::push::store::renew_vapid(paths))
    }

    fn account_change(&self, paths: Arc<Paths>, title: String, body: String) {
        droppen_notify::push::notify_account_change(paths, title, body);
    }
}

/// The plugin host's status, for the session-list socket's opening `settings`
/// frame: the same reading `/api/settings` takes.
pub(crate) struct PluginHost(pub(crate) Arc<droppen_plugins::Plugins>);

impl droppen_drive::feed::global::PluginStatuses for PluginHost {
    fn status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
        Box::pin(self.0.status_async())
    }

    fn cloud_status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
        Box::pin(self.0.cloud_status_async())
    }

    fn is_cloud_enabled<'a>(&'a self, id: &'a str) -> futures_util::future::BoxFuture<'a, bool> {
        let id = id.to_string();
        Box::pin(self.0.is_cloud_enabled_async(id))
    }
}

/// The notify channel, as a claude spawn's environment gains it: the
/// `droppen-notify` program on its `PATH`, this server's address and a token
/// for the session, when the channel is on (see [`droppen_notify::notify::inject`]).
pub(crate) struct NotifyDecoration {
    /// Where the channel's settings and secret are stored.
    paths: Arc<Paths>,
    /// This server's own instance directory: its port and the program.
    instance: InstanceDirs,
    /// Which of the schedule tools a session's agent bus offers.
    schedules: droppen_http::config::AgentSchedules,
}

impl NotifyDecoration {
    /// [`NotifyDecoration::offering`] all of them.
    #[cfg(test)]
    pub(crate) fn new(paths: Arc<Paths>, instance: InstanceDirs) -> Arc<Self> {
        Self::offering(paths, instance, droppen_http::config::AgentSchedules::Manage)
    }

    /// The channel of the server at `paths` and `instance`, its sessions
    /// offered what `schedules` says of the schedule tools.
    pub(crate) fn offering(paths: Arc<Paths>, instance: InstanceDirs, schedules: droppen_http::config::AgentSchedules) -> Arc<Self> {
        Arc::new(Self { paths, instance, schedules })
    }
}

impl droppen_provider::SpawnDecoration for NotifyDecoration {
    fn decorate<'a>(&'a self, source: Source, id: &'a str, env: &'a mut droppen_base::process_env::Env) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(droppen_notify::notify::inject::decorate(&self.paths, &self.instance, source, id, env))
    }

    fn mcp_servers<'a>(&'a self, source: Source, id: &'a str) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        Box::pin(async move {
            droppen_drive::agents::mcp_server_for(&self.paths, &self.instance, self.schedules, source, id)
                .await
                .into_iter()
                .collect()
        })
    }

    fn extra_mcp_servers<'a>(&'a self, source: Source, id: &'a str, agent: &'a str) -> futures_util::future::BoxFuture<'a, droppen_provider::ExtraMcp> {
        Box::pin(droppen_drive::mcp::attach::extra_for(&self.paths, &self.instance, source, id, agent))
    }

    fn extra_mcp_specs<'a>(&'a self, agent: &'a str) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        Box::pin(async move { droppen_drive::mcp::attach::specs_for(&self.paths, agent) })
    }

    fn rehydrate_mcp_lease(
        &self,
        source: Source,
        id: &str,
        agent: &str,
        tokens: &[String],
    ) -> Option<std::sync::Arc<dyn droppen_provider::McpLease>> {
        droppen_drive::mcp::attach::rehydrate_lease(&self.paths, &self.instance, source, id, agent, tokens)
    }

    fn pending_mcp_servers<'a>(&'a self, _source: Source) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        Box::pin(async move {
            droppen_drive::agents::pending_mcp_server_for(&self.paths, &self.instance, self.schedules)
                .await
                .into_iter()
                .collect()
        })
    }
}

/// The link's streams read the account bindings, the drivers and the drafts
/// from the drive, as the session list does.
impl crate::stream_source::LiveSessions for droppen_drive::Drive {
    fn bindings(&self) -> futures_util::future::BoxFuture<'_, std::collections::BTreeMap<String, String>> {
        Box::pin(self.accounts.session_account_map())
    }

    fn driver_states(&self) -> DriverStates {
        self.providers.driver_states()
    }

    fn drafts(&self, source: Source, id: &str) -> Option<Box<dyn droppen_agent::streams::source::DraftFeed>> {
        self.providers
            .draft_watch(source, id)
            .map(|rx| Box::new(DraftWatch(rx)) as Box<dyn droppen_agent::streams::source::DraftFeed>)
    }
}

/// What the log says when `open`'s control socket cannot be served, in the
/// name this server was run as (unchanged under the old name).
fn control_socket_failure(name: droppen_base::program::Name) -> String {
    name.rewrite("cannot listen on the control socket; `remote-hand-server open` will not work").into_owned()
}

/// A claude session's draft, as its driver publishes it.
struct DraftWatch(tokio::sync::watch::Receiver<droppen_provider::drafts::Draft>);

impl droppen_agent::streams::source::DraftFeed for DraftWatch {
    fn changed(&mut self) -> futures_util::future::BoxFuture<'_, bool> {
        Box::pin(async move { tokio::sync::watch::Receiver::changed(&mut self.0).await.is_ok() })
    }

    fn seen(&mut self) -> droppen_agent::streams::source::Draft {
        let draft = self.0.borrow_and_update().clone();
        droppen_agent::streams::source::Draft {
            v: draft.v,
            body: serde_json::to_value(&draft).unwrap_or(serde_json::Value::Null),
        }
    }
}

#[cfg(test)]
mod tests;

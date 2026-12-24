//! Local accounts: who may talk to this server at all.
//!
//! Without this layer the answer is "anybody who can reach the port", which is
//! defensible for a loopback binding and indefensible for anything else: the API
//! can read and write every file under `$HOME`, open interactive shells, and
//! drive the local CLIs. What sits in front of all of that is deliberately
//! small:
//!
//! * [`users`] — argon2id password hashes in
//!   `<data>/instances/<name>/users.json`, one account set per instance, so an
//!   instance handed to somebody else is a login handed to somebody else and
//!   nothing more;
//! * [`sessions`] — bearer tokens, stored as `sha256(token)` in the *instance*
//!   directory, absolute seven-day expiry;
//! * [`tickets`] — short-lived, scoped credentials for websockets and image
//!   URLs, the two places a browser cannot send a header;
//! * [`lockout`] — five wrong passwords and the account rests for five minutes;
//! * [`setup`] — the setup state of an instance with no account, and the
//!   one-time code that creates the first one from its page;
//! * [`local_open`] — the local capability: a control socket only this OS user
//!   can reach, through which `remote-hand-server open` gets a one-time token
//!   that opens the page signed in as this device's owner;
//! * [`routes`] — the ten operations under `/api/auth/`;
//! * [`cli`] — `remote-hand-server user add|list|passwd|rm`, the local-admin
//!   path to an account that needs no code: whoever has a shell here is trusted.
//!
//! A name in backticks such as `cloud` or `notify` in these docs is a module
//! of the server, which this crate cannot link to.
//!
//! # Where the guard is mounted, and why it matters
//!
//! [`layer`] goes on in `app::RemoteHandApp::prepare`, **after** the
//! last `fallback_service`. `axum::Router::layer` wraps the routes and the
//! fallback *as they stand when it is called*, so a guard registered inside
//! `api::routes` — where [`droppen_http::origin`]'s is — would cover the
//! documented routes and miss `/openapi.json`, `/redoc`, `/scalar`, the SPA
//! fallback and the `/embed/{id}/*` proxy. Those are exactly the paths an
//! unauthenticated caller would try first.
//!
//! # Who has to log in
//!
//! Every request proves who it is, wherever it comes from. Nothing is trusted
//! because of its peer address or its `Host`: a TCP forwarder (`ssh -R`, frp,
//! a "share with LAN" proxy) makes a stranger's connection arrive from
//! loopback, with whatever `Host` the stranger likes.
//!
//! | instance | how a browser gets in |
//! |---|---|
//! | a user account exists | login |
//! | no user account (app-internal ones don't count) | local-open (`remote-hand-server open`, or the desktop app), or the one-time setup code |
//! | `auth.enabled = false` | nothing asked — development and tests only |
//!
//! With no user account the instance is in its **setup state** ([`setup`]):
//! nothing answers without a session but the status route, the setup route,
//! the local-open route and the static shell. Two ways out of it:
//!
//! * **local-open** ([`local_open`]): the OS user who runs this server — the one
//!   the AI CLIs run as, who can read everything anyway — asks the running
//!   server for a one-time token over a socket nobody else can reach, and the
//!   page exchanges it for a session of [`LOCAL_OWNER`]. That session is this
//!   device's owner while there is no user account: it can link the device to
//!   Droppen and see what is copied of other devices, and it can make the first
//!   account without the setup code. The moment a user account exists every
//!   local-owner session is revoked, and logging in is the only way in again.
//! * **the setup code** — for a headless server set up from another device's
//!   browser, which proves nothing about being this device's owner.
//!
//! `remote-hand-server user add` on the device needs neither: a shell here is
//! already trusted.
//!
//! `auth.enabled = true` is the default spelled out. `auth.enabled = false`
//! (`APP_AUTH__ENABLED=false`) switches authentication off: every route answers
//! anyone who can reach the port. An explicit escape hatch for development and
//! tests, unsafe anywhere else, and the server says so loudly every time it
//! starts.
//!
//! Accounts are per-instance and are not inherited: an instance created on a
//! machine that has accounts starts in its setup state. [`users`] has the
//! reasoning, and why the machine-wide set an older build kept is left on disk
//! rather than moved or deleted.
//!
//! # What is deliberately *not* behind the guard
//!
//! Five things, and nothing else:
//!
//! * `POST /api/auth/login`, `POST /api/auth/setup`, `POST /api/auth/local-open`
//!   and `GET /api/auth/status` — the three ways in, and the way to ask which
//!   of them there is;
//! * `POST /api/cloud/link/return` — droppen.app's sealed answer to a sign-in
//!   attempt, handed back through the system browser (the desktop app's
//!   browser has no login here). It is its own credential: it opens only with
//!   the attempt's one-off key, held in this process, and its state, which
//!   only the page that opened the attempt was given
//!   (`cloud::link_handoff`); the handler refuses everything else;
//! * `OPTIONS` — answered by [`droppen_http::origin`]'s CORS preflight, which a browser
//!   never sends credentials on;
//! * `GET`/`HEAD` outside `/api/`, minus the three documentation paths — the SPA
//!   shell and its assets, because an unauthenticated browser has to be able to
//!   *draw the login page*;
//! * `/embed/{id}/*` — a capability URL. The id is a v4 uuid (122 bits) that only
//!   `GET /api/apps` hands out, and the proxied VS Code server speaks its own
//!   protocol on paths this server does not model. The residual risk is real and
//!   written down in docs/manual.zh-CN.md: anyone who learns an id reaches that
//!   app.
//!
//! `/openapi.json`, `/redoc`, `/scalar`, `/api/settings`, `/api/push/vapid` and
//! `POST /api/server/self-upgrade` are **not** exempt. The first three describe
//! the attack surface; the last replaces the binary.
//!
//! # The cloud agent's internal credential
//!
//! An enrolled server bridges a device's end-to-end channel to its own
//! loopback listener (`agent::bridge`) so that no handler changes.
//! Those requests carry `x-rh-agent: <credential>`, a random value minted per
//! boot that exists only in this process's memory ([`Auth::internal_credential`]),
//! plus `x-rh-agent-device: <device id>`. [`guard`] accepts the pair **only
//! from a loopback peer** (the listener is served with connect info for this)
//! and then treats the request as `cloud:<device>` — the device the agent
//! authorised against its device chain. Both headers are removed before any
//! handler runs, and a wrong or non-loopback credential is simply no identity.
//!
//! # A third kind of credential, on one route
//!
//! `POST /api/notify` is called by a process *this server spawned* — the
//! `rh-notify` an agent runs — which has no account, no login and no browser to
//! hold a session token. It is nevertheless **not** exempt, and that is the
//! whole point: it reaches out of the machine and onto someone's lock screen, so
//! an open route there would be a spam relay for anything that could reach the
//! port.
//!
//! Instead [`guard`] recognises one more credential on that one path: the keyed,
//! stateless capability `notify::token` mints per session and injects
//! into the spawn's environment. Stateless because a resident CLI outlives the
//! server that started it and cannot be handed a new in-memory table; scoped to
//! one route because it is not an identity and must never satisfy anything that
//! asks who you are. It yields a [`NotifyGrant`] in the request extensions
//! rather than an [`AuthIdentity`], so no handler can mistake one for the
//! other, and the notify handler requires it — which is what keeps the route
//! closed on a server where authentication is off entirely. The guard asks for
//! it through [`CapabilityCredential`], which the entry answers from notify.

pub mod cli;
pub mod local_open;
pub mod lockout;
pub mod routes;
pub mod sessions;
pub mod setup;
pub mod tickets;
pub mod users;

mod middleware;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gotcha::axum::http::{HeaderMap, Method};

use droppen_http::config::AuthSettings;
use droppen_http::identity::{AgentsGrant, AuthIdentity, McpProxyGrant, McpProxyRefusal, NotifyGrant};
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use lockout::{LockoutPolicy, Lockouts};
use middleware::RequestCredentialsExt;
use tickets::Tickets;
use users::UsersStore;

pub use middleware::{guard, is_scoped_capability_token, layer, signed_out_frame, Identity, MaybeIdentity, RETURN_ROUTE};
pub use routes::AuthState;

#[cfg(test)]
use gotcha::axum::extract::Request;
#[cfg(test)]
use gotcha::axum::http::{header, HeaderValue, StatusCode, Uri};
#[cfg(any(test, doc))]
use middleware::exempt;
#[cfg(test)]
use middleware::{is_embed, is_websocket_path, ticket_offered, TicketQueryExt};
#[cfg(test)]
use tickets::TicketScope;

/// How often the server that owns its instance brings the setup code in line
/// with the account store ([`Auth::in_setup`]): an account made with
/// `user add`, or the last one removed with `user rm`, takes effect within
/// this — without the status route having to change anything to notice.
pub const SETUP_TICK: Duration = Duration::from_secs(3);

/// A day, for turning `session_ttl_days` into a duration.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether authentication is on or off; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The default, and `auth.enabled = true`: every request proves who it is.
    Accounts,
    /// `auth.enabled = false` (or [`Auth::new`]'s `disabled`): nothing is
    /// asked of anyone. Unsafe anywhere a stranger can reach the port.
    Off,
}

/// The identity a local-open session speaks for: this device's owner, the OS
/// user who runs the server, while the instance has no user account.
///
/// Not an account name — a colon is not allowed in one ([`users::valid_name`]),
/// so no account can ever be mistaken for it, nor it for an account. Valid only
/// while the instance has no user account ([`Auth::still_valid`]); every session
/// of it is revoked when the first one is made. `cloud` treats it
/// as the manager of the Droppen link, which is the one place outside this
/// module that has to know it exists ([`is_local_owner`]).
pub const LOCAL_OWNER: &str = "local:owner";

/// Whether `username` is the local owner ([`LOCAL_OWNER`]).
pub fn is_local_owner(username: &str) -> bool {
    username == LOCAL_OWNER
}

/// What creating the first account asks of the Droppen link: that a link the
/// device's owner signed in becomes that account's. The link (`cloud`)
/// sits above auth, so it implements this and the entry hands it to the routes
/// ([`AuthState`]).
pub trait LinkHandOver: Send + Sync {
    /// Pass a link the local owner signed in to the first of `users`'
    /// accounts, if there is such a link.
    fn hand_over_from_local_owner<'a>(
        &'a self,
        users: &'a users::UsersStore,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;
}

/// A route-scoped capability verified by [`guard`] (notify, loopback agent
/// bus, or loopback MCP proxy).
///
/// Each subsystem owns its token format, secret, and caller type and sits above
/// auth, so the entry wires one [`CapabilityCredential`] per surface into
/// [`LoopbackCredentials`] and hands that bundle to [`Auth::new`].
pub trait CapabilityCredential<Out>: Send + Sync {
    /// Whether this request targets a route authenticated by this capability.
    /// Checked before any secret read so non-matching routes pay nothing.
    fn matches(&self, method: &Method, path: &str) -> bool;

    /// Verify the request's headers against `paths` and `instance`.
    fn verify<'a>(
        &'a self,
        paths: &'a Paths,
        instance: &'a str,
        headers: &'a HeaderMap,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Out> + Send + 'a>>;

    /// Whether this request renews the capability itself (the MCP proxy's
    /// `POST /api/mcp-proxy/{id}/token`): the one request
    /// [`CapabilityCredential::verify_renewal`] answers for.
    fn is_renewal(&self, _method: &Method, _path: &str) -> bool {
        false
    }

    /// [`CapabilityCredential::verify`] for a renewal, which may take a token
    /// some time past its expiry; for no other request.
    fn verify_renewal<'a>(
        &'a self,
        paths: &'a Paths,
        instance: &'a str,
        headers: &'a HeaderMap,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Out> + Send + 'a>> {
        self.verify(paths, instance, headers)
    }
}

/// A [`CapabilityCredential`] that matches no route and proves nothing.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoCredential;

impl<T: Send + 'static> CapabilityCredential<Option<T>> for NoCredential {
    fn matches(&self, _method: &Method, _path: &str) -> bool {
        false
    }

    fn verify<'a>(
        &'a self,
        _paths: &'a Paths,
        _instance: &'a str,
        _headers: &'a HeaderMap,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<T>> + Send + 'a>> {
        Box::pin(std::future::ready(None))
    }
}

impl CapabilityCredential<Result<McpProxyGrant, McpProxyRefusal>> for NoCredential {
    fn matches(&self, _method: &Method, _path: &str) -> bool {
        false
    }

    fn verify<'a>(
        &'a self,
        _paths: &'a Paths,
        _instance: &'a str,
        _headers: &'a HeaderMap,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<McpProxyGrant, McpProxyRefusal>> + Send + 'a>> {
        Box::pin(std::future::ready(Err(McpProxyRefusal::Invalid)))
    }
}

/// The three route-scoped loopback capabilities wired into [`Auth::new`].
pub struct LoopbackCredentials {
    /// `POST /api/notify` (`rhn1`).
    pub notify: Arc<dyn CapabilityCredential<Option<NotifyGrant>>>,
    /// `/api/agents/*` (`rha1`), loopback-only.
    pub agents: Arc<dyn CapabilityCredential<Option<AgentsGrant>>>,
    /// `/api/mcp-proxy/{id}` (`rhm1`), direct-loopback-only.
    pub mcp_proxy: Arc<dyn CapabilityCredential<Result<McpProxyGrant, McpProxyRefusal>>>,
}

impl LoopbackCredentials {
    /// A bundle that accepts no scoped capability on any route.
    pub fn none() -> Self {
        Self {
            notify: Arc::new(NoCredential),
            agents: Arc::new(NoCredential),
            mcp_proxy: Arc::new(NoCredential),
        }
    }
}

/// Everything the guard and the `/api/auth/*` routes need.
///
/// Hangs off `droppen_drive::Drive`, like every other registry in this server,
/// so two servers in one process cannot see each other's sessions, tickets or
/// failure counts.
pub struct Auth {
    /// This instance's accounts. Not the machine's: see [`users`].
    pub users: UsersStore,
    /// This instance's live logins.
    pub sessions: sessions::SessionsStore,
    /// Live websocket and download tickets.
    pub tickets: Tickets,
    /// Failed-login counters, per account.
    pub lockouts: Lockouts,
    /// The setup state's code and its rate limit.
    pub setup: setup::Setup,
    /// The local-open tokens minted over the control socket.
    pub local_open: local_open::LocalOpen,
    /// One login attempt at a time.
    ///
    /// The lockout is a check-then-act with an argon2id verification in the
    /// middle of it, so it is only a limit at all while the check, the hash and
    /// the record of what the hash said cannot be interleaved with another
    /// attempt's. Held by [`routes::login`] across all three. See the comment
    /// there for why this is a gate rather than a counter claimed up front.
    pub login_gate: tokio::sync::Mutex<()>,
    policy: LockoutPolicy,
    mode: Mode,
    /// Where `notify`'s token secret is stored, and which instance a
    /// session token must have been minted for. Held here rather than reached
    /// through the application state because [`guard`] runs as a layer over the
    /// router and only ever sees this struct.
    paths: Paths,
    instance: String,
    /// Route-scoped loopback capabilities checked by [`guard`].
    capabilities: LoopbackCredentials,
    /// The cloud agent's per-boot loopback credential (hex), see the module docs.
    internal: String,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Auth")
            .field("mode", &self.mode)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Auth {
    /// Build the subsystem for one server.
    ///
    /// `disabled` turns the guard off whatever `settings` say. The server takes
    /// its mode from `auth.enabled` and always passes `false`; the switch stays
    /// for callers that assemble a router of their own and want no guard on it.
    pub fn new(
        paths: &Paths,
        instance: &InstanceDirs,
        settings: &AuthSettings,
        disabled: bool,
        capabilities: LoopbackCredentials,
    ) -> Arc<Self> {
        let mode = match (disabled, settings.enabled()) {
            (true, _) | (_, Some(false)) => Mode::Off,
            (_, Some(true) | None) => Mode::Accounts,
        };
        Arc::new(Self {
            users: UsersStore::new(paths),
            sessions: sessions::SessionsStore::new(paths.instance_db(), DAY * settings.session_ttl_days()),
            tickets: Tickets::new(),
            lockouts: Lockouts::new(),
            setup: setup::Setup::default(),
            local_open: local_open::LocalOpen::default(),
            login_gate: tokio::sync::Mutex::new(()),
            policy: LockoutPolicy {
                attempts: settings.lockout_attempts(),
                window: Duration::from_secs(60) * settings.lockout_minutes(),
            },
            mode,
            paths: paths.clone(),
            instance: instance.name().to_string(),
            capabilities,
            internal: {
                use rand::RngCore;
                let mut bytes = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut bytes);
                droppen_base::text::hex(&bytes)
            },
        })
    }

    /// The per-boot credential the cloud agent's bridge presents on loopback.
    pub fn internal_credential(&self) -> &str {
        &self.internal
    }

    /// The bridged device a request speaks for, if it carries this boot's
    /// internal credential and came from a loopback peer. `None` otherwise.
    fn bridged(&self, headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> Option<AuthIdentity> {
        headers.bridged_identity(&self.internal, peer)
    }

    /// The lockout rules this server was configured with.
    pub fn policy(&self) -> LockoutPolicy {
        self.policy
    }

    /// Whether authentication is switched off (`auth.enabled = false`).
    pub fn is_off(&self) -> bool {
        self.mode == Mode::Off
    }

    /// Whether this instance is in its setup state: authentication not
    /// switched off, and no user account on file. A read, and only a read —
    /// `GET /api/auth/status` asks it, and a `GET` changes nothing.
    pub async fn setup_pending(&self) -> bool {
        !self.is_off() && !self.users.has_users().await
    }

    /// [`Auth::setup_pending`], with the setup code brought in line on the
    /// way: one minted if the state has begun on a server that owns its
    /// instance, the live one dropped if an account has appeared (`user add`).
    /// Asked at boot, every few seconds by the owner's [`SETUP_TICK`] loop,
    /// and by `POST /api/auth/setup`.
    pub async fn in_setup(&self) -> bool {
        let setup = self.setup_pending().await;
        self.setup.refresh(setup);
        setup
    }

    /// Who this request's `Authorization: Bearer` says it is, if anyone.
    ///
    /// The account is re-confirmed on every request rather than trusted from the
    /// session record, which is what makes `user rm` take effect immediately and
    /// everywhere — including in instances this process knows nothing about.
    async fn identify(&self, headers: &HeaderMap) -> Option<AuthIdentity> {
        let token = headers.bearer()?;
        let username = self.sessions.resolve(&token).await?;
        if !self.still_valid(&username).await {
            return None;
        }
        Some(AuthIdentity {
            username,
            token_sha256: Some(sessions::digest_of(&token)),
        })
    }

    /// Whether a session or a ticket of `username` still speaks for anyone: an
    /// account that is still on file, or the local owner while the instance
    /// has no user account (and authentication is on).
    pub async fn still_valid(&self, username: &str) -> bool {
        if is_local_owner(username) {
            return !self.is_off() && !self.users.has_users().await;
        }
        self.users.exists(username).await
    }

    /// Whether the login `digest` still stands for `user`: the session live
    /// (not signed out, revoked, swept or expired) and its identity still
    /// valid ([`Auth::still_valid`]) — what a long-lived socket opened by that
    /// login asks again every [`LOGIN_RECHECK`] ([`Auth::watch_login`]).
    pub async fn login_stands(&self, user: &str, digest: &str) -> bool {
        self.sessions.alive(digest).as_deref() == Some(user) && self.still_valid(user).await
    }

    /// The session a `POST /api/notify` proves it is, if any, as the grant that
    /// carries it.
    async fn notify_caller(&self, headers: &HeaderMap) -> Option<NotifyGrant> {
        self.capabilities.notify.verify(&self.paths, &self.instance, headers).await
    }

    async fn agents_caller(&self, method: &Method, path: &str, headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> Option<AgentsGrant> {
        if !peer.is_some_and(|p| p.ip().is_loopback()) {
            return None;
        }
        if !self.capabilities.agents.matches(method, path) {
            return None;
        }
        self.capabilities.agents.verify(&self.paths, &self.instance, headers).await
    }

    /// The MCP proxy capability of a direct loopback request to the proxy, or
    /// why it has none; `None` for any other request.
    async fn mcp_proxy_caller(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        peer: Option<std::net::SocketAddr>,
    ) -> Option<Result<McpProxyGrant, McpProxyRefusal>> {
        if !peer.is_some_and(|p| p.ip().is_loopback()) {
            return None;
        }
        if !self.capabilities.mcp_proxy.matches(method, path) {
            return None;
        }
        // A token past its expiry renews, and does nothing else.
        if self.capabilities.mcp_proxy.is_renewal(method, path) {
            return Some(self.capabilities.mcp_proxy.verify_renewal(&self.paths, &self.instance, headers).await);
        }
        Some(self.capabilities.mcp_proxy.verify(&self.paths, &self.instance, headers).await)
    }
}

/// How often a long-lived socket opened by a login looks again at whether that
/// login still stands.
pub const LOGIN_RECHECK: Duration = Duration::from_secs(5);

impl Auth {
    /// Resolves once the login a socket was opened by stops standing — signed
    /// out, revoked, its account removed, or (for the local owner) the device's
    /// first account made — immediately for changes in this process and on a
    /// [`LOGIN_RECHECK`] sweep for cross-process changes or expiry; never, for
    /// a socket no login opened. The socket's loop selects on it and closes
    /// with 4401, so ending a login ends what it has open too, not only its
    /// next request.
    pub async fn watch_login(self: Arc<Self>, login: Option<(String, String)>) {
        let Some((user, digest)) = login else {
            return std::future::pending().await;
        };
        let mut revocations = self.sessions.subscribe_revocations();
        let mut user_changes = self.users.subscribe_changes();
        if !self.login_stands(&user, &digest).await {
            return;
        }
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + LOGIN_RECHECK, LOGIN_RECHECK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                Ok(()) = revocations.changed() => {}
                Ok(()) = user_changes.changed() => {}
            }
            if !self.login_stands(&user, &digest).await {
                return;
            }
        }
    }
}

/// Write JSON `0600` through a temp file, atomically.
///
/// The rule — temp, fsync, rename, `0600`, a `0700` directory — is written down
/// once, in [`droppen_base::fsutil::write_private`], where the other private stores of
/// the tree write through it too. Password hashes and session tokens are what
/// this file holds, so none of its steps is optional.
fn write_json_private(path: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    let body = format!("{}\n", serde_json::to_string_pretty(value)?);
    droppen_base::fsutil::write_private(path, body.as_bytes())
}

#[cfg(test)]
mod tests;

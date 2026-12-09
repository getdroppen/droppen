//! The HTTP kit every route module builds on: the error body and its status
//! codes ([`error`]), the extractors that answer a bad request with that body
//! ([`extract`]), the websocket keepalive and bounded sends, the build's
//! identity, and [`substate!`], which lets a subsystem's routes take a state
//! of their own. With it, the server's configuration ([`config`]), the OpenAPI
//! helpers ([`openapi_ext`]) and the guard every `/api/*` request passes
//! ([`origin`]).
//!
//! It sits below the subsystems and the router alike, so a subsystem can
//! answer a request without depending on the router that mounts it. A name in
//! backticks such as `auth` or `api` in these docs is a module of the server,
//! which this crate cannot link to.

use futures_util::SinkExt;
use gotcha::axum::extract::ws::{Message, WebSocket};
use gotcha::axum::http::{header, HeaderMap};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// Extract the non-empty bearer token from an `Authorization: Bearer <token>` header.
///
/// Long-lived and scoped credentials are read from this header and nowhere else:
/// never from a query parameter (which leaks into proxy logs) and never from a
/// cookie (which would make routes forgeable cross-site).
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

// `substate!` and `inline_string_enum!` name everything they expand to through
// `$crate`, so a crate that calls the macros needs no dependency of its own on
// gotcha or serde_json for them.
#[doc(hidden)]
pub use gotcha;

pub mod app_window;
pub mod bridge;
pub mod config;
pub mod error;
pub mod extract;
pub mod identity;
pub mod openapi_ext;
pub mod origin;
pub mod refresh;

// Defined here rather than in whichever subsystem needed it first, because
// gotcha's component registry is flat and keyed by the Rust type name: two
// `SendResult` types anywhere in the crate silently claim the one schema, and
// the winner is whichever the spec walk reaches last — which made the exported
// document flap between runs. The doc comment below becomes the component's
// description in `openapi/openapi.json`, so it stays contract-facing and this
// reasoning stays out of it.
/// The answer to every route that only has to say "done".
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Schematic)]
pub struct SendResult {
    /// Always `true`; a refusal is an error status, not a `false`.
    pub accepted: bool,
}

/// How often a live socket is pinged.
const PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
/// How long a socket may go without a frame from the client before it is dropped.
///
/// Three missed pings. A browser answers a `Ping` with a `Pong` on its own, so a
/// tab that is still there always beats this; what does not is a connection that
/// died without a `FIN` — a laptop that slept, a NAT that forgot, a phone that
/// changed network. Those sockets would otherwise hold a feed watcher (and, for
/// a terminal, a pty) open until the process restarts.
pub(crate) const IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(90);

/// The keepalive half of a websocket loop.
///
/// Every socket in this server is server-to-client except for the terminal's
/// control frames, so without a ping there is nothing to notice a dead peer
/// with: a `send` to a black hole succeeds into the kernel buffer for a long
/// time before it ever fails.
pub struct Heartbeat {
    ticker: tokio::time::Interval,
    idle_limit: std::time::Duration,
    last_seen: tokio::time::Instant,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self::new(PING_INTERVAL, IDLE_LIMIT)
    }
}

impl Heartbeat {
    /// A heartbeat on its own schedule; the defaults are [`Heartbeat::default`].
    pub fn new(interval: std::time::Duration, idle_limit: std::time::Duration) -> Self {
        let start = tokio::time::Instant::now();
        // `interval` fires immediately on its first tick, which would ping a
        // socket that has not finished opening; `interval_at` makes the first
        // one a real delay like every later one.
        let mut ticker = tokio::time::interval_at(start + interval, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            ticker,
            idle_limit,
            last_seen: start,
        }
    }

    /// Resolves when it is time to ping. `false` means the peer has been quiet
    /// for longer than the idle limit and the socket should be dropped.
    ///
    /// Cancel-safe: [`tokio::time::Interval::tick`] is, and nothing else here
    /// awaits.
    pub async fn tick(&mut self) -> bool {
        self.ticker.tick().await;
        self.last_seen.elapsed() < self.idle_limit
    }

    /// Note that the client is still there.
    pub fn saw_frame(&mut self) {
        self.last_seen = tokio::time::Instant::now();
    }
}

/// How long one frame may take to leave before its socket is given up on.
///
/// The bound is per frame: a frame that has not left within it ends the
/// socket, however recently the frame before it went. It is the heartbeat's
/// idle limit, for the same reason: a client that cannot take one frame in
/// that long is as gone as one that has sent nothing for that long. Without a
/// bound, a client that stopped reading altogether parked its socket task on
/// a full TCP window for good, with its queue, and the heartbeat could not
/// fire while the send was waiting. Every socket reads it from
/// the server's `AppState::send_limit`.
pub const SEND_LIMIT: std::time::Duration = IDLE_LIMIT;

/// How long a feed socket's close may take, after its last frame.
///
/// Short, and not [`SEND_LIMIT`]: every send waits until its frame has left,
/// so nothing is queued ahead of the close frame, and a client that is still
/// reading takes it at once. Only one that has stopped reading keeps it
/// waiting, and after a send that already waited out the limit for it, a
/// second full limit would only hold the socket task for nothing.
pub const CLOSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A websocket's write half.
pub type WsSender = futures_util::stream::SplitSink<WebSocket, Message>;

/// Send one frame, and say whether it went: `false` for a closed socket, a
/// frame that did not leave within `limit`, or a server shutting down.
///
/// Biased toward the send, so a frame that can go at once still goes during
/// a shutdown; only one that would have to wait gives way to it.
///
/// Any sink of frames will do: a socket's [`WsSender`], or a test's client
/// that never takes one.
pub async fn send_within<S>(sender: &mut S, message: Message, limit: std::time::Duration, shutdown: &CancellationToken) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    tokio::select! {
        biased;
        sent = tokio::time::timeout(limit, sender.send(message)) => match sent {
            Ok(sent) => sent.is_ok(),
            Err(_) => {
                tracing::info!("websocket: a frame did not leave within {limit:?}; giving the socket up");
                false
            }
        },
        () = shutdown.cancelled() => false,
    }
}

/// Close a websocket's write half: its close frame, unless one went already,
/// and whatever was still queued ahead of it.
///
/// Within `limit` ([`CLOSE_LIMIT`] for the feed sockets), and not at all on a
/// server shutting down, for the reason [`send_within`] is: a client that has
/// stopped reading leaves no room for the close frame either. Biased toward
/// the close, so on shutdown one that can go at once still goes. Nothing
/// waits for the client's answer; the socket is dropped right after.
pub async fn close_within<S>(sender: &mut S, limit: std::time::Duration, shutdown: &CancellationToken)
where
    S: futures_util::Sink<Message> + Unpin,
{
    tokio::select! {
        biased;
        _ = tokio::time::timeout(limit, sender.close()) => {}
        () = shutdown.cancelled() => {}
    }
}

/// The server package's version: what `CARGO_PKG_VERSION` says when the server
/// itself is compiled, read from its manifest by `build.rs`. For the crates the
/// server is made of, whose own `CARGO_PKG_VERSION` is their `0.1.0`, wherever
/// they have to name the release: the user agent `remote-hand/<version>` that
/// Bark's and Web Push's requests carry, say.
pub const PACKAGE_VERSION: &str = env!("DROPPEN_SERVER_VERSION");

/// What this server reports where the contract asks for `nodeVersion`.
pub const RUNTIME_VERSION: &str = concat!("rust/", env!("DROPPEN_SERVER_VERSION"));

/// Exactly which build of the server this is.
///
/// The crate version alone cannot answer the question self-update asks —
/// "is the server I am talking to still the one this page loaded against?" —
/// because during development `0.1.0` is replaced by `0.1.0` all day. So the
/// commit is part of the identity, stamped in by `build.rs`; see there for where
/// it comes from and what happens when there is none.
///
/// This is not the OpenAPI document's version (`API_VERSION` in the server's `api`), which is the
/// *contract*'s and must stay stable across commits or every build would
/// re-generate the exported spec.
pub const SERVER_VERSION: &str = if env!("DROPPEN_BUILD_REV").is_empty() {
    env!("DROPPEN_SERVER_VERSION")
} else {
    concat!(env!("DROPPEN_SERVER_VERSION"), "+g", env!("DROPPEN_BUILD_REV"))
};

/// Node's `process.platform` naming, so the field means the same thing it did.
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// This machine's host name, or an empty one when the system does not say.
pub fn hostname() -> String {
    let mut buffer = vec![0u8; 256];
    // SAFETY: the buffer is owned, correctly sized, and the call only writes a
    // NUL-terminated name into it.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr() as *mut libc::c_char, buffer.len()) };
    if result != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

/// The system's temporary directories, each as named and as it resolves: the
/// one this process was given (`TMPDIR`), `/tmp` and `/var/tmp`, and on macOS
/// `/var/folders`, under which the system gives every user one of their own.
/// A session directory under one is scratch space a harness made and removes
/// again, which the new-session picker does not offer.
///
/// None is `home` or above it: a `TMPDIR` set to the home directory would
/// otherwise take every project out of the picker.
pub fn temp_dirs(home: &std::path::Path) -> Vec<String> {
    // Each directory with what it resolves to, kept together: a home under
    // one names it one way or the other, and both go.
    static ROOTS: std::sync::LazyLock<Vec<Vec<std::path::PathBuf>>> = std::sync::LazyLock::new(|| {
        let mut named = vec![std::env::temp_dir()];
        if cfg!(unix) {
            named.extend(["/tmp", "/var/tmp"].map(std::path::PathBuf::from));
        }
        if cfg!(target_os = "macos") {
            named.push("/var/folders".into());
        }
        named
            .into_iter()
            .map(|dir| {
                // Resolved once, at the first ask: local directories that do
                // not move while the server runs. Collected from its
                // components to drop a trailing `/`, which `TMPDIR` has.
                let real = std::fs::canonicalize(&dir).ok();
                let mut both: Vec<std::path::PathBuf> = Vec::new();
                for root in std::iter::once(dir)
                    .chain(real)
                    .map(|root| root.components().collect::<std::path::PathBuf>())
                {
                    if root.parent().is_some() && !both.contains(&root) {
                        both.push(root);
                    }
                }
                both
            })
            .collect()
    });
    let mut dirs: Vec<String> = Vec::new();
    for both in ROOTS.iter().filter(|both| !both.iter().any(|root| home.starts_with(root))) {
        for root in both {
            let root = root.to_string_lossy().into_owned();
            if !dirs.contains(&root) {
                dirs.push(root);
            }
        }
    }
    dirs
}

/// Makes a subsystem's sub-state extractable as `State<XState>`, invoked next
/// to the sub-state's definition: `substate!(XState)`.
///
/// gotcha hands handlers a `GotchaContext<S, AppConfig>`, so a sub-state needs
/// `FromRef` from that context as well as the `FromRef<S>` the entry writes
/// from `AppState`. A blanket impl for every `T: FromRef<S>` would overlap
/// axum's `impl<T: Clone> FromRef<T> for T`. Once a subsystem is a crate of its
/// own, the entry cannot write the impl per sub-state either: `GotchaContext`
/// and the sub-state are both foreign there, which the orphan rule forbids. The
/// sub-state's own crate may, so it generates the impl here, generic over `S`.
#[macro_export]
macro_rules! substate {
    ($t:ty) => {
        impl<S: Clone + Send + Sync + 'static> $crate::gotcha::axum::extract::FromRef<$crate::gotcha::GotchaContext<S, $crate::config::AppConfig>> for $t
        where
            $t: $crate::gotcha::axum::extract::FromRef<S>,
        {
            fn from_ref(context: &$crate::gotcha::GotchaContext<S, $crate::config::AppConfig>) -> Self {
                <$t as $crate::gotcha::axum::extract::FromRef<S>>::from_ref(&context.state)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn heartbeat() -> Heartbeat {
        Heartbeat::new(Duration::from_secs(30), Duration::from_secs(90))
    }

    #[test]
    fn the_temp_dirs_are_the_systems_as_named_and_resolved_and_never_hold_the_home() {
        let tmp: std::path::PathBuf = std::env::temp_dir().components().collect();
        let real = std::fs::canonicalize(&tmp).expect("the temp dir resolves");
        let named = |path: &std::path::Path| path.to_string_lossy().into_owned();

        let dirs = temp_dirs(std::path::Path::new("/nowhere/home/someone"));
        assert!(dirs.contains(&named(&tmp)), "{dirs:?} names {tmp:?}");
        assert!(dirs.contains(&named(&real)), "{dirs:?} names what it resolves to");
        if cfg!(unix) {
            assert!(dirs.contains(&"/tmp".to_string()));
        }
        assert!(
            dirs.iter().all(|dir| dir != "/" && !dir.ends_with('/')),
            "no root, no trailing slash: {dirs:?}"
        );

        // A home in the temp dir, however it is named: that temp dir is not one.
        for home in [tmp.join("home"), real.join("home"), tmp.clone()] {
            let dirs = temp_dirs(&home);
            assert!(!dirs.contains(&named(&tmp)) && !dirs.contains(&named(&real)), "{home:?}: {dirs:?}");
        }
    }

    /// The first tick is a real delay: pinging the instant a socket opens would
    /// race the client's own handshake bookkeeping for nothing.
    #[tokio::test(start_paused = true)]
    async fn the_first_ping_waits_a_full_interval() {
        let start = tokio::time::Instant::now();
        assert!(heartbeat().tick().await);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    /// A connection that died without a `FIN` — a slept laptop, a forgotten NAT
    /// binding — answers no ping. Three unanswered ones and it is dropped.
    #[tokio::test(start_paused = true)]
    async fn a_peer_that_never_answers_is_given_up_on() {
        let mut heartbeat = heartbeat();
        assert!(heartbeat.tick().await, "30s in, still within the idle limit");
        assert!(heartbeat.tick().await, "60s in, still within the idle limit");
        assert!(!heartbeat.tick().await, "90s of silence is the limit");
    }

    /// Any frame counts, which is what makes a browser's automatic `Pong` enough.
    #[tokio::test(start_paused = true)]
    async fn a_frame_from_the_client_resets_the_clock() {
        let mut heartbeat = heartbeat();
        assert!(heartbeat.tick().await);
        // A pong at 30s: the idle window now runs from there, not from connect.
        heartbeat.saw_frame();
        assert!(heartbeat.tick().await, "60s in, 30s since the frame");
        assert!(
            heartbeat.tick().await,
            "90s in, 60s since the frame — a clock from connect would give up here"
        );
        assert!(!heartbeat.tick().await, "120s in, 90s since the frame");
    }
}

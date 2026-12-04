//! Instance-scoped extra MCP servers for ACP sessions.
//!
//! Each Droppen instance stores its configured extra MCP servers in
//! `instance_db`'s `mcp_servers` table (`0600` SQLite WAL), completely isolated
//! from sibling instances and never written to TOML. Credentials (HTTP headers,
//! URL query parameter values, and stdio environment variables) are write-only
//! on the HTTP API: list and mutation responses echo only `headerNames`,
//! `envNames`, and query-masked URLs, and every stored secret value is fed into
//! [`droppen_provider::RunHost::redact`] via the
//! [`droppen_provider::ExtraSecrets`] port so values are scrubbed before
//! reaching errors, stderr tails, transcripts, or check diagnostics.
//!
//! Runtime HTTP access uses the loopback proxy (`/api/mcp-proxy/{id}`) backed
//! by stateless `rhm1` capability tokens ([`token`]) and the hidden
//! `droppen mcp-bridge` stdio bridge ([`bridge`]), keeping real upstream
//! credentials strictly inside the server process.
//!
//! # Redaction Boundaries
//!
//! Exact-value redaction scrubs configured header values, stdio env values, and
//! URL query parameter values (both raw percent-encoded and percent-decoded
//! forms) with common auth-scheme prefixes (`Bearer`, `Basic`, `Token`,
//! `ApiKey`, `Digest`) stripped to also catch bare echoed tokens. Boundaries:
//! * Only exact matches of at least 8 bytes (`MIN_REDACTABLE_SECRET`) are
//!   scrubbed; shorter values are ignored to avoid corrupting normal prose.
//! * `Basic` base64 payloads are not decoded into `user:pass` substrings.
//! * Case-altered, JSON-escaped, or arbitrarily transformed reflections are
//!   not matched.
//! * A credential in the URL *path* is not recognized as one (only query
//!   values are); it belongs in a header.
//! * Diagnostics are redacted before they are clipped, so a bound never cuts
//!   a value into an unrecognizable piece (HTTP error snippets, stderr tails).
//! * A stderr line longer than 16 KiB is redacted in pieces cut at whitespace;
//!   a value with whitespace in it (a passphrase) that such a cut falls inside
//!   is not recognized, and its halves can be shown. A run of more than
//!   16 KiB without whitespace is left out with the rest of its line, so a
//!   value that starts inside it is not shown at all.
//! * If reading `instance_db` fails, [`McpServers`] keeps the last secret set
//!   it read; a row this binary cannot parse still contributes its header,
//!   env and URL query values, and is refused (`409`) rather than overwritten.

pub mod bridge;
pub mod check;
pub mod proxy;
pub mod routes;
pub mod store;
pub mod token;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};

use droppen_base::time::now_ms;
use droppen_instance::paths::Paths;
use droppen_provider::ExtraSecrets;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

pub use proxy::{
    MAX_PROXY_ERROR_BYTES, MAX_PROXY_REQUEST_BYTES, MAX_PROXY_RESPONSE_BYTES, PROXY_CONNECT_TIMEOUT,
    PROXY_DELETE_TIMEOUT_SECS, PROXY_SSE_MAX_DURATION, PROXY_SSE_MIN_IDLE_TIMEOUT,
};
pub use routes::McpState;
pub use store::{
    HttpHeader, McpHeaderInput, McpServer, McpServerCheck, McpServerCheckState, McpServerInfo, McpServerList,
    McpServerStore, McpServerUpdate, McpTransport, StoreError,
};
pub use token::{
    caller as proxy_caller, is_mcp_proxy_request, mint_token as mint_proxy_token,
    mint_token_with_secret as mint_proxy_token_with_secret,
    mint_token_with_secret_at as mint_proxy_token_with_secret_at,
    verify_token_with_secret as verify_proxy_token_with_secret,
    verify_token_with_secret_at as verify_proxy_token_with_secret_at, McpProxyCaller, DEFAULT_TOKEN_TTL,
    MAX_TOKEN_TTL, MCP_PROXY_PATH,
};

/// In-memory revocation watermarks (Unix milliseconds) for `rhm1` proxy tokens.
#[derive(Default)]
struct Revocations {
    last_mark: u64,
    by_server: HashMap<String, u64>,
    by_session: HashMap<String, u64>,
}

impl Revocations {
    fn next_mark(&mut self) -> u64 {
        let now = u64::try_from(now_ms()).unwrap_or(0);
        let mark = now.max(self.last_mark.saturating_add(1));
        self.last_mark = mark;
        mark
    }
}

/// Service handle for this instance's extra MCP server configuration,
/// connectivity checks, and loopback HTTP proxy.
pub struct McpServers {
    paths: Arc<Paths>,
    /// For the connectivity checks of servers away from this computer: the
    /// user's proxy, as any request to an address the user chose takes.
    http: reqwest::Client,
    /// For those of a server on this computer ([`is_loopback_url`]): no
    /// proxy, which could not reach it and would be handed its credentials.
    http_local: reqwest::Client,
    /// Last successfully loaded secret set so transient DB read/parse errors
    /// never silently disable exact-value redaction.
    last_known_secrets: Mutex<Vec<String>>,
    proxy_http: reqwest::Client,
    revocations: RwLock<Revocations>,
}

/// Whether `url` names this computer by its host as written: an IPv4 address
/// in `127.0.0.0/8`, `::1`, the unspecified `0.0.0.0` or `::` (a connection
/// to which lands on this computer, and which a server such as uvicorn says
/// it listens on, so a user may well copy it), either IPv4 one mapped into
/// IPv6, `localhost`, or a name under it. A name is not looked up: what it
/// would resolve to when used could differ from what it resolved to here.
pub(crate) fn is_loopback_url(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else { return false };
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let here = |ip: std::net::Ipv4Addr| ip.is_loopback() || ip.is_unspecified();
        return match ip {
            std::net::IpAddr::V4(ip) => here(ip),
            std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(here),
        };
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost")
}

impl McpServers {
    /// Build the instance-scoped MCP server service for `paths`.
    pub fn new(paths: Arc<Paths>) -> Self {
        let http = reqwest::Client::builder()
            // Never follow redirects automatically: a 3xx redirect to another
            // host would risk forwarding configured Authorization headers.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client for MCP checks");
        let http_local = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client for MCP checks on this computer");
        let initial = McpServerStore::of(&paths)
            .try_all_secrets()
            .ok()
            .map(|(secrets, _)| secrets)
            .unwrap_or_default();
        let proxy_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(PROXY_CONNECT_TIMEOUT)
            .build()
            .expect("HTTP client for MCP proxy");
        Self {
            paths,
            http,
            http_local,
            last_known_secrets: Mutex::new(initial),
            proxy_http,
            revocations: RwLock::new(Revocations::default()),
        }
    }

    /// Backing store over `paths.instance_db()`.
    pub fn store(&self) -> McpServerStore {
        McpServerStore::of(&self.paths)
    }

    /// The HTTP client a connectivity check of the server at `url` goes by:
    /// one with no proxy for a server on this computer, else the user's.
    pub(crate) fn http_for(&self, url: &str) -> &reqwest::Client {
        if is_loopback_url(url) {
            &self.http_local
        } else {
            &self.http
        }
    }

    /// Refresh and return all known MCP credential values for exact-value
    /// redaction. On DB read failure, retains the last successfully read set;
    /// on partial parse failure (e.g. a row written by a newer binary), merges
    /// freshly parsed secrets with the cached set so known secrets are never
    /// silently dropped. While such a row remains, the set only grows: a
    /// deleted server's values stay redacted, which errs toward redacting more.
    pub fn refresh_secrets(&self) -> Vec<String> {
        let mut cache = self
            .last_known_secrets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match self.store().try_all_secrets() {
            Ok((secrets, true)) => {
                *cache = secrets.clone();
                secrets
            }
            Ok((secrets, false)) => {
                let mut seen: HashSet<String> = secrets.iter().cloned().collect();
                let mut merged = secrets;
                for prev in cache.iter() {
                    if seen.insert(prev.clone()) {
                        merged.push(prev.clone());
                    }
                }
                *cache = merged.clone();
                merged
            }
            Err(error) => {
                tracing::warn!(%error, "mcp: cannot read mcp_servers for redaction; keeping cached secrets");
                cache.clone()
            }
        }
    }

    /// Outbound HTTP client used by `/api/mcp-proxy/{id}` (redirects disabled,
    /// bounded connect timeout, no global total timeout so SSE streams work).
    pub(crate) fn proxy_http(&self) -> &reqwest::Client {
        &self.proxy_http
    }

    /// Revoke all `rhm1` tokens issued on or before now for `server_id`.
    ///
    /// Called automatically when a server is deleted so re-creating the same
    /// slug never resurrects pre-deletion tokens.
    pub fn revoke_server(&self, server_id: &str) {
        if let Ok(mut guard) = self.revocations.write() {
            let mark = guard.next_mark();
            guard.by_server.insert(server_id.to_string(), mark);
        }
    }

    /// Revoke all `rhm1` tokens issued on or before now for `(source, session_id)`.
    pub fn revoke_session(&self, source: Source, session_id: &str) {
        if let Ok(mut guard) = self.revocations.write() {
            let mark = guard.next_mark();
            guard.by_session.insert(key_of(source, session_id), mark);
        }
    }

    /// Whether `caller`'s token was issued at or before an active server or
    /// session revocation watermark.
    pub fn is_revoked(&self, caller: &McpProxyCaller) -> bool {
        let Ok(guard) = self.revocations.read() else {
            return false;
        };
        if let Some(&mark) = guard.by_server.get(caller.server_id()) {
            if caller.iat_ms() <= mark {
                return true;
            }
        }
        if let Some(&mark) = guard.by_session.get(&caller.session_key()) {
            if caller.iat_ms() <= mark {
                return true;
            }
        }
        false
    }
}

impl ExtraSecrets for McpServers {
    fn secrets(&self) -> Vec<String> {
        self.refresh_secrets()
    }
}

/// Test support: one test run again in a process of its own whose
/// environment names a proxy from its start, as a server's would, and what
/// reached that proxy.
#[cfg(test)]
pub(crate) mod behind_a_proxy {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    const DONE: &str = "DROPPEN_TEST_BEHIND_A_PROXY_DONE";

    /// Run the test `test` (its path in the crate) again behind the proxy.
    /// In that process, `None`: the test does its part there and ends with
    /// [`done`]. Here, the requests that reached the proxy, once that process
    /// has passed.
    pub(crate) fn rerun(test: &str) -> Option<Vec<String>> {
        if std::env::var_os(DONE).is_some() {
            return None;
        }
        // A proxy that writes down what reaches it, and refuses it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let proxy = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).unwrap_or(0);
                record.lock().unwrap().push(String::from_utf8_lossy(&buf[..read]).into_owned());
                let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            }
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let done = dir.path().join("done");
        let status = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", test, "--nocapture"])
            .env(DONE, &done)
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .status()
            .expect("ran");
        assert!(status.success() && done.exists(), "{test}, in a process of its own: {status}");
        let seen = seen.lock().unwrap().clone();
        Some(seen)
    }

    /// The test's part in the process of its own is over.
    pub(crate) fn done() {
        std::fs::write(std::env::var_os(DONE).expect("behind the proxy"), "").expect("done");
    }

    /// An HTTP MCP server on this computer, at `127.0.0.1`, that a check
    /// finds ready: its URL.
    pub(crate) async fn example_server() -> String {
        use gotcha::axum::http::StatusCode;
        use gotcha::axum::response::IntoResponse;
        use gotcha::axum::routing::post;
        use gotcha::axum::{Json, Router};
        use serde_json::{json, Value};

        let app = Router::new().route(
            "/mcp",
            post(|Json(body): Json<Value>| async move {
                match body["method"].as_str().unwrap_or("") {
                    "initialize" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": body["id"],
                        "result": {"protocolVersion": "2025-03-26", "serverInfo": {"name": "example-memory"}, "capabilities": {"tools": {}}}
                    }))
                    .into_response(),
                    "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                    "tools/list" => Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": {"tools": []}})).into_response(),
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_cache_survives_db_corruption_instead_of_failing_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "default"));
        let svc = McpServers::new(paths.clone());

        let secret = "example-cache-aaaaaaaa";
        svc.store()
            .upsert(
                "example-memory",
                &McpServerUpdate {
                    transport: Some(McpTransport::Http).into(),
                    url: Some("https://mcp.example.test/mcp".into()).into(),
                    headers: Some(vec![McpHeaderInput {
                        name: "Authorization".into(),
                        value: format!("Bearer {secret}"),
                    }])
                    .into(),
                    ..Default::default()
                },
            )
            .expect("upsert");

        let seeded = svc.secrets();
        assert!(seeded.iter().any(|s| s.contains(secret)), "initial secrets loaded: {seeded:?}");

        // Make the read itself fail, on the very connection the store reads
        // through (garbage written under an open connection still reads, and a
        // file that will not open is set aside for an empty one).
        let db = droppen_instance::db::at(paths.instance_db());
        db.write(|tx| tx.execute_batch("ALTER TABLE mcp_servers RENAME TO mcp_servers_aside"))
            .expect("move the table away");
        assert!(svc.store().try_all_secrets().is_err(), "the read must really fail");
        let fallback = svc.secrets();
        assert!(
            fallback.iter().any(|s| s.contains(secret)),
            "DB read failure must keep last known secrets instead of failing open: {fallback:?}"
        );
    }
}

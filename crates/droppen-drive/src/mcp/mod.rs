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

pub mod check;
pub mod routes;
pub mod store;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use droppen_instance::paths::Paths;
use droppen_provider::ExtraSecrets;

pub use routes::McpState;
pub use store::{
    HttpHeader, McpHeaderInput, McpServer, McpServerCheck, McpServerCheckState, McpServerInfo, McpServerList,
    McpServerStore, McpServerUpdate, McpTransport, StoreError,
};

/// Service handle for this instance's extra MCP server configuration and
/// connectivity checks.
pub struct McpServers {
    paths: Arc<Paths>,
    http: reqwest::Client,
    /// Last successfully loaded secret set so transient DB read/parse errors
    /// never silently disable exact-value redaction.
    last_known_secrets: Mutex<Vec<String>>,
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
        let initial = McpServerStore::of(&paths)
            .try_all_secrets()
            .ok()
            .map(|(secrets, _)| secrets)
            .unwrap_or_default();
        Self {
            paths,
            http,
            last_known_secrets: Mutex::new(initial),
        }
    }

    /// Backing store over `paths.instance_db()`.
    pub fn store(&self) -> McpServerStore {
        McpServerStore::of(&self.paths)
    }

    /// Outbound HTTP client used by connectivity checks.
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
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
}

impl ExtraSecrets for McpServers {
    fn secrets(&self) -> Vec<String> {
        self.refresh_secrets()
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

//! Token renewal for the bridge ([`super`]).
//!
//! An `rhm1` token lives 24 hours and a session can live longer. Once half
//! of its token's lifetime is gone by the wall clock, the bridge trades it on
//! `POST <url>/token` for a new one with the same scope and uses that from
//! then on. It sleeps a minute at most at a time and looks at the clock
//! again, so a machine that slept through the time is noticed as it wakes.
//! A failed trade is tried again after a backoff (30 s, doubling, at most
//! 10 min); a refused one (the process ended, the server gone, the token
//! expired) is not. A call refused because its token expired all the same
//! (the machine slept past the renewal, and the bridge has not looked at the
//! clock since it woke) renews the token at once, one renewal for all the
//! calls refused meanwhile, and is made once more with the new one, only
//! once. Droppen renews a token up to [`RENEWAL_GRACE`] past its expiry; one
//! older than that is replaced by Droppen, which starts the session's agent
//! anew before its next turn. A call whose renewal did not help says why: too
//! old (the next turn starts it anew), revoked, refused otherwise, or failed
//! (the next call tries again). The background renewal says so on stderr
//! too, without the token. Every token it has held is scrubbed from what it
//! writes.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::AUTHORIZATION;
use serde_json::Value;

use droppen_base::text::clip;

use super::{config, read_bounded_response, BridgeSession, MAX_ERROR_DETAIL_BYTES};
use crate::mcp::lease::RENEWAL_GRACE;
use crate::mcp::token::{token_lifetime, MCP_PROXY_TOKEN_SUFFIX};

/// The wait after a first failed token renewal; it doubles per failure.
pub(super) const RENEW_RETRY: Duration = Duration::from_secs(30);
/// The longest wait between token renewal attempts.
const MAX_RENEW_RETRY: Duration = Duration::from_secs(600);
/// The longest the bridge sleeps before it looks at the wall clock again.
pub(super) const CLOCK_STEP: Duration = Duration::from_secs(60);
/// How long one token renewal may take.
const RENEW_TIMEOUT: Duration = Duration::from_secs(30);
/// The most of a renewal's answer read.
const MAX_RENEW_RESPONSE_BYTES: usize = 64 * 1024;

/// Why a token renewal gave no new token.
#[derive(Debug)]
struct RenewalFailure {
    /// Refused, rather than failed: asking again gets the same answer.
    refused: bool,
    /// Droppen's `error` code, when it gave one.
    code: Option<String>,
    /// The status and code, or what went wrong.
    reason: String,
}

impl RenewalFailure {
    /// What a call refused for its expired token says after this.
    fn hint(&self) -> String {
        match self.code.as_deref() {
            Some("mcp_proxy_token_expired") if self.refused => format!(
                "its token expired more than {} hours ago, too long ago to be renewed; the session's next turn starts it anew with a new one",
                RENEWAL_GRACE.as_secs() / 3600
            ),
            Some("mcp_proxy_token_revoked") if self.refused => "its token has expired and cannot be renewed: Droppen revoked it, as it does once \
                 the session ends or the server is removed or added again"
                .to_string(),
            _ if self.refused => format!("its token has expired, and renewing it was refused ({})", self.reason),
            _ => format!("its token has expired, and renewing it failed ({}); the next call tries again", self.reason),
        }
    }
}

impl<W: Write + Send + 'static> BridgeSession<W> {
    /// A `401` for `token`, the response here, that is either:
    /// * the proxy refusing it as expired (the machine slept past its renewal):
    ///   renew the token and retry the call once; or
    /// * the proxy refusing it as revoked while running in file mode (for
    ///   example Codex rebinding its temporary startup lease to the canonical
    ///   thread id): reload the `0600` config file once and retry if a newer
    ///   token for this server is present.
    ///
    /// Any other `401`, or a renewal/reload or retried call that fails, is
    /// answered on `stdout` here instead.
    pub(super) async fn retry_after_renewal(
        &self,
        response: reqwest::Response,
        token: &str,
        body: &[u8],
        sid: Option<&str>,
        patience: Duration,
        request_ids: &[Value],
    ) -> Option<reqwest::Response> {
        let detail = self.read_error_body(response).await;
        if refuses_as_expired(&detail) {
            if let Err(failure) = self.renew(token).await {
                let message = format!(
                    "Droppen refused this request for MCP server \"{}\" (mcp_proxy_token_expired): {}",
                    self.config.server_name,
                    failure.hint()
                );
                self.emit_errors(request_ids, -32005, &message);
                return None;
            }
        } else if refuses_as_revoked(&detail) && self.config.file_source().is_some() {
            if !self.reload_rebound_token(token).await {
                self.handle_http_error(reqwest::StatusCode::UNAUTHORIZED, None, &detail, request_ids);
                return None;
            }
        } else {
            self.handle_http_error(reqwest::StatusCode::UNAUTHORIZED, None, &detail, request_ids);
            return None;
        }
        match self.post(body, sid, patience).await {
            Ok(response) => Some(response),
            Err(message) => {
                self.emit_errors(request_ids, -32004, &message);
                None
            }
        }
    }

    /// Reload a rebound token from the `0600` config file once, single-flight
    /// under `self.renewing`. Returns `true` when a different, valid token for
    /// this server's URL is now active (either loaded here or by a concurrent
    /// caller that waited on the same lock).
    async fn reload_rebound_token(&self, held: &str) -> bool {
        let Some((path, server)) = self.config.file_source() else {
            return false;
        };
        let _renewing = self.renewing.lock().await;
        if self.token() != held {
            return true;
        }
        let Ok((url, token, _)) = config::load_from_file(path, server) else {
            return false;
        };
        if url != self.config.url || token == held {
            return false;
        }
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.push(token);
            true
        } else {
            false
        }
    }

    /// Renew the token `held`, unless a renewal replaced it already: one
    /// renewal at a time, and the calls that wait for it take its token.
    async fn renew(&self, held: &str) -> Result<(), RenewalFailure> {
        let _renewing = self.renewing.lock().await;
        if self.token() != held {
            return Ok(());
        }
        self.renew_token().await
    }

    /// Trade the current token for a new one at `<url>/token`.
    async fn renew_token(&self) -> Result<(), RenewalFailure> {
        let failed = |reason: String| RenewalFailure {
            refused: false,
            code: None,
            reason,
        };
        let url = format!("{}{MCP_PROXY_TOKEN_SUFFIX}", self.config.url);
        let request = self.client.post(&url).header(AUTHORIZATION, format!("Bearer {}", self.token())).send();
        let response = match tokio::time::timeout(RENEW_TIMEOUT, request).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                let safe = self.scrub(&error.without_url().to_string());
                return Err(failed(format!("unreachable: {}", clip(&safe, MAX_ERROR_DETAIL_BYTES))));
            }
            Err(_) => return Err(failed("timed out".to_string())),
        };
        let status = response.status();
        let body = read_bounded_response(response, RENEW_TIMEOUT, MAX_RENEW_RESPONSE_BYTES)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let field = |name: &str| body.as_ref().and_then(|body| body.get(name)).and_then(Value::as_str).map(str::to_string);
        if status.is_success() {
            let Some(token) = field("token").filter(|token| token.starts_with("rhm1.") && !token.bytes().any(|b| b.is_ascii_control())) else {
                return Err(failed("the answer holds no token".to_string()));
            };
            if let Ok(mut tokens) = self.tokens.lock() {
                tokens.push(token);
            }
            return Ok(());
        }
        let code = field("error");
        let reason = code
            .as_deref()
            .map_or_else(|| format!("HTTP {}", status.as_u16()), |code| format!("HTTP {} {code}", status.as_u16()));
        Err(RenewalFailure {
            refused: status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS,
            code,
            reason,
        })
    }
}

/// Whether `detail`, what a `401` said, is the proxy refusing an expired token.
fn refuses_as_expired(detail: &str) -> bool {
    serde_json::from_str::<Value>(detail).is_ok_and(|answer| answer.get("error").and_then(Value::as_str) == Some("mcp_proxy_token_expired"))
}

/// Whether `detail`, what a `401` said, is the proxy refusing a revoked token.
fn refuses_as_revoked(detail: &str) -> bool {
    serde_json::from_str::<Value>(detail).is_ok_and(|answer| answer.get("error").and_then(Value::as_str) == Some("mcp_proxy_token_revoked"))
}

/// The wall clock, Unix milliseconds.
pub(super) fn wall_clock() -> u64 {
    u64::try_from(droppen_base::time::now_ms()).unwrap_or(0)
}

/// Renew `session`'s token whenever half its lifetime is gone by the wall
/// clock, until a renewal is refused. A token whose lifetime cannot be read
/// is never renewed.
pub(super) async fn keep_token_fresh<W: Write + Send + 'static>(session: Arc<BridgeSession<W>>) {
    let mut failures: u32 = 0;
    loop {
        let held = session.token();
        let Some((issued, expires)) = token_lifetime(&held) else {
            return;
        };
        let renew_at = issued.saturating_add((expires - issued) / 2);
        // A sleep does not count the time the machine slept; the clock does.
        loop {
            let now = (session.config.clock)();
            if now >= renew_at {
                break;
            }
            tokio::time::sleep(Duration::from_millis(renew_at - now).min(session.config.clock_step)).await;
        }
        match session.renew(&held).await {
            Ok(()) => failures = 0,
            Err(failure) => {
                if failure.code.as_deref() == Some("mcp_proxy_token_revoked")
                    && session.reload_rebound_token(&held).await
                {
                    failures = 0;
                    continue;
                }
                let name = &session.config.server_name;
                let next = if failure.refused { "not trying again" } else { "trying again" };
                eprintln!(
                    "droppen mcp-bridge: MCP server \"{name}\": renewing the proxy token failed ({}); {next}",
                    failure.reason
                );
                if failure.refused {
                    return;
                }
                failures = failures.saturating_add(1);
                let doublings = (failures - 1).min(16);
                tokio::time::sleep(session.config.renew_retry.saturating_mul(1 << doublings).min(MAX_RENEW_RETRY)).await;
            }
        }
    }
}

//! The guards every outbound webhook in this server shares.
//!
//! Both channels — Web Push (the server's `push`) and Bark
//! (`notify::bark`) — take an endpoint from stored configuration and
//! POST to it. That endpoint is the one URL in a request path that ends in an
//! outbound connection, so the two rules that keep it from becoming an SSRF
//! jump live here, in one audited place:
//!
//! * [`endpoint_is_acceptable`] — HTTPS, or plain HTTP only for loopback and
//!   only under the channel's own opt-in. It is a *first-hop* check.
//! * [`no_redirect_client`] — a client that refuses to follow a redirect, the
//!   only way an endpoint that passed the first-hop check could still reach a
//!   loopback-only service on this host.
//!
//! The opt-in variables stay separate per channel on purpose: turning on
//! insecure *push* endpoints to run a test must not also turn on insecure
//! notification endpoints. Each caller reads its own switch and passes the
//! answer in.

use std::net::IpAddr;
use std::time::Duration;

use droppen_proto::netpolicy;

/// Whether an endpoint is somewhere this server is willing to send to.
///
/// HTTPS to a public host; loopback (HTTP or HTTPS) only when the caller's
/// channel opted in for local testing. Private, link-local, metadata, and
/// internal hostnames are refused to block SSRF.
pub fn endpoint_is_acceptable(endpoint: &str, insecure_endpoints_allowed: bool) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    match url.scheme() {
        "https" => netpolicy::host_allowed(host, insecure_endpoints_allowed),
        "http" if insecure_endpoints_allowed => {
            let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
            bare.eq_ignore_ascii_case("localhost") || bare.parse::<IpAddr>().is_ok_and(netpolicy::is_loopback)
        }
        _ => false,
    }
}

/// An endpoint's scheme, host and port, and never its path.
///
/// The path of a webhook endpoint is a per-device capability — whoever holds it
/// can send that device notifications — so only the origin is ever written to a
/// log line or shown in an API response. It is enough to tell a hosted service
/// from a self-hosted one, and none of the secret.
pub fn endpoint_origin(endpoint: &str) -> String {
    if endpoint.is_empty() {
        return String::new();
    }
    match reqwest::Url::parse(endpoint) {
        Ok(url) => match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
            (Some(host), None) => format!("{}://{host}", url.scheme()),
            (None, _) => format!("{}://<no-host>", url.scheme()),
        },
        Err(_) => "<unparseable>".to_string(),
    }
}

/// Install the workspace's single `rustls` crypto provider (`aws-lc-rs`) once
/// per process. Idempotent and lock-free after the first call.
pub fn ensure_tls_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Build a proxy-free `reqwest::Client` with the workspace's TLS provider installed.
pub fn plain_client(timeout: Option<Duration>) -> Result<reqwest::Client, reqwest::Error> {
    ensure_tls_provider();
    let builder = reqwest::Client::builder().no_proxy();
    match timeout {
        Some(timeout) => builder.timeout(timeout).build(),
        None => builder.build(),
    }
}

/// A client for an outbound webhook that never follows a redirect.
///
/// Both channels share the rule and differ only in the timeout: a push goes out
/// on a background task, while a Bark nudge has an agent's `rh-notify` waiting
/// on the answer. Building a client means building a rustls configuration, so
/// each channel keeps one shared instance rather than one per request.
///
/// `version` is the server's own (its `CARGO_PKG_VERSION`, which the crates it
/// is made of read as `droppen_http::PACKAGE_VERSION`), which the user agent
/// `remote-hand/<version>` carries: this crate's version is not the release's.
pub fn no_redirect_client(timeout: Duration, version: &str) -> Option<reqwest::Client> {
    ensure_tls_provider();
    reqwest::Client::builder()
        .user_agent(format!("remote-hand/{version}"))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_blocks_loopback_private_metadata_and_internal_hosts() {
        assert!(endpoint_is_acceptable("https://api.day.app/AbCd1234", false));
        assert!(endpoint_is_acceptable("https://fcm.googleapis.com/fcm/send/abc", false));
        for blocked in [
            "https://127.0.0.1/hook",
            "https://[::1]/hook",
            "https://[::ffff:127.0.0.1]/hook",
            "https://localhost/hook",
            "https://169.254.169.254/latest/meta-data/",
            "https://[fd00:ec2::254]/latest/meta-data/",
            "https://10.0.0.5/hook",
            "https://172.16.0.1/hook",
            "https://192.168.1.5/hook",
            "https://100.64.0.1/hook",
            "https://0.0.0.0/hook",
            "https://redis/hook",
            "https://service.internal/hook",
            "https://printer.local/hook",
        ] {
            assert!(!endpoint_is_acceptable(blocked, false), "must reject {blocked}");
        }
        assert!(endpoint_is_acceptable("https://127.0.0.1:8443/hook", true));
        assert!(endpoint_is_acceptable("http://127.0.0.1:8443/hook", true));
        assert!(!endpoint_is_acceptable("https://169.254.169.254/latest/meta-data/", true));
    }
}

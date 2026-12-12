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
//! * [`endpoint_client`] — the same, for an API the user configured with a
//!   key (a speech-to-text provider), and its names checked again where they
//!   are dialled: a name that passes the first-hop check by its form
//!   (`127.0.0.1.nip.io`) but resolves to loopback, a private network or a
//!   metadata service is not connected to ([`AddressRefused`]).
//!
//! The opt-in variables stay separate per channel on purpose: turning on
//! insecure *push* endpoints to run a test must not also turn on insecure
//! notification endpoints. Each caller reads its own switch and passes the
//! answer in.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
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

/// How long [`endpoint_client`] waits for a connection, of its whole timeout.
const ENDPOINT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A client for an API at an address the user configured, the key it is
/// sent going nowhere else.
///
/// * It never follows a redirect: a `3xx` is the caller's answer, and the key
///   is not sent to where it points.
/// * Every name it dials is resolved again here: when any of its addresses
///   is not public ([`netpolicy::allowed`]), it is not connected to and the
///   error's chain holds an [`AddressRefused`] ([`refused_address`]). A name
///   that looks public and resolves only into `198.18.0.0/15` is a local
///   proxy in fake-ip mode answering for it ([`netpolicy::proxy_fake`]) and
///   is dialled, as the relays are. Address literals never reach a resolver:
///   the caller checks the endpoint with [`endpoint_is_acceptable`] first.
/// * It keeps the environment's proxy (`HTTPS_PROXY`, `ALL_PROXY`, …), which
///   a user who reaches these APIs through one needs. The proxy's own name is
///   resolved as it is; the endpoint's is then resolved by the proxy, out of
///   this check's reach, and only TLS, which verifies the endpoint's name,
///   stands between it and an address inside the network.
///
/// `allow_loopback` is for tests with a provider stub on this computer: its
/// client resolves names to loopback too and takes no proxy, which could not
/// reach it. Only test code passes `true`.
pub fn endpoint_client(timeout: Duration, version: &str, allow_loopback: bool) -> Option<reqwest::Client> {
    client_with(
        PublicResolver::new(allow_loopback, environment_proxy_hosts()),
        timeout,
        version,
        allow_loopback,
    )
}

/// [`endpoint_client`] with `resolver`; `direct` takes no proxy.
fn client_with(resolver: PublicResolver, timeout: Duration, version: &str, direct: bool) -> Option<reqwest::Client> {
    ensure_tls_provider();
    let builder = reqwest::Client::builder()
        .user_agent(format!("remote-hand/{version}"))
        .timeout(timeout)
        .connect_timeout(ENDPOINT_CONNECT_TIMEOUT.min(timeout))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(resolver));
    let builder = if direct { builder.no_proxy() } else { builder };
    builder.build().ok()
}

/// The hosts of the proxies the environment names, lower-cased, as
/// reqwest reads them: `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, either case.
/// A value without a scheme is an `http://` one.
fn environment_proxy_hosts() -> Vec<String> {
    let names = ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"];
    names.iter().filter_map(|name| proxy_host(&std::env::var(name).ok()?)).collect()
}

/// The host of one proxy setting, lower-cased and without brackets.
fn proxy_host(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let url = if value.contains("://") {
        reqwest::Url::parse(value)
    } else {
        reqwest::Url::parse(&format!("http://{value}"))
    };
    let url = url.ok()?;
    let host = url.host_str()?;
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    Some(bare.to_ascii_lowercase())
}

/// A name [`endpoint_client`] did not resolve: one of its addresses is not
/// one this server sends a request to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressRefused {
    /// The name looked up.
    pub name: String,
    /// The first address refused.
    pub address: IpAddr,
}

impl fmt::Display for AddressRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} resolves to {}, which is not a public address", self.name, self.address)
    }
}

impl Error for AddressRefused {}

/// Whether `error`, or anything in its chain of sources, is an
/// [`AddressRefused`]: a request [`endpoint_client`] did not send because
/// the endpoint's name resolves inside the network.
pub fn refused_address(error: &(dyn Error + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        if error.is::<AddressRefused>() {
            return true;
        }
        next = error.source();
    }
    false
}

/// The resolver of [`endpoint_client`]: a name resolves to public addresses,
/// all of them, or to nothing; a name that resolves partly inside the
/// network is refused whole.
///
/// Two exceptions. The proxies the environment names are the user's own
/// choice and resolve as they are (one on `localhost` is common). And, as
/// for the relays, a name that looks public and resolves only into
/// `198.18.0.0/15` is a local proxy in fake-ip mode answering for it
/// ([`netpolicy::proxy_fake`]): it carries the connection itself, and TLS
/// verifies the name.
struct PublicResolver {
    /// Loopback addresses pass too (tests with a stub on this computer).
    allow_loopback: bool,
    /// [`environment_proxy_hosts`].
    proxies: Vec<String>,
    /// In this crate's tests, what every name resolves to instead.
    #[cfg(test)]
    answer: Option<Vec<IpAddr>>,
}

impl PublicResolver {
    fn new(allow_loopback: bool, proxies: Vec<String>) -> Self {
        Self {
            allow_loopback,
            proxies,
            #[cfg(test)]
            answer: None,
        }
    }

    /// Whether `name` is a proxy the environment names.
    fn is_proxy(&self, name: &str) -> bool {
        self.proxies.iter().any(|proxy| proxy.eq_ignore_ascii_case(name))
    }

    /// The addresses `name` has, looked up by the system.
    fn lookup(&self, name: String) -> impl Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'static {
        #[cfg(test)]
        let answer = self.answer.clone();
        async move {
            #[cfg(test)]
            if let Some(answer) = answer {
                return Ok(answer.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect());
            }
            Ok(tokio::net::lookup_host((name.as_str(), 0)).await?.collect())
        }
    }
}

/// The addresses `name` resolved to, if every one may be dialled.
fn vet(name: &str, addrs: Vec<SocketAddr>, allow_loopback: bool) -> Result<Vec<SocketAddr>, Box<dyn Error + Send + Sync>> {
    if addrs.is_empty() {
        return Err(format!("{name} resolves to no address").into());
    }
    if !netpolicy::internal_name(name) && addrs.iter().all(|addr| netpolicy::proxy_fake(addr.ip())) {
        return Ok(addrs);
    }
    match addrs.iter().find(|addr| !netpolicy::allowed(addr.ip(), allow_loopback)) {
        Some(refused) => Err(Box::new(AddressRefused {
            name: name.to_string(),
            address: refused.ip(),
        })),
        None => Ok(addrs),
    }
}

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let name = name.as_str().to_string();
        let proxy = self.is_proxy(&name);
        let allow_loopback = self.allow_loopback;
        let lookup = self.lookup(name.clone());
        Box::pin(async move {
            let addrs = lookup.await?;
            let addrs = if proxy { addrs } else { vet(&name, addrs, allow_loopback)? };
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests;

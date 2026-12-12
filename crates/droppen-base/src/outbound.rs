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
//!   key (a speech-to-text provider), and its host checked again before each
//!   request and where it is dialled: a name that passes the first-hop check
//!   by its form (`127.0.0.1.nip.io`) but resolves to loopback, a private
//!   network, a metadata service or (where it is dialled, for a host that is
//!   no provider's own) a fake-ip proxy's range is not sent to
//!   ([`AddressRefused`]).
//!
//! The opt-in variables stay separate per channel on purpose: turning on
//! insecure *push* endpoints to run a test must not also turn on insecure
//! notification endpoints. Each caller reads its own switch and passes the
//! answer in.

#[cfg(any(test, feature = "test-support"))]
use std::collections::VecDeque;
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
/// sent going nowhere else ([`EndpointClient`]).
///
/// * It never follows a redirect: a `3xx` is the caller's answer, and the key
///   is not sent to where it points.
/// * [`EndpointClient::send`] resolves the endpoint's host here before every
///   request, through a proxy or not: when any of its addresses is not public
///   ([`netpolicy::allowed`]) nothing is sent ([`EndpointError::Refused`]).
///   An address literal is checked as it is.
/// * A direct connection resolves the name again where it is dialled, by a
///   resolver of the client's own with the same rule, so an answer that
///   changed in between is refused too (the error's chain then holds an
///   [`AddressRefused`], [`refused_address`]).
/// * A name that looks public and resolves only into `198.18.0.0/15` is a
///   local proxy in fake-ip mode (TUN mode) answering for it
///   ([`netpolicy::proxy_fake`]). Before sending, that answer passes, as for
///   the relays: whatever carries the request next is checked again. Where
///   this client dials, it passes only for `fake_ip_hosts` (the providers'
///   own hosts): a name of the user's choosing is not dialled into that
///   range, which is no public network.
/// * It keeps the environment's proxy (`HTTPS_PROXY`, `ALL_PROXY`, …), which
///   a user who reaches these APIs through one needs; the proxy's own name
///   resolves as it is where the proxy is dialled, so an endpoint that has a
///   proxy's name is not sent to at all ([`EndpointError::ProxyName`]).
///   Known limit: through a proxy, the proxy resolves the endpoint's name
///   once more, out of this server's reach, so a name whose answer changes
///   between the two lookups (DNS rebinding) is caught only by TLS, which
///   verifies the endpoint's name.
///
/// `allow_loopback` is for tests with a provider stub on this computer: its
/// client resolves names to loopback too and takes no proxy, which could not
/// reach it. Only test code passes `true`.
pub fn endpoint_client(timeout: Duration, version: &str, allow_loopback: bool, fake_ip_hosts: &'static [&'static str]) -> Option<EndpointClient> {
    let (route, proxies) = if allow_loopback {
        (Route::Direct, Vec::new())
    } else {
        (Route::Environment, environment_proxy_hosts())
    };
    let resolver = PublicResolver::new(allow_loopback, proxies, fake_ip_hosts);
    client_with(resolver, timeout, version, route)
}

/// [`endpoint_client`] for tests: every name resolves to `answer`, and
/// requests go through `proxy` (a proxy the environment names, as far as the
/// client knows) when one is given, else directly.
#[cfg(any(test, feature = "test-support"))]
pub fn endpoint_client_for_tests(
    timeout: Duration,
    allow_loopback: bool,
    answer: Vec<IpAddr>,
    proxy: Option<&str>,
    fake_ip_hosts: &'static [&'static str],
) -> Option<EndpointClient> {
    let proxies = proxy.and_then(proxy_host).into_iter().collect();
    let mut resolver = PublicResolver::new(allow_loopback, proxies, fake_ip_hosts);
    resolver.answers = Some(Arc::new(std::sync::Mutex::new(VecDeque::from([answer]))));
    let route = match proxy {
        Some(proxy) => Route::Through(Box::new(reqwest::Proxy::all(proxy).ok()?)),
        None => Route::Direct,
    };
    client_with(resolver, timeout, "test", route)
}

/// Where [`client_with`]'s requests go.
enum Route {
    /// Through the proxy the environment names, if any.
    Environment,
    /// Straight to the endpoint.
    Direct,
    /// Through this proxy (tests).
    #[cfg(any(test, feature = "test-support"))]
    Through(Box<reqwest::Proxy>),
}

/// [`endpoint_client`] with `resolver`, its requests going by `route`.
fn client_with(resolver: PublicResolver, timeout: Duration, version: &str, route: Route) -> Option<EndpointClient> {
    ensure_tls_provider();
    let resolver = Arc::new(resolver);
    let builder = reqwest::Client::builder()
        .user_agent(format!("remote-hand/{version}"))
        .timeout(timeout)
        .connect_timeout(ENDPOINT_CONNECT_TIMEOUT.min(timeout))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::clone(&resolver));
    let builder = match route {
        Route::Environment => builder,
        Route::Direct => builder.no_proxy(),
        #[cfg(any(test, feature = "test-support"))]
        Route::Through(proxy) => builder.no_proxy().proxy(*proxy),
    };
    Some(EndpointClient {
        http: builder.build().ok()?,
        resolver,
    })
}

/// The client of [`endpoint_client`]: requests are built on [`Self::http`]
/// and sent with [`Self::send`], which checks where they go first.
#[derive(Clone)]
pub struct EndpointClient {
    http: reqwest::Client,
    resolver: Arc<PublicResolver>,
}

/// Why [`EndpointClient::send`] got no answer.
#[derive(Debug)]
pub enum EndpointError {
    /// The endpoint's host, or an address its name resolves to here, is not
    /// public: nothing was sent.
    Refused(AddressRefused),
    /// The endpoint's host has the name of a proxy the environment names,
    /// which is not checked where it is dialled: nothing was sent.
    ProxyName(String),
    /// The endpoint's name did not resolve here, or not in time: nothing was
    /// sent.
    Unresolved(String),
    /// The request was built or sent and failed: unbuildable, not delivered,
    /// or refused where it was dialled ([`refused_address`]).
    Http(reqwest::Error),
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refused) => write!(f, "{refused}"),
            Self::ProxyName(name) => write!(f, "{name} is the name of a proxy, which is not sent to as an endpoint"),
            Self::Unresolved(why) => f.write_str(why),
            Self::Http(error) => write!(f, "{error}"),
        }
    }
}

impl Error for EndpointError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Refused(refused) => Some(refused),
            Self::ProxyName(_) | Self::Unresolved(_) => None,
            Self::Http(error) => Some(error),
        }
    }
}

impl EndpointClient {
    /// The client requests are built on. Send them with [`Self::send`].
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Whether a fake-ip proxy's answer for `host` is dialled where this
    /// client dials ([`FakeIp::Only`]): for a test of the hosts a caller
    /// passed, which dials nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn dials_fake_ip_for(&self, host: &str) -> bool {
        FakeIp::Only(self.resolver.fake_ip_hosts).passes(host)
    }

    /// Send `request` once its host is known to be public: an address
    /// literal as it is, a name by resolving it here, whichever way the
    /// request then goes. A name a proxy the environment names has is not
    /// sent to: where it is dialled it resolves as the proxy does, unchecked.
    pub async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response, EndpointError> {
        let request = request.build().map_err(EndpointError::Http)?;
        self.check(request.url()).await?;
        self.http.execute(request).await.map_err(EndpointError::Http)
    }

    /// Whether `url`'s host is public, all its addresses.
    async fn check(&self, url: &reqwest::Url) -> Result<(), EndpointError> {
        let Some(host) = url.host_str() else {
            return Err(EndpointError::Unresolved(format!("{url} has no host")));
        };
        let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        // A proxy's host however it is spelled (a trailing dot, another
        // port, the same address in another form), before an address is
        // checked as it is.
        if self.resolver.is_proxy(bare) {
            return Err(EndpointError::ProxyName(bare.to_string()));
        }
        let allow_loopback = self.resolver.allow_loopback;
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return if netpolicy::allowed(ip, allow_loopback) {
                Ok(())
            } else {
                Err(EndpointError::Refused(AddressRefused {
                    name: bare.to_string(),
                    address: ip,
                }))
            };
        }
        let lookup = tokio::time::timeout(ENDPOINT_CONNECT_TIMEOUT, self.resolver.lookup(bare.to_string()));
        let addrs = match lookup.await {
            Ok(Ok(addrs)) => addrs,
            Ok(Err(error)) => return Err(EndpointError::Unresolved(format!("{bare} does not resolve: {error}"))),
            Err(_) => return Err(EndpointError::Unresolved(format!("{bare} did not resolve in time"))),
        };
        match vet(bare, addrs, allow_loopback, FakeIp::PublicNames) {
            Ok(_) => Ok(()),
            Err(error) => match error.downcast::<AddressRefused>() {
                Ok(refused) => Err(EndpointError::Refused(*refused)),
                Err(error) => Err(EndpointError::Unresolved(error.to_string())),
            },
        }
    }
}

/// The hosts of the proxies the environment names ([`host_key`]), as reqwest
/// reads them: `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, either case. A value
/// without a scheme is an `http://` one.
fn environment_proxy_hosts() -> Vec<String> {
    let names = ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"];
    names.iter().filter_map(|name| proxy_host(&std::env::var(name).ok()?)).collect()
}

/// The host of one proxy setting ([`host_key`]).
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
    Some(host_key(url.host_str()?))
}

/// A host in the one form a proxy's and an endpoint's are compared in:
/// without brackets, an address in its canonical form (`[::ffff:10.0.0.1]` is
/// `10.0.0.1`), a name lower-cased and without the dot that ends a fully
/// qualified one.
fn host_key(host: &str) -> String {
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    match bare.parse::<IpAddr>() {
        Ok(ip) => ip.to_canonical().to_string(),
        Err(_) => bare.trim_end_matches('.').to_ascii_lowercase(),
    }
}

/// A host [`endpoint_client`] does not send to: an address, or one of the
/// addresses its name resolves to, is not one this server sends a request to.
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

impl AddressRefused {
    /// Whether the address refused is a fake-ip proxy's (`198.18.0.0/15`,
    /// [`netpolicy::proxy_fake`]): the name was refused where it is dialled
    /// for being no host a fake-ip answer is dialled for.
    pub fn fake_ip(&self) -> bool {
        netpolicy::proxy_fake(self.address)
    }
}

/// The [`AddressRefused`] in `error`'s chain of sources, if there is one: a
/// request [`endpoint_client`] did not send because the endpoint's host is,
/// or its name resolves, inside the network.
pub fn refused_address<'a>(error: &'a (dyn Error + 'static)) -> Option<&'a AddressRefused> {
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(refused) = error.downcast_ref::<AddressRefused>() {
            return Some(refused);
        }
        next = error.source();
    }
    None
}

/// The resolver of [`endpoint_client`]: a name resolves to public addresses,
/// all of them, or to nothing; a name that resolves partly inside the
/// network is refused whole.
///
/// Two exceptions. The proxies the environment names are the user's own
/// choice and resolve as they are (one on `localhost` is common). And a
/// name of `fake_ip_hosts` that resolves only into `198.18.0.0/15` is a
/// local proxy in fake-ip mode answering for it ([`netpolicy::proxy_fake`]):
/// it carries the connection itself, and TLS verifies the name.
struct PublicResolver {
    /// Loopback addresses pass too (tests with a stub on this computer).
    allow_loopback: bool,
    /// [`environment_proxy_hosts`].
    proxies: Vec<String>,
    /// The hosts a fake-ip answer is dialled for ([`FakeIp::Only`]).
    fake_ip_hosts: &'static [&'static str],
    /// In tests, what names resolve to instead: each lookup takes the first
    /// answer, the last one staying.
    #[cfg(any(test, feature = "test-support"))]
    answers: Option<Arc<std::sync::Mutex<VecDeque<Vec<IpAddr>>>>>,
}

impl PublicResolver {
    fn new(allow_loopback: bool, proxies: Vec<String>, fake_ip_hosts: &'static [&'static str]) -> Self {
        Self {
            allow_loopback,
            proxies: proxies.iter().map(|proxy| host_key(proxy)).collect(),
            fake_ip_hosts,
            #[cfg(any(test, feature = "test-support"))]
            answers: None,
        }
    }

    /// Whether `host` is a proxy the environment names, however it is
    /// spelled ([`host_key`]).
    fn is_proxy(&self, host: &str) -> bool {
        self.proxies.contains(&host_key(host))
    }

    /// The addresses `name` has, looked up by the system.
    fn lookup(&self, name: String) -> impl Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'static {
        #[cfg(any(test, feature = "test-support"))]
        let answer = self.answers.as_ref().map(|answers| {
            let mut answers = answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if answers.len() > 1 {
                answers.pop_front().unwrap_or_default()
            } else {
                answers.front().cloned().unwrap_or_default()
            }
        });
        async move {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(answer) = answer {
                return Ok(answer.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect());
            }
            Ok(tokio::net::lookup_host((name.as_str(), 0)).await?.collect())
        }
    }
}

/// Which names an answer only into `198.18.0.0/15`, a local proxy in fake-ip
/// mode answering ([`netpolicy::proxy_fake`]), passes for.
#[derive(Debug, Clone, Copy)]
enum FakeIp {
    /// Any name that looks public: before sending, as whatever carries the
    /// request next (a proxy, or this client's own dial) is checked again.
    PublicNames,
    /// Only these hosts, where this client dials: no other name is dialled
    /// into that range, which is no public network.
    Only(&'static [&'static str]),
}

impl FakeIp {
    fn passes(self, name: &str) -> bool {
        match self {
            Self::PublicNames => !netpolicy::internal_name(name),
            Self::Only(hosts) => {
                let host = name.trim_end_matches('.').to_ascii_lowercase();
                hosts.contains(&host.as_str())
            }
        }
    }
}

/// The addresses `name` resolved to, if every one may be dialled.
fn vet(name: &str, addrs: Vec<SocketAddr>, allow_loopback: bool, fake_ip: FakeIp) -> Result<Vec<SocketAddr>, Box<dyn Error + Send + Sync>> {
    if addrs.is_empty() {
        return Err(format!("{name} resolves to no address").into());
    }
    if addrs.iter().all(|addr| netpolicy::proxy_fake(addr.ip())) && fake_ip.passes(name) {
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
        let fake_ip = FakeIp::Only(self.fake_ip_hosts);
        let lookup = self.lookup(name.clone());
        Box::pin(async move {
            let addrs = lookup.await?;
            let addrs = if proxy { addrs } else { vet(&name, addrs, allow_loopback, fake_ip)? };
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests;

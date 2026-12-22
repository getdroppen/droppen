//! Sub-streams of an end-to-end channel, bridged to this server's own
//! loopback listener (`docs/cross-machine-architecture.md` §5, "MVP 的 agent 侧桥接"), so no handler
//! changes: `rpc` becomes one HTTP request to `/api/*`, `mux` the feed socket
//! (`/api/events`), `term` a terminal's socket (`/api/terminals/{id}/ws`). The
//! wire format inside a stream is `droppen_proto::bridge`.
//!
//! Each request carries the per-boot internal credential (`x-rh-agent`) that
//! `auth::guard` accepts only from a loopback peer, and the device id the
//! channel was authorised for (`x-rh-agent-device`), which becomes the
//! request's identity (`cloud:<device>`). Nothing the device sends can set
//! either: a request's headers are rebuilt from an allowlist.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use droppen_proto::bridge::{self, Kind, MessageReader, RequestHead, ResponseHead, CLOSE_BAD_REQUEST, CLOSE_DONE, CLOSE_FORBIDDEN, CLOSE_UPSTREAM};
use droppen_proto::driver::{Incoming, Stream, StreamEvent, StreamWriter};
use droppen_proto::mux::StreamClass;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use droppen_http::bridge::{CREDENTIAL_HEADER, DEVICE_HEADER};

use super::answers::{AnswerBody, Refused};

mod body;
mod policy;

pub use body::{body_cap, BodyCap, TRANSCRIBE_BODY_MAX};
use body::{read_body, Body};
pub use policy::{
    allowed, classify, never_from_cloud, push_key_route, refusal, Refusal, RouteClass, Standing, View, LOCAL_PREFIX, PUSH_RENEWING, ROUTES,
};
use policy::{check_standing, classify_request};

/// Request headers a device may set; everything else is dropped.
const FORWARDED: [&str; 10] = [
    "content-type",
    "accept",
    "accept-language",
    "if-none-match",
    "if-match",
    "if-modified-since",
    "if-unmodified-since",
    "range",
    "cache-control",
    "x-rh-plugin",
];

/// Response headers never passed back (hop-by-hop, or re-framed by the bridge).
const DROPPED: [&str; 8] = [
    "connection",
    "keep-alive",
    "transfer-encoding",
    "upgrade",
    "proxy-authenticate",
    "proxy-connection",
    "content-length",
    "set-cookie",
];

/// Where the bridge sends things.
pub struct Loopback {
    /// This server's own listener, as a loopback address.
    pub addr: SocketAddr,
    /// The per-boot credential `auth::guard` accepts from loopback.
    pub credential: String,
    http: reqwest::Client,
}

impl Loopback {
    /// The bridge's target for a server listening on `addr`.
    pub fn new(addr: SocketAddr, credential: String) -> Self {
        // An unspecified bind address is reached on loopback.
        let ip = if addr.ip().is_unspecified() {
            match addr {
                SocketAddr::V4(_) => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                SocketAddr::V6(_) => std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            }
        } else {
            addr.ip()
        };
        Self {
            addr: SocketAddr::new(ip, addr.port()),
            credential,
            http: {
                droppen_base::outbound::plain_client(None).expect("a plain HTTP client")
            },
        }
    }
}

impl Loopback {
    /// `GET path` on this server as the agent itself (the stream copy reads
    /// the same JSON a page would), or `None` on any failure.
    pub async fn get_json(&self, path: &str) -> Option<serde_json::Value> {
        let res = self
            .http
            .get(format!("http://{}{path}", self.addr))
            .header(CREDENTIAL_HEADER, &self.credential)
            .header(DEVICE_HEADER, "agent-sync")
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        res.json().await.ok()
    }
}

/// The agent's own routes ([`LOCAL_PREFIX`]), answered with a status and JSON.
/// `device` is the device the channel was authorised for.
pub trait Local: Send + Sync {
    /// Where `device` stands now for the admin-only routes ([`refusal`]).
    fn standing(&self, device: &str) -> Standing;

    /// Where `device` stands now, optionally skipping Ed25519 attestation
    /// freshness verification when `need_freshness` is `false` (ordinary
    /// `RouteClass::Use` requests).
    fn standing_for(&self, device: &str, _need_freshness: bool) -> Standing {
        self.standing(device)
    }

    /// Answer one request: a status and a JSON body.
    fn handle<'a>(
        &'a self,
        device: &'a str,
        method: &'a str,
        path: &'a str,
        body: &'a [u8],
    ) -> futures_util::future::BoxFuture<'a, (u16, serde_json::Value)>;

    /// Whether this computer is renewing its push keys with its identity
    /// key, and is not done yet: the [`push_key_route`]s are refused
    /// meanwhile ([`PUSH_RENEWING`]).
    fn push_renewing(&self) -> bool {
        false
    }
}

/// The answer to a [`push_key_route`] while the push keys are renewed.
fn push_renewing_answer() -> (u16, serde_json::Value) {
    let refused = Refused {
        error: PUSH_RENEWING,
        message: "this computer is renewing its push keys with its identity key: ask again in a moment",
    };
    (503, refused.body())
}

/// Serve one stream a device opened.
pub async fn serve(incoming: Incoming, device: String, loopback: Arc<Loopback>, local: Arc<dyn Local>) {
    let Incoming { class, meta, stream } = incoming;
    let head = match RequestHead::decode(&meta) {
        Ok(head) => head,
        Err(_) => return stream.close(CLOSE_BAD_REQUEST),
    };
    if !allowed(class, &head.path) {
        tracing::info!(%device, ?class, "a bridged stream asked for a path its class may not reach");
        return stream.close(CLOSE_FORBIDDEN);
    }
    // Classify the route ONCE and check standing (skipping Ed25519 freshness
    // verification for non-Posture routes) before buffering its body.
    let route_class = match classify_request(&head.method, &head.path) {
        Ok(route_class) => route_class,
        Err(refused) => {
            // Preserve Lapsed precedence over route classification when controls lapsed.
            let refused = if !local.standing_for(&device, false).controls {
                Refusal::Lapsed
            } else {
                refused
            };
            let route = head.path.split(['?', '#']).next().unwrap_or_default().to_string();
            tracing::warn!(%device, method = %head.method, %route, ?refused, "refused a request over a channel");
            return answer(stream, refused.answer()).await;
        }
    };
    if let Some(refused) = check_standing(route_class, local.standing_for(&device, route_class == RouteClass::Posture)) {
        let route = head.path.split(['?', '#']).next().unwrap_or_default().to_string();
        tracing::warn!(%device, method = %head.method, %route, ?refused, "refused a request over a channel");
        return answer(stream, refused.answer()).await;
    }
    match class {
        StreamClass::Rpc if head.path.starts_with(LOCAL_PREFIX) => local_rpc(stream, head, route_class, &device, local.as_ref()).await,
        // A blob is an rpc at the lowest priority: the same request, a
        // streamed response, and terminals never wait behind it.
        StreamClass::Rpc | StreamClass::Blob => rpc(stream, head, route_class, &device, &loopback, local.as_ref()).await,
        StreamClass::Mux | StreamClass::Term => socket(stream, head, &device, &loopback).await,
    }
}

/// Answer a stream with `status` and a JSON body, without reaching loopback.
async fn answer(stream: Stream, (status, json): (u16, serde_json::Value)) {
    let writer = stream.writer();
    let head = ResponseHead {
        status,
        headers: vec![("content-type".into(), "application/json".into())],
    };
    if !send_head(&writer, &head).await {
        return;
    }
    let _ = writer.send(&bridge::message(Kind::Binary, json.to_string().as_bytes())).await;
    writer.close(CLOSE_DONE);
}

async fn send_head(writer: &StreamWriter, head: &ResponseHead) -> bool {
    match head.encode() {
        Ok(bytes) => writer.send(&bridge::message(Kind::Head, &bytes)).await.is_ok(),
        Err(_) => false,
    }
}

/// Whether a request whose body has just arrived is still to be served: judged
/// again on where its device stands now, since a device can open a stream and
/// hold back its `End` for as long as it likes. `None`: it was answered.
async fn still_served(stream: Stream, head: &RequestHead, route_class: RouteClass, device: &str, local: &dyn Local) -> Option<Stream> {
    match check_standing(route_class, local.standing_for(device, route_class == RouteClass::Posture)) {
        None => Some(stream),
        Some(refused) => {
            let route = head.path.split(['?', '#']).next().unwrap_or_default();
            tracing::warn!(%device, method = %head.method, %route, ?refused, "refused a request over a channel as it was dispatched");
            answer(stream, refused.answer()).await;
            None
        }
    }
}

/// One of the agent's own routes.
async fn local_rpc(mut stream: Stream, head: RequestHead, route_class: RouteClass, device: &str, local: &dyn Local) {
    let body = match read_body(&mut stream, 64 * 1024).await {
        Body::Whole(body) => body,
        Body::TooLarge | Body::Malformed => return stream.close(CLOSE_BAD_REQUEST),
        Body::Gone => return,
    };
    let Some(stream) = still_served(stream, &head, route_class, device, local).await else {
        return;
    };
    let path = head.path.split(['?', '#']).next().unwrap_or_default().to_string();
    let (status, json) = local.handle(device, &head.method, &path, &body).await;
    answer(stream, (status, json)).await;
}

async fn rpc(mut stream: Stream, head: RequestHead, route_class: RouteClass, device: &str, loopback: &Loopback, local: &dyn Local) {
    // A route with a cap of its own (a recording) is held to it and
    // answered as the route would be; any other is closed past the bridge's.
    let cap = body_cap(&head.method, &head.path);
    let body = match read_body(&mut stream, cap.max).await {
        Body::Whole(body) => body,
        Body::TooLarge => match cap.too_large() {
            Some(refusal) => {
                tracing::info!(%device, method = %head.method, max = cap.max, "a bridged request's body is past its route's cap");
                return answer(stream, refusal).await;
            }
            None => return stream.close(CLOSE_BAD_REQUEST),
        },
        Body::Malformed => return stream.close(CLOSE_BAD_REQUEST),
        Body::Gone => return,
    };
    let Some(stream) = still_served(stream, &head, route_class, device, local).await else {
        return;
    };
    if push_key_route(&head.method, &head.path) && local.push_renewing() {
        tracing::info!(%device, method = %head.method, "asked for the push key while it is renewed: to ask again");
        return answer(stream, push_renewing_answer()).await;
    }
    let Ok(method) = reqwest::Method::from_bytes(head.method.as_bytes()) else {
        return stream.close(CLOSE_BAD_REQUEST);
    };
    let url = format!("http://{}{}", loopback.addr, head.path);
    const LOOPBACK_RPC_TIMEOUT: Duration = Duration::from_secs(300);
    let mut request = loopback
        .http
        .request(method, url)
        .timeout(LOOPBACK_RPC_TIMEOUT)
        .header(CREDENTIAL_HEADER, &loopback.credential)
        .header(DEVICE_HEADER, device);
    for (name, value) in &head.headers {
        if FORWARDED.contains(&name.to_ascii_lowercase().as_str()) {
            request = request.header(name.as_str(), value.as_str());
        }
    }
    if !body.is_empty() {
        request = request.body(body);
    }
    let mut response = match request.send().await {
        Ok(r) => r,
        Err(error) => {
            tracing::warn!(%error, "a bridged request failed on loopback");
            return stream.close(CLOSE_UPSTREAM);
        }
    };
    let head = ResponseHead {
        status: response.status().as_u16(),
        headers: response
            .headers()
            .iter()
            .filter(|(name, _)| !DROPPED.contains(&name.as_str()))
            .filter_map(|(name, value)| Some((name.as_str().to_string(), value.to_str().ok()?.to_string())))
            .take(bridge::MAX_HEADERS)
            .collect(),
    };
    let writer = stream.writer();
    if !send_head(&writer, &head).await {
        return;
    }
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if writer.send(&bridge::message(Kind::Binary, &chunk)).await.is_err() {
                    return;
                }
            }
            Ok(None) => break,
            Err(_) => return writer.close(CLOSE_UPSTREAM),
        }
    }
    writer.close(CLOSE_DONE);
}

async fn socket(mut stream: Stream, head: RequestHead, device: &str, loopback: &Loopback) {
    let writer = stream.writer();
    let mut request = match format!("ws://{}{}", loopback.addr, head.path).into_client_request() {
        Ok(r) => r,
        Err(_) => return stream.close(CLOSE_BAD_REQUEST),
    };
    let headers = request.headers_mut();
    // Without both headers this would be a socket with no identity at all:
    // refused here rather than handed to the server as nobody.
    match (loopback.credential.parse(), device.parse()) {
        (Ok(credential), Ok(device)) => {
            headers.insert(CREDENTIAL_HEADER, credential);
            headers.insert(DEVICE_HEADER, device);
        }
        _ => return stream.close(CLOSE_BAD_REQUEST),
    }
    let socket = match tokio_tungstenite::connect_async_with_config(request, None, true).await {
        Ok((socket, _)) => socket,
        Err(error) => {
            let status = match &error {
                tokio_tungstenite::tungstenite::Error::Http(response) => response.status().as_u16(),
                _ => 502,
            };
            tracing::info!(status, "a bridged socket was refused on loopback");
            send_head(&writer, &ResponseHead { status, headers: vec![] }).await;
            return writer.close(CLOSE_UPSTREAM);
        }
    };
    // The socket's `open`, as the device sees it.
    if !send_head(
        &writer,
        &ResponseHead {
            status: 101,
            headers: vec![],
        },
    )
    .await
    {
        return;
    }
    let (mut sink, mut source) = socket.split();
    // Loopback → device.
    let down = {
        let writer = writer.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = source.next().await {
                let framed = match message {
                    Message::Text(t) => bridge::message(Kind::Text, t.as_bytes()),
                    Message::Binary(b) => bridge::message(Kind::Binary, &b),
                    Message::Close(_) => break,
                    _ => continue,
                };
                if writer.send(&framed).await.is_err() {
                    return;
                }
            }
            writer.close(CLOSE_DONE);
        })
    };
    // Device → loopback.
    let mut reader = MessageReader::new();
    'up: while let Some(StreamEvent::Data(data)) = stream.recv().await {
        reader.push(&data);
        loop {
            let message = match reader.next_message() {
                Ok(Some((Kind::Text, payload))) => match String::from_utf8(payload) {
                    Ok(text) => Message::Text(text.into()),
                    Err(_) => break 'up,
                },
                Ok(Some((Kind::Binary, payload))) => Message::Binary(payload.into()),
                Ok(Some(_)) | Err(_) => break 'up,
                Ok(None) => break,
            };
            if sink.send(message).await.is_err() {
                break 'up;
            }
        }
    }
    let _ = sink.send(Message::Close(None)).await;
    down.abort();
    writer.close(CLOSE_DONE);
}

#[cfg(test)]
mod tests;

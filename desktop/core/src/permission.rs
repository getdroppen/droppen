//! Media and web permission policy for the desktop app's web views.
//!
//! Without a permission handler, `wry` grants every `WKWebView` media-capture
//! request regardless of origin. The policy here allows **only** microphone
//! access requested by the main frame of this instance's local server
//! (`http://127.0.0.1:<port>` or `http://localhost:<port>`). Camera, screen
//! capture, combined camera+microphone, unknown permissions, subframes
//! (including external iframes, sandboxed plugin frames, and embedded app
//! frames), and every other origin are denied.

use std::fmt;

use url::{Host, Url};

/// The kind of permission a web page or frame asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionKind {
    /// Microphone audio capture (`getUserMedia({ audio: true })`).
    Microphone,
    /// Camera video capture (`getUserMedia({ video: true })`).
    Camera,
    /// Simultaneous camera and microphone capture.
    CameraAndMicrophone,
    /// Screen / window / tab capture (`getDisplayMedia`).
    DisplayCapture,
    /// Any other permission kind (geolocation, notifications, clipboard, etc.).
    Other,
}

/// The decision returned to the web view for a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    /// Allow the request.
    Allow,
    /// Deny the request.
    Deny,
}

/// A normalized `(scheme, host, port)` security origin as WebKit reports it in
/// `WKSecurityOrigin`, or extracted from a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    scheme: String,
    host: String,
    port: u16,
}

impl Origin {
    /// Build an origin from the raw components of a `WKSecurityOrigin`
    /// (`protocol`, `host`, `port`).
    ///
    /// WebKit reports `0` for a scheme's default port (or for an opaque/`null`
    /// origin, whose protocol and host are empty). Empty scheme/host, unknown
    /// default-port schemes, or out-of-range ports return `None`, which callers
    /// treat as an opaque (`null`) origin and deny.
    pub fn from_security_origin(protocol: &str, host: &str, port: i64) -> Option<Self> {
        if protocol.is_empty() || host.is_empty() {
            return None;
        }
        let scheme = protocol.to_ascii_lowercase();
        let resolved_port = if port == 0 {
            match scheme.as_str() {
                "http" => 80,
                "https" => 443,
                _ => return None,
            }
        } else {
            u16::try_from(port).ok()?
        };
        if resolved_port == 0 {
            return None;
        }
        Some(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port: resolved_port,
        })
    }

    /// Extract an origin from a parsed [`Url`].
    ///
    /// Only `http` and `https` URLs without userinfo carry a tuple origin this
    /// policy evaluates; `file:`, `blob:`, `data:`, `about:`, `tauri:`, and
    /// anything else return `None` (treated as opaque/disallowed).
    pub fn from_url(url: &Url) -> Option<Self> {
        let scheme = url.scheme();
        if !matches!(scheme, "http" | "https") {
            return None;
        }
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let port = url.port_or_known_default()?;
        if port == 0 {
            return None;
        }
        let host = match url.host()? {
            Host::Domain(domain) => domain.to_ascii_lowercase(),
            Host::Ipv4(addr) => addr.to_string(),
            Host::Ipv6(addr) => format!("[{addr}]"),
        };
        Some(Self {
            scheme: scheme.to_string(),
            host,
            port,
        })
    }

    /// Parse a raw origin or URL string (e.g. `"http://127.0.0.1:51234"`).
    ///
    /// Returns `None` for `"null"`, empty strings, `file://` URLs, `blob:`
    /// URLs, or malformed input.
    pub fn parse(raw: &str) -> Option<Self> {
        let url = Url::parse(raw).ok()?;
        Self::from_url(&url)
    }

    /// Whether this origin is this instance's local server on `server_port`:
    /// strictly `http://127.0.0.1:<server_port>` or
    /// `http://localhost:<server_port>`.
    pub fn is_local_server(&self, server_port: u16) -> bool {
        server_port != 0 && self.scheme == "http" && self.port == server_port && matches!(self.host.as_str(), "127.0.0.1" | "localhost")
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}:{}", self.scheme, self.host, self.port)
    }
}

/// Decide a permission request given the requesting origin, permission kind,
/// and this instance's local server port.
///
/// Only [`PermissionKind::Microphone`] from `http://127.0.0.1:<port>` or
/// `http://localhost:<port>` is allowed; `None` origin (opaque/`null`/`file:`/
/// unparseable), `None` server port, port mismatches, other hosts, other
/// schemes, and all non-microphone permission kinds are denied.
pub fn decide(origin: Option<&Origin>, kind: PermissionKind, server_port: Option<u16>) -> Decision {
    let Some(port) = server_port else {
        return Decision::Deny;
    };
    if kind != PermissionKind::Microphone {
        return Decision::Deny;
    }
    match origin {
        Some(origin) if origin.is_local_server(port) => Decision::Allow,
        _ => Decision::Deny,
    }
}

/// Decide a frame-initiated media permission request where WebKit supplies
/// both the top-level security origin and the initiating frame's details
/// (`is_main_frame`, `frame_origin`), together with the web view's current
/// main-frame URL origin.
///
/// Only a **main-frame** request whose top-level origin, frame origin, and
/// web-view origin all match this instance's local server is allowed to access
/// the microphone. Any subframe (external iframe, sandboxed plugin iframe, or
/// embedded app iframe) is denied.
pub fn decide_frame(
    is_main_frame: bool,
    top_origin: Option<&Origin>,
    frame_origin: Option<&Origin>,
    webview_origin: Option<&Origin>,
    kind: PermissionKind,
    server_port: Option<u16>,
) -> Decision {
    if !is_main_frame {
        return Decision::Deny;
    }
    if decide(top_origin, kind, server_port) != Decision::Allow {
        return Decision::Deny;
    }
    if decide(frame_origin, kind, server_port) != Decision::Allow {
        return Decision::Deny;
    }
    decide(webview_origin, kind, server_port)
}

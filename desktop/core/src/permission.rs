//! Media and web permission policy for the desktop app's web views.
//!
//! Without a permission handler, `wry` grants every `WKWebView` media-capture
//! request regardless of origin. The policy here allows **only** microphone
//! access requested by the main frame of this instance's local server
//! (`http://127.0.0.1:<port>`, matching [`crate::web::is_server`]). Camera,
//! screen capture, combined camera+microphone, unknown permissions, subframes
//! (including external iframes, sandboxed plugin frames, and embedded app
//! frames), and every other origin (including `localhost`) are denied.
//!
//! WebKitGTK (Linux) says neither which frame asks nor its origin: there the
//! request is decided by the main frame's URL alone ([`decide`] with a
//! [`MediaRequest`]'s kind), and the app keeps frames from asking at all by
//! other means (`src-tauri/src/permission.rs`).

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

/// What a WebKitGTK `WebKitUserMediaPermissionRequest` asks for, as its three
/// flags say: `is-for-audio-device`, `is-for-video-device` and
/// `webkit_user_media_permission_is_for_display_device`.
///
/// WebKitGTK tells a screen capture apart only by the display flag: a
/// `getDisplayMedia` request is for no camera and possibly for no microphone
/// either, so "neither audio nor video" is not taken to mean the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MediaRequest {
    /// The request is for a microphone.
    pub is_for_audio: bool,
    /// The request is for a camera.
    pub is_for_video: bool,
    /// The request is for the screen, a window or a tab.
    pub is_for_display: bool,
}

impl MediaRequest {
    /// The kind of permission the request is for. A screen capture is
    /// [`PermissionKind::DisplayCapture`] whatever else it asks for; a
    /// request for neither a microphone nor a camera is
    /// [`PermissionKind::Other`].
    pub fn kind(&self) -> PermissionKind {
        match (self.is_for_display, self.is_for_audio, self.is_for_video) {
            (true, _, _) => PermissionKind::DisplayCapture,
            (false, true, true) => PermissionKind::CameraAndMicrophone,
            (false, true, false) => PermissionKind::Microphone,
            (false, false, true) => PermissionKind::Camera,
            (false, false, false) => PermissionKind::Other,
        }
    }
}

/// The decision returned to the web view for a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    /// Allow the request.
    Allow,
    /// Deny the request.
    Deny,
}

/// Whether a permission request was initiated by the top-level document or a
/// nested frame (`<iframe>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameKind {
    /// The web view's main frame.
    Main,
    /// A subframe (`<iframe>`).
    Sub,
}

/// Context of a frame-initiated media permission request from WebKit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRequest<'a> {
    /// Whether the initiating frame is the main frame or a subframe.
    pub frame: FrameKind,
    /// Top-level security origin supplied by WebKit (`WKSecurityOrigin`).
    pub top_origin: Option<&'a Origin>,
    /// Security origin of the initiating frame (`WKFrameInfo.securityOrigin`).
    pub frame_origin: Option<&'a Origin>,
    /// Origin of the web view's active URL (`WKWebView.URL`).
    pub webview_origin: Option<&'a Origin>,
    /// The requested permission kind.
    pub kind: PermissionKind,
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
    /// strictly `http://127.0.0.1:<server_port>` (matching
    /// [`crate::web::is_server`]).
    pub fn is_local_server(&self, server_port: u16) -> bool {
        server_port != 0 && self.scheme == "http" && self.port == server_port && self.host == "127.0.0.1"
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
/// Only [`PermissionKind::Microphone`] from `http://127.0.0.1:<port>` is
/// allowed; `None` origin (opaque/`null`/`file:`/unparseable), `None` server
/// port, port mismatches, `localhost` or other hosts, other schemes, and all
/// non-microphone permission kinds are denied.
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
/// both the top-level security origin and the initiating frame's details,
/// together with the web view's current main-frame URL origin.
///
/// Only a [`FrameKind::Main`] request whose top-level origin, frame origin, and
/// web-view origin all match this instance's local server is allowed to access
/// the microphone. Any [`FrameKind::Sub`] request (external iframe, sandboxed
/// plugin iframe, or embedded app iframe) is denied.
pub fn decide_frame(request: &FrameRequest<'_>, server_port: Option<u16>) -> Decision {
    if request.frame != FrameKind::Main {
        return Decision::Deny;
    }
    if decide(request.top_origin, request.kind, server_port) != Decision::Allow {
        return Decision::Deny;
    }
    if decide(request.frame_origin, request.kind, server_port) != Decision::Allow {
        return Decision::Deny;
    }
    decide(request.webview_origin, request.kind, server_port)
}

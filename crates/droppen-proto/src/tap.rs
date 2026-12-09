//! Opt-in capture of hub-API traffic, for the contract check in `docs/hub-api/`
//! (`node docs/hub-api/check.mjs --traffic <file>`).
//!
//! Off unless `DROPPEN_HUB_API_TRAFFIC=<path>` is set. Then every captured JSON
//! HTTP body and WebSocket control message is appended to that file as one
//! JSONL line (created `0600`). Binary frames and binary bodies never are.

use std::io::Write;
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use serde_json::Value;

/// One thing that crossed the wire.
#[derive(Debug, Clone, Copy)]
pub enum Event<'a> {
    /// A JSON request body (`status: None`) or answer.
    Http {
        dir: &'a str,
        method: &'a str,
        url: &'a str,
        status: Option<u16>,
        body: &'a Value,
    },
    /// A JSON control message on `socket` (`/v1/client`, `/v1/connect`, …).
    Ws { socket: &'a str, dir: &'a str, body: &'a Value },
}

/// The capture file: `DROPPEN_HUB_API_TRAFFIC`, trimmed, an empty value
/// unset, as every Droppen binary reads its variables.
pub fn traffic_path() -> Option<std::path::PathBuf> {
    traffic_path_in(|name| std::env::var(name).ok())
}

/// [`traffic_path`] through `read`.
fn traffic_path_in(read: impl Fn(&str) -> Option<String>) -> Option<std::path::PathBuf> {
    read("DROPPEN_HUB_API_TRAFFIC")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(Into::into)
}

/// The capture file handle opened once per process, or `None` when disabled.
fn file() -> Option<&'static Mutex<std::fs::File>> {
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = traffic_path()?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path).ok().map(Mutex::new)
    })
    .as_ref()
}

/// Whether the process has an open capture file (`DROPPEN_HUB_API_TRAFFIC`).
pub fn is_active() -> bool {
    file().is_some()
}

/// The capture line of an HTTP body: `query` and `status` only when present.
#[derive(Serialize)]
struct HttpLine<'a> {
    src: &'a str,
    kind: &'static str,
    dir: &'a str,
    method: &'a str,
    path: &'a str,
    body: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
}

/// The capture line of a control message.
#[derive(Serialize)]
struct WsLine<'a> {
    src: &'a str,
    kind: &'static str,
    socket: &'a str,
    dir: &'a str,
    body: &'a Value,
}

/// Build the JSONL record for `event`.
pub fn line(src: &str, event: Event<'_>) -> Value {
    let line = match event {
        Event::Http {
            dir,
            method,
            url,
            status,
            body,
        } => {
            let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
            let target = after_scheme.find('/').map_or("/", |i| &after_scheme[i..]);
            let (path, query) = target.split_once('?').map_or((target, None), |(p, q)| (p, Some(q)));
            serde_json::to_value(HttpLine {
                src,
                kind: "http",
                dir,
                method,
                path,
                body,
                query,
                status,
            })
        }
        Event::Ws { socket, dir, body } => serde_json::to_value(WsLine {
            src,
            kind: "ws",
            socket,
            dir,
            body,
        }),
    };
    line.expect("a capture line encodes")
}

/// Append one record built by [`line`](fn@line) to the capture file, as a line.
/// Does nothing when no capture file is configured.
pub fn record(src: &str, event: Event<'_>) {
    let Some(file) = file() else { return };
    let mut text = line(src, event).to_string();
    text.push('\n');
    if let Ok(mut file) = file.lock() {
        let _ = file.write_all(text.as_bytes());
    }
}

/// Parse `text` as JSON and record it as a WebSocket control message if capture
/// is active. Non-JSON payloads are silently ignored.
pub fn record_ws_text(src: &str, socket: &str, dir: &str, text: &str) {
    if is_active() {
        if let Ok(body) = serde_json::from_str::<Value>(text) {
            record(src, Event::Ws { socket, dir, body: &body });
        }
    }
}

#[cfg(test)]
mod line_tests {
    use super::{line, Event};
    use serde_json::json;

    /// The line's exact bytes: one record, keys in written order (serde_json's
    /// `preserve_order`), the URL split into path and query. Every writer
    /// of the file — client, devkit, agent, relay — builds it here, so the
    /// contract check reads one shape.
    #[test]
    fn a_capture_line_has_the_documented_shape() {
        let body = json!({"t": "welcome", "b": 1});
        assert_eq!(
            line("devkit", Event::Ws { socket: "/v1/client", dir: "out", body: &body }).to_string(),
            r#"{"src":"devkit","kind":"ws","socket":"/v1/client","dir":"out","body":{"t":"welcome","b":1}}"#
        );
        assert_eq!(
            line(
                "agent",
                Event::Http {
                    dir: "in",
                    method: "GET",
                    url: "https://hub.example/v1/me?x=1",
                    status: Some(200),
                    body: &body,
                }
            )
            .to_string(),
            r#"{"src":"agent","kind":"http","dir":"in","method":"GET","path":"/v1/me","body":{"t":"welcome","b":1},"query":"x=1","status":200}"#
        );
    }
}

#[cfg(test)]
mod absent_keys_tests {
    use super::{line, Event};
    use serde_json::json;

    /// A request has no status, and a URL without a query has no query: the
    /// keys are left out, never null.
    #[test]
    fn a_request_line_leaves_out_status_and_query() {
        let body = json!({"account": "a-1"});
        let event = Event::Http {
            dir: "out",
            method: "POST",
            url: "https://hub.example/v1/session/challenge",
            status: None,
            body: &body,
        };
        assert_eq!(
            line("agent", event),
            json!({"src": "agent", "kind": "http", "dir": "out", "method": "POST", "path": "/v1/session/challenge", "body": {"account": "a-1"}})
        );
    }
}

#[cfg(test)]
mod traffic_path_tests {
    use super::traffic_path_in;

    fn path_in(vars: &[(&str, &str)]) -> Option<String> {
        let vars: std::collections::HashMap<&str, &str> = vars.iter().copied().collect();
        traffic_path_in(|name| vars.get(name).map(|v| v.to_string())).map(|p| p.display().to_string())
    }

    #[test]
    fn the_capture_path_is_read_by_its_droppen_name_only() {
        assert_eq!(path_in(&[("DROPPEN_HUB_API_TRAFFIC", " /tmp/x.jsonl ")]), Some("/tmp/x.jsonl".into()));
        assert_eq!(path_in(&[("DROPPEN_HUB_API_TRAFFIC", " ")]), None, "empty is unset");
        let asked = std::cell::RefCell::new(Vec::new());
        traffic_path_in(|name| {
            asked.borrow_mut().push(name.to_string());
            None
        });
        assert_eq!(asked.into_inner(), ["DROPPEN_HUB_API_TRAFFIC"], "no other name, the one from before the rename included");
    }
}

//! Opt-in capture of the hub-API traffic this crate exchanges, for the
//! contract check in `docs/hub-api/` (`node docs/hub-api/check.mjs --traffic
//! <file>`).
//!
//! Whoever uses the crate may install a [`Tap`] of its own ([`set`]) — the
//! local install does, so its records say `"src": "agent"` and a device
//! session's token never reaches the file. Without one, events fall through to
//! [`droppen_proto::tap::record`] as `"src": "client"`.

use std::sync::OnceLock;

use serde_json::Value;

pub use droppen_proto::tap::{line, record, traffic_path, Event};

/// Where the capture goes.
pub trait Tap: Send + Sync {
    fn record(&self, event: Event<'_>);
}

static TAP: OnceLock<Box<dyn Tap>> = OnceLock::new();

/// Install `tap` for this process (the first one wins): `false` when one was
/// already there.
pub fn set(tap: Box<dyn Tap>) -> bool {
    TAP.set(tap).is_ok()
}

fn emit(event: Event<'_>) {
    if let Some(tap) = TAP.get() {
        tap.record(event);
        return;
    }
    record("client", event);
}

fn active() -> bool {
    TAP.get().is_some() || droppen_proto::tap::is_active()
}

/// A JSON request body, before it is sent to `url`.
pub fn http_out(method: &str, url: &str, body: &Value) {
    if active() {
        emit(Event::Http {
            dir: "out",
            method,
            url,
            status: None,
            body,
        });
    }
}

/// An answer from `url` (`body`: its JSON, or `null` when it had none).
pub fn http_in(method: &str, url: &str, status: u16, body: &Value) {
    if active() {
        emit(Event::Http {
            dir: "in",
            method,
            url,
            status: Some(status),
            body,
        });
    }
}

/// A control message sent on `socket`, as sent.
pub fn sent(socket: &str, text: String) -> String {
    if active() {
        if let Ok(body) = serde_json::from_str::<Value>(&text) {
            emit(Event::Ws {
                socket,
                dir: "out",
                body: &body,
            });
        }
    }
    text
}

/// A control message received on `socket`.
pub fn got<'a>(socket: &str, text: &'a str) -> &'a str {
    if active() {
        if let Ok(body) = serde_json::from_str::<Value>(text) {
            emit(Event::Ws {
                socket,
                dir: "in",
                body: &body,
            });
        }
    }
    text
}

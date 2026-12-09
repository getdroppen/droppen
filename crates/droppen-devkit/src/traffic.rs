//! Opt-in capture of the echo agent's hub-API WebSocket traffic, for the
//! contract check in `docs/hub-api/` (`node docs/hub-api/check.mjs --traffic
//! <file>`). HTTP requests and `/v1/client` sockets go through `droppen-client`
//! and are captured there automatically.

/// A control message sent on `socket` (`/v1/agent`, `/v1/connect`).
pub fn sent(socket: &str, text: String) -> String {
    droppen_proto::tap::record_ws_text("devkit", socket, "out", &text);
    text
}

/// A control message received on `socket`.
pub fn got<'a>(socket: &str, text: &'a str) -> &'a str {
    droppen_proto::tap::record_ws_text("devkit", socket, "in", text);
    text
}

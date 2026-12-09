//! Opt-in capture of this relay's control link to the Hub (`/v1/relay`), for
//! the contract check in `docs/hub-api/` (`node docs/hub-api/check.mjs
//! --traffic <file>`).
//!
//! Off unless `DROPPEN_HUB_API_TRAFFIC=<path>` is set. Then every JSON message on
//! the link is appended to that file as one line, `{"src": "relay", "kind":
//! "ws", "socket": "/v1/relay", "dir": "in"|"out", "body"}` (created `0600`).

/// A message to the Hub, as sent.
pub fn sent(text: String) -> String {
    droppen_proto::tap::record_ws_text("relay", "/v1/relay", "out", &text);
    text
}

/// A message from the Hub, as received.
pub fn got(text: &str) -> &str {
    droppen_proto::tap::record_ws_text("relay", "/v1/relay", "in", text);
    text
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    /// The only test in this crate that touches the capture: the file is
    /// opened once per process, from the variable set here.
    #[test]
    fn a_captured_line_is_the_message_and_its_direction() {
        let path = std::env::temp_dir().join(format!("droppen-relay-core-traffic-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::env::set_var("DROPPEN_HUB_API_TRAFFIC", &path);
        assert_eq!(super::sent(r#"{"t":"health","conns":1}"#.into()), r#"{"t":"health","conns":1}"#);
        assert_eq!(super::got(r#"{"t":"keys","ticket_keys":[]}"#), r#"{"t":"keys","ticket_keys":[]}"#);
        super::sent("not json".into());
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(
            lines,
            [
                json!({"src": "relay", "kind": "ws", "socket": "/v1/relay", "dir": "out", "body": {"t": "health", "conns": 1}}),
                json!({"src": "relay", "kind": "ws", "socket": "/v1/relay", "dir": "in", "body": {"t": "keys", "ticket_keys": []}}),
            ]
        );
    }
}

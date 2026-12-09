//! The bridge's reading of an event-stream answer ([`super`]): each event's
//! JSON-RPC messages written to `stdout` as they come, and an error for every
//! request the stream ends without answering.

use std::io::Write;

use serde_json::Value;

use super::{BridgeSession, MAX_BRIDGE_RESPONSE_BYTES};

impl<W: Write + Send + 'static> BridgeSession<W> {
    pub(super) async fn handle_sse_response(
        &self,
        mut response: reqwest::Response,
        request_ids: &[Value],
        is_initialize: bool,
    ) {
        let mut total_bytes: usize = 0;
        let mut line_buf: Vec<u8> = Vec::new();
        let mut event_data: Vec<String> = Vec::new();
        let mut answered_ids: Vec<Value> = Vec::new();

        loop {
            let chunk = match tokio::time::timeout(self.config.idle_timeout, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    if !line_buf.is_empty() {
                        let line = String::from_utf8_lossy(&line_buf).into_owned();
                        self.process_sse_line(&line, &mut event_data, &mut answered_ids, is_initialize).await;
                    }
                    self.flush_sse_event(&mut event_data, &mut answered_ids, is_initialize).await;
                    break;
                }
                Ok(Err(error)) => {
                    let safe = self.scrub(&error.without_url().to_string());
                    self.emit_missing_errors(
                        request_ids,
                        &answered_ids,
                        -32003,
                        &format!("MCP server \"{}\" SSE stream error: {safe}", self.config.server_name),
                    );
                    return;
                }
                Err(_) => {
                    self.emit_missing_errors(
                        request_ids,
                        &answered_ids,
                        -32004,
                        &format!("MCP server \"{}\" SSE stream timed out", self.config.server_name),
                    );
                    return;
                }
            };

            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > MAX_BRIDGE_RESPONSE_BYTES {
                self.emit_missing_errors(
                    request_ids,
                    &answered_ids,
                    -32003,
                    &format!("MCP server \"{}\" SSE stream exceeded size limit", self.config.server_name),
                );
                return;
            }

            line_buf.extend_from_slice(&chunk);
            while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
                let mut raw_line: Vec<u8> = line_buf.drain(..=pos).collect();
                raw_line.pop(); // strip '\n'
                if raw_line.last() == Some(&b'\r') {
                    raw_line.pop();
                }
                let line = String::from_utf8_lossy(&raw_line).into_owned();
                self.process_sse_line(&line, &mut event_data, &mut answered_ids, is_initialize).await;
            }
        }

        // If the stream closed cleanly without answering one or more requests,
        // emit a JSON-RPC error so the caller does not hang.
        self.emit_missing_errors(
            request_ids,
            &answered_ids,
            -32003,
            &format!("MCP server \"{}\" closed SSE stream before answering", self.config.server_name),
        );
    }

    async fn process_sse_line(
        &self,
        line: &str,
        event_data: &mut Vec<String>,
        answered_ids: &mut Vec<Value>,
        is_initialize: bool,
    ) {
        if line.is_empty() {
            self.flush_sse_event(event_data, answered_ids, is_initialize).await;
            return;
        }
        if line.starts_with(':') {
            return; // SSE comment / keepalive
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.strip_prefix(' ').unwrap_or(rest);
            event_data.push(data.to_string());
        }
    }

    async fn flush_sse_event(
        &self,
        event_data: &mut Vec<String>,
        answered_ids: &mut Vec<Value>,
        is_initialize: bool,
    ) {
        if event_data.is_empty() {
            return;
        }
        let payload = event_data.join("\n");
        event_data.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            self.capture_protocol_version(&value, is_initialize).await;
            collect_answered_ids(&value, answered_ids);
            self.emit_value(value);
        }
    }
}

/// Record any JSON-RPC response `"id"` values observed in an SSE event.
fn collect_answered_ids(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if (map.contains_key("result") || map.contains_key("error")) && map.contains_key("id") {
                if let Some(id) = map.get("id") {
                    out.push(id.clone());
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_answered_ids(item, out);
            }
        }
        _ => {}
    }
}

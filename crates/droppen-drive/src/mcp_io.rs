//! Framing and JSON-RPC 2.0 responses both stdio MCP bridges share: the agent
//! bus's (`mcp-agents`) and the extra MCP servers' (`mcp-bridge`).

use std::io::BufRead;

use serde::Serialize;
use serde_json::Value;

/// One `\n`-framed line read from a bridge's `stdin`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StdinLine {
    /// A complete line, its `\n` included when it had one.
    Line(String),
    /// Longer than the limit; drained through its `\n`.
    TooLong,
    /// Not UTF-8.
    InvalidUtf8,
}

/// Read one `\n`-terminated line up to `limit` bytes. Oversized lines are
/// drained cleanly through `\n` (or EOF) without further allocation so the next
/// frame starts at a clean boundary.
pub(crate) fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> std::io::Result<Option<StdinLine>> {
    let mut buf = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            if too_long {
                return Ok(Some(StdinLine::TooLong));
            }
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(match String::from_utf8(buf) {
                Ok(line) => StdinLine::Line(line),
                Err(_) => StdinLine::InvalidUtf8,
            }));
        }
        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let take = newline_pos + 1;
            if !too_long {
                if buf.len() + take > limit {
                    too_long = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..take]);
                }
            }
            reader.consume(take);
            if too_long {
                return Ok(Some(StdinLine::TooLong));
            }
            return Ok(Some(match String::from_utf8(buf) {
                Ok(line) => StdinLine::Line(line),
                Err(_) => StdinLine::InvalidUtf8,
            }));
        }
        let len = available.len();
        if !too_long {
            if buf.len() + len > limit {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
}

/// Whether a `Content-Type` names a Streamable HTTP event stream.
pub(crate) fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// How [`read_bounded_body`] handles a response longer than `max_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyLimit {
    /// Fail with [`BoundedBodyError::TooLarge`] as soon as a chunk would exceed `max_bytes`.
    Reject,
    /// Stop at `max_bytes` and return `(bytes, true)`.
    Truncate,
}

/// Failure while reading a bounded HTTP response body.
pub(crate) enum BoundedBodyError {
    /// The response exceeded `max_bytes` in [`BodyLimit::Reject`] mode.
    TooLarge,
    /// Reading did not finish before the deadline; `partial` holds bytes read so far.
    Timeout { partial: Vec<u8> },
    /// Underlying transport error; `partial` holds bytes read so far.
    Transport { error: reqwest::Error, partial: Vec<u8> },
}

/// Read up to `max_bytes` from `response` before `deadline`.
/// Returns `(bytes, truncated)` where `truncated` is only `true` in [`BodyLimit::Truncate`] mode
/// when the upstream sent at least `max_bytes + 1` bytes.
pub(crate) async fn read_bounded_body(
    mut response: reqwest::Response,
    deadline: tokio::time::Instant,
    max_bytes: usize,
    mode: BodyLimit,
) -> Result<(Vec<u8>, bool), BoundedBodyError> {
    let mut buf = Vec::new();
    let mut truncated = false;
    loop {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err(BoundedBodyError::Timeout { partial: buf });
        };
        if remaining.is_zero() {
            return Err(BoundedBodyError::Timeout { partial: buf });
        }
        match tokio::time::timeout(remaining, response.chunk()).await {
            Ok(Ok(Some(chunk))) => match mode {
                BodyLimit::Reject => {
                    if buf.len().saturating_add(chunk.len()) > max_bytes {
                        return Err(BoundedBodyError::TooLarge);
                    }
                    buf.extend_from_slice(&chunk);
                }
                BodyLimit::Truncate => {
                    let space = max_bytes.saturating_sub(buf.len());
                    if chunk.len() > space {
                        buf.extend_from_slice(&chunk[..space]);
                        truncated = true;
                        break;
                    }
                    buf.extend_from_slice(&chunk);
                }
            },
            Ok(Ok(None)) => break,
            Ok(Err(error)) => return Err(BoundedBodyError::Transport { error, partial: buf }),
            Err(_) => return Err(BoundedBodyError::Timeout { partial: buf }),
        }
    }
    Ok((buf, truncated))
}

#[derive(Debug, Serialize)]
pub(crate) struct RpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcResponse {
    pub(crate) fn ok(id: Value, result: impl Serialize) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(serde_json::to_value(result).expect("serializable RPC result")),
            error: None,
        }
    }

    pub(crate) fn error(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }

    pub(crate) fn parse_error(message: impl Into<String>) -> Self {
        Self::error(Value::Null, -32700, message)
    }

    pub(crate) fn invalid_request(message: impl Into<String>) -> Self {
        Self::error(Value::Null, -32600, message)
    }

    pub(crate) fn method_not_found(id: Value, method: &str) -> Self {
        Self::error(id, -32601, format!("method not found: {method}"))
    }

    pub(crate) fn invalid_params(id: Value, message: impl Into<String>) -> Self {
        Self::error(id, -32602, message)
    }

    pub(crate) fn to_json_string(&self) -> String {
        // Every field is a string, an integer, or an already-parsed `Value`, so serialization cannot fail.
        serde_json::to_string(self)
            .unwrap_or_else(|_| r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"internal error"}}"#.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_bounded_line_retries_eintr() {
        struct InterruptOnceReader<'a> {
            interrupted: bool,
            data: &'a [u8],
            pos: usize,
        }
        impl std::io::Read for InterruptOnceReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let rem = &self.data[self.pos..];
                let n = rem.len().min(buf.len());
                buf[..n].copy_from_slice(&rem[..n]);
                self.pos += n;
                Ok(n)
            }
        }
        impl BufRead for InterruptOnceReader<'_> {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "EINTR"));
                }
                Ok(&self.data[self.pos..])
            }
            fn consume(&mut self, amt: usize) {
                self.pos = (self.pos + amt).min(self.data.len());
            }
        }

        let mut reader = InterruptOnceReader {
            interrupted: false,
            data: b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
            pos: 0,
        };
        let line = read_bounded_line(&mut reader, 1024).expect("should retry EINTR");
        assert_eq!(
            line,
            Some(StdinLine::Line("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_string()))
        );
    }

    #[test]
    fn an_oversized_line_is_drained_and_invalid_utf8_is_named() {
        let mut reader = std::io::Cursor::new(b"0123456789abcdef\n\xff\xfe\nok\n".to_vec());
        assert_eq!(read_bounded_line(&mut reader, 8).expect("read"), Some(StdinLine::TooLong));
        assert_eq!(read_bounded_line(&mut reader, 8).expect("read"), Some(StdinLine::InvalidUtf8));
        assert_eq!(read_bounded_line(&mut reader, 8).expect("read"), Some(StdinLine::Line("ok\n".into())));
        assert_eq!(read_bounded_line(&mut reader, 8).expect("read"), None);
    }

    #[test]
    fn event_streams_are_recognized_with_parameters_and_any_case() {
        assert!(is_event_stream("text/event-stream"));
        assert!(is_event_stream("Text/Event-Stream; charset=utf-8"));
        assert!(!is_event_stream("application/json"));
        assert!(!is_event_stream(""));
    }

    #[test]
    fn rpc_response_to_json_string_matches_wire_format() {
        let err = RpcResponse::error(serde_json::json!("req-\"中文\""), -32603, "the MCP server exited");
        assert_eq!(
            err.to_json_string(),
            r#"{"jsonrpc":"2.0","id":"req-\"中文\"","error":{"code":-32603,"message":"the MCP server exited"}}"#
        );

        let ok = RpcResponse::ok(serde_json::json!(7), serde_json::json!({"ok": true}));
        assert_eq!(ok.to_json_string(), r#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#);
    }
}

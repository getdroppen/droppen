//! What a hosted process writes: its stdout read a line at a time, bounded,
//! and how each line is routed if it is a JSON-RPC message.

use std::sync::Arc;

use serde::de::{Deserializer, IgnoredAny, Visitor};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::ChildStdout;

use super::super::proxy::MAX_PROXY_RESPONSE_BYTES;
use super::Hosted;

/// What routing a message takes: its `id`, and whether it has a `result` or
/// an `error` and no `method` (a response). Read without building the rest.
#[derive(Debug, Deserialize)]
pub(super) struct Head {
    #[serde(default)]
    pub(super) id: ScalarId,
    #[serde(default, deserialize_with = "present")]
    method: bool,
    #[serde(default, deserialize_with = "present")]
    pub(super) result: bool,
    #[serde(default, deserialize_with = "present")]
    error: bool,
}

impl Head {
    pub(super) fn answers(&self) -> bool {
        !self.method && (self.result || self.error)
    }
}

/// A JSON-RPC id: a string, a number or `null`. Anything else is not a
/// message, and is refused before it is read any further.
#[derive(Debug, Default, PartialEq)]
pub(super) struct ScalarId(Value);

impl PartialEq<ScalarId> for Value {
    fn eq(&self, other: &ScalarId) -> bool {
        *self == other.0
    }
}

impl<'de> Deserialize<'de> for ScalarId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Scalar;
        impl Visitor<'_> for Scalar {
            type Value = ScalarId;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string, a number or null")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::String(value.to_string())))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::from(value)))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::from(value)))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::from(value)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::Null))
            }
        }
        deserializer.deserialize_any(Scalar)
    }
}

/// `true`, for a member that is there, whatever its value.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(deserializer).map(|_| true)
}

/// How a line the process wrote is routed, if it is a JSON-RPC message: a
/// JSON object, never an array or a bare value.
pub(super) fn head(text: &str) -> Option<Head> {
    if !text.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// One stdout line, bounded.
enum Line {
    Complete(Vec<u8>),
    TooLong,
}

/// Read one line of at most `max` bytes; a longer one is drained through its
/// newline and reported as [`Line::TooLong`].
async fn read_line(reader: &mut BufReader<ChildStdout>, max: usize) -> std::io::Result<Option<Line>> {
    let mut line = Vec::new();
    let read = (&mut *reader).take(max as u64 + 1).read_until(b'\n', &mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') || line.len() <= max {
        return Ok(Some(Line::Complete(line)));
    }
    loop {
        let mut rest = Vec::new();
        let read = (&mut *reader).take(64 * 1024).read_until(b'\n', &mut rest).await?;
        if read == 0 || rest.last() == Some(&b'\n') {
            return Ok(Some(Line::TooLong));
        }
    }
}

/// Route what the process writes until it closes its stdout, then stop it.
pub(super) async fn read_stdout(one: Arc<Hosted>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    while let Ok(Some(line)) = read_line(&mut reader, MAX_PROXY_RESPONSE_BYTES).await {
        let Line::Complete(bytes) = line else { continue };
        let Ok(text) = String::from_utf8(bytes) else { continue };
        // One line of an event stream: a carriage return would end it early,
        // and is whitespace to JSON wherever it may stand.
        let text = text.trim_end().replace('\r', " ");
        one.deliver(text).await;
    }
    one.stop_in_background("it closed its output");
}

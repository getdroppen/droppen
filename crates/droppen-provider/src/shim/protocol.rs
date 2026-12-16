//! Shared wire protocol constants and message types for the session shim.
//!
//! Kept as a leaf module with no runtime dependency on the shim process host,
//! the client connector, or the streaming reader.

use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::{Link, Ring};

// ------------------------------------------------------------------ protocol

/// The first line the shim sends, keyed by this.
pub(super) const HELLO: &str = "shim_hello";

/// The line the shim splices in where output was lost.
pub(super) const GAP: &str = "shim_gap";

/// The one line the shim reads rather than forwards.
///
/// Closing claude's stdin is the polite way to end a session — claude finishes
/// what it is doing and exits zero — and it is also exactly what the shim must
/// *never* do when a client disappears. Those two cannot both be "the socket
/// closed", so asking for it is explicit.
///
/// This costs the byte pump its purity: the client's side of the stream is read
/// a line at a time and one line is compared before being passed on. Lossless,
/// because that side of the stream is stream-json and therefore lines already —
/// the bytes forwarded are the bytes received, newline included — and safe from
/// collision, because the key is the shim's own and could never appear as a
/// stream-json request claude would accept.
pub const CLOSE_STDIN: &str = "{\"shim_stdin\":\"close\"}";

// ----------------------------------------------------------------- constants

/// How much of claude's stdout is kept for a client that is not there.
///
/// 100 MiB, which is a lot, and is meant to be: the window this exists for is a
/// server upgrade, and a turn that spends it printing must not come back
/// truncated. It is a cap on a `VecDeque` that starts empty, so an idle session
/// pays nothing for it.
pub const DEFAULT_BUFFER_BYTES: usize = 100 * 1024 * 1024;

/// Maximum bytes buffered for a single stdout line read from a session shim.
///
/// Lines larger than this cap are drained without buffering the full payload
/// and reported as [`Output::Oversized`] so callers can fail fast on oversized
/// RPC responses while skipping oversized streaming notifications.
pub const MAX_SHIM_LINE_BYTES: usize = 32 * 1024 * 1024;

/// How long a client that has connected has to send its cursor line.
///
/// A shim that never times this out leaks a task per stalled peer, and the peers
/// it must survive are servers being killed mid-handshake.
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// What a session shim leaves behind when claude exits.
///
/// A status *or* a signal, never both and never neither, because that is what a
/// unix wait status is. Both are optional on the wire so a reader of a tombstone
/// written by an older shim is never surprised by a missing field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    /// claude's exit code, absent when a signal ended it.
    pub status: Option<i32>,
    /// The signal that ended claude, absent when it exited on its own.
    pub signal: Option<i32>,
    /// When it exited, ISO-8601.
    pub at: String,
}

/// What claude said, one line at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// One line of claude's stdout, newline stripped.
    Line(String),
    /// Output was lost while nothing was attached or while a client fell
    /// behind the ring.
    ///
    /// The bytes between these two offsets overflowed the shim's ring. For
    /// normal lines the ring drops whole lines — see [`Ring::push`] — so what
    /// follows is parseable even though it is not complete. When a single line
    /// itself exceeds the ring capacity, the shim splices a gap marker
    /// mid-line; the client emits [`Output::Oversized`] for the drained prefix
    /// up to `from`, then this [`Output::Gap`] advancing [`Link::at`] to `to`,
    /// and drains any headless tail segment as `Output::Oversized { has_rpc_id: false }`.
    Gap {
        /// The first offset that was lost.
        from: u64,
        /// The first offset that was not.
        to: u64,
    },
    /// One stdout line exceeded [`MAX_SHIM_LINE_BYTES`] (or was cut short by a
    /// mid-line ring overflow gap) and was drained without buffering the full
    /// payload.
    Oversized {
        /// Bytes read and drained from the shim stream for this oversized
        /// segment, newline included (or prefix bytes up to `from` when a
        /// mid-line gap marker ended the segment). For lines within
        /// [`DEFAULT_BUFFER_BYTES`] this equals the line's full wire size; if
        /// a single line also overflowed the shim's ring buffer, the shim
        /// splices a gap marker mid-line so this count covers only the drained
        /// segment up to that marker (not bytes dropped by the ring), and any
        /// non-JSON headless tail after the gap is reported separately with
        /// `has_rpc_id: false`.
        bytes: u64,
        /// Whether the line's JSON object carried a non-null top-level `"id"`
        /// member (a JSON-RPC response or server-initiated request rather than
        /// a notification). Always `false` for headless tail segments after a
        /// mid-line gap.
        has_rpc_id: bool,
    },
}

//! Client-side streaming reader for the session shim socket.
//!
//! Reads newline-delimited stdout from a `session-shim` connection while:
//! - keeping [`super::Link::at`] byte-exact against the shim's replay cursor;
//! - draining lines longer than [`super::MAX_SHIM_LINE_BYTES`] in bounded
//!   memory and reporting them as [`super::Output::Oversized`];
//! - detecting both standalone and mid-line `{"shim_gap":{"from":A,"to":B}}\n`
//!   markers — including markers split across chunk boundaries — before UTF-8
//!   decoding and without feeding marker bytes into [`TopLevelIdScanner`];
//! - tracking headless tail segments that follow a mid-line gap so they never
//!   trigger false `has_rpc_id = true` errors while preserving complete JSON
//!   object lines that start immediately after the gap.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};
use tokio::sync::mpsc;

use super::{Output, GAP, MAX_SHIM_LINE_BYTES};

/// Maximum wire length of a `{"shim_gap":{"from":A,"to":B}}\n` marker:
/// 20 (`{"shim_gap":{"from":`) + 20 (`u64::MAX`) + 6 (`,"to":`) + 20 (`u64::MAX`) + 3 (`}}\n`).
pub(super) const MAX_GAP_MARKER_LEN: usize = 69;

/// Exact byte prefix of every gap marker emitted by `replay`.
const GAP_PREFIX: &[u8] = b"{\"shim_gap\":{\"from\":";

/// Exact separator between `from` and `to` inside a gap marker.
const GAP_MID: &[u8] = b",\"to\":";

/// Exact terminator of every gap marker emitted by `replay` (never `\r\n`).
const GAP_SUFFIX: &[u8] = b"}}\n";

/// Chunk size used while draining an oversized line past the line cap.
const DISCARD_CHUNK: usize = 64 * 1024;

/// Capacity ceiling to shrink `raw` back to after handling a large line or
/// large-prefix mid-line gap so transient multi-megabyte buffers are released.
const RAW_SHRINK_CAP: usize = 64 * 1024;

/// A verified `{"shim_gap":{"from":A,"to":B}}\n` marker at the end of a read
/// buffer or sliding tail window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TrailingGap {
    /// First stdout byte offset dropped by the shim ring.
    pub(super) from: u64,
    /// First stdout byte offset retained after the gap.
    pub(super) to: u64,
    /// Number of real stdout bytes read on this line before the gap marker.
    /// Zero for a standalone gap line; positive for a mid-line gap.
    pub(super) prefix_bytes: u64,
    /// Exact byte length of the trailing gap marker including `\n`.
    pub(super) marker_len: usize,
}

/// Inspect the trailing bytes of `buf` for a genuine shim gap marker.
///
/// Validates three independent properties before accepting a match:
/// 1. Exact wire syntax (`{"shim_gap":{"from":<u64>,"to":<u64>}}\n`), using
///    reverse search (`rposition`) so a spoofed prefix inside the trailing
///    69-byte window cannot shadow a real trailing marker, and canonical
///    `format!` round-trip comparison to reject whitespace, leading zeros, or
///    `\r\n`.
/// 2. Pure `&[u8]` matching prior to any lossy UTF-8 conversion, so truncated
///    multi-byte UTF-8 sequences before the marker never perturb byte lengths.
/// 3. Exact stream-offset continuity (`line_start + prefix_bytes == from`) and
///    strict forward progress (`to > from`).
pub(super) fn parse_trailing_gap(buf: &[u8], line_start: u64, total_read: u64) -> Option<TrailingGap> {
    if !buf.ends_with(GAP_SUFFIX) {
        return None;
    }
    let tail_start = buf.len().saturating_sub(MAX_GAP_MARKER_LEN);
    let tail = &buf[tail_start..];
    let pos = tail.windows(GAP_PREFIX.len()).rposition(|window| window == GAP_PREFIX)?;
    let candidate = &tail[pos..];
    let marker_len = candidate.len();

    let body = candidate.strip_prefix(GAP_PREFIX)?.strip_suffix(GAP_SUFFIX)?;
    let mid = body.windows(GAP_MID.len()).position(|window| window == GAP_MID)?;
    let from = std::str::from_utf8(&body[..mid]).ok()?.parse::<u64>().ok()?;
    let to = std::str::from_utf8(&body[mid + GAP_MID.len()..]).ok()?.parse::<u64>().ok()?;

    let canonical = format!("{{\"{GAP}\":{{\"from\":{from},\"to\":{to}}}}}\n");
    if candidate != canonical.as_bytes() {
        return None;
    }

    let prefix_bytes = total_read.checked_sub(marker_len as u64)?;
    if line_start.checked_add(prefix_bytes) != Some(from) || to <= from {
        return None;
    }

    Some(TrailingGap {
        from,
        to,
        prefix_bytes,
        marker_len,
    })
}

/// Fixed-capacity trailing window (69 B) for Phase 2 oversized line draining.
///
/// Every byte pushed through the window is delayed by at most
/// [`MAX_GAP_MARKER_LEN`] bytes before reaching [`TopLevelIdScanner`]. That
/// guarantees:
/// - a mid-line gap marker split across `raw -> discard[0]` or any two
///   `discard` chunks is always intact in [`Self::as_slice`];
/// - no byte of a genuine gap marker is ever fed to [`TopLevelIdScanner`];
/// - a normal oversized line flushes all remaining bytes on `\n` so a
///   top-level `"id"` near the end of the line is never missed.
#[derive(Debug)]
struct TailWindow {
    buf: [u8; MAX_GAP_MARKER_LEN],
    len: usize,
}

impl TailWindow {
    fn new() -> Self {
        Self {
            buf: [0; MAX_GAP_MARKER_LEN],
            len: 0,
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    fn push(&mut self, slice: &[u8], scanner: &mut TopLevelIdScanner) {
        if slice.len() >= MAX_GAP_MARKER_LEN {
            if self.len > 0 {
                scanner.feed(&self.buf[..self.len]);
            }
            let keep_from = slice.len() - MAX_GAP_MARKER_LEN;
            if keep_from > 0 {
                scanner.feed(&slice[..keep_from]);
            }
            self.buf.copy_from_slice(&slice[keep_from..]);
            self.len = MAX_GAP_MARKER_LEN;
            return;
        }

        let total = self.len + slice.len();
        if total > MAX_GAP_MARKER_LEN {
            let overflow = total - MAX_GAP_MARKER_LEN;
            scanner.feed(&self.buf[..overflow]);
            self.buf.copy_within(overflow..self.len, 0);
            self.len -= overflow;
        }
        self.buf[self.len..self.len + slice.len()].copy_from_slice(slice);
        self.len += slice.len();
    }

    fn flush_all(&mut self, scanner: &mut TopLevelIdScanner) {
        if self.len > 0 {
            scanner.feed(&self.buf[..self.len]);
            self.len = 0;
        }
    }

    fn flush_prefix(&mut self, marker_len: usize, scanner: &mut TopLevelIdScanner) {
        let prefix_len = self.len.saturating_sub(marker_len);
        if prefix_len > 0 {
            scanner.feed(&self.buf[..prefix_len]);
        }
        self.len = 0;
    }
}

/// Drive the client-side shim read loop using production limits.
pub(super) async fn read_loop<R>(reader: R, inbound_tx: mpsc::UnboundedSender<(Output, u64)>)
where
    R: AsyncBufRead + Unpin,
{
    read_loop_with_limits(reader, inbound_tx, MAX_SHIM_LINE_BYTES, DISCARD_CHUNK).await;
}

/// Drive the client-side shim read loop with caller-supplied line and discard
/// chunk limits (parameterized for deterministic unit tests).
pub(super) async fn read_loop_with_limits<R>(reader: R, inbound_tx: mpsc::UnboundedSender<(Output, u64)>, max_line_bytes: usize, discard_chunk: usize)
where
    R: AsyncBufRead + Unpin,
{
    ShimReader::new(reader, inbound_tx, max_line_bytes, discard_chunk).run().await;
}

/// Stateful line-framing reader over one shim socket.
struct ShimReader<R> {
    reader: R,
    inbound_tx: mpsc::UnboundedSender<(Output, u64)>,
    max_line_bytes: usize,
    discard_chunk: usize,
    /// Exact byte offset in the child's stdout stream after the last emitted
    /// item, kept in lockstep with the shim's replay cursor.
    at: u64,
    /// Set after a mid-line gap so the following segment is treated as a
    /// headless tail unless it is a standalone complete JSON object line.
    after_midline_gap: bool,
}

impl<R: AsyncBufRead + Unpin> ShimReader<R> {
    fn new(reader: R, inbound_tx: mpsc::UnboundedSender<(Output, u64)>, max_line_bytes: usize, discard_chunk: usize) -> Self {
        Self {
            reader,
            inbound_tx,
            max_line_bytes,
            discard_chunk: discard_chunk.max(1),
            at: 0,
            after_midline_gap: false,
        }
    }

    async fn run(mut self) {
        let mut raw = Vec::new();
        loop {
            raw.clear();
            let line_start = self.at;
            let limit = (self.max_line_bytes.saturating_add(1)) as u64;
            let read = match (&mut self.reader).take(limit).read_until(b'\n', &mut raw).await {
                Ok(0) | Err(_) => return,
                Ok(read) => read as u64,
            };

            let keep_going = if raw.len() > self.max_line_bytes && !raw.ends_with(b"\n") {
                self.handle_phase2(&mut raw, line_start, read).await
            } else {
                let ok = self.handle_phase1(&raw, line_start, read);
                if raw.capacity() > RAW_SHRINK_CAP {
                    raw.clear();
                    raw.shrink_to(RAW_SHRINK_CAP);
                }
                ok
            };

            if !keep_going {
                return;
            }
        }
    }

    /// Handle a line whose newline landed within `max_line_bytes + 1` bytes
    /// (or ended at EOF without a newline).
    fn handle_phase1(&mut self, raw: &[u8], line_start: u64, read: u64) -> bool {
        if let Some(gap) = parse_trailing_gap(raw, line_start, read) {
            return self.emit_gap(gap, || {
                let prefix_len = raw.len().saturating_sub(gap.marker_len);
                let mut scanner = TopLevelIdScanner::default();
                scanner.feed(&raw[..prefix_len]);
                scanner.has_rpc_id()
            });
        }

        self.at = line_start.saturating_add(read);
        if self.after_midline_gap {
            self.after_midline_gap = false;
            if !is_complete_json_object_line(raw) {
                tracing::warn!(bytes = read, "session shim skipped headless tail after mid-line gap");
                return self.send(Output::Oversized {
                    bytes: read,
                    has_rpc_id: false,
                });
            }
        }

        let decoded = String::from_utf8_lossy(raw);
        let text = decoded.trim_end_matches('\n').trim_end_matches('\r');
        self.send(Output::Line(text.to_string()))
    }

    /// Drain a line that exceeded `max_line_bytes` without hitting `\n` in
    /// Phase 1, preserving bounded memory and checking for a mid-line gap
    /// marker at the terminating `\n`.
    async fn handle_phase2(&mut self, raw: &mut Vec<u8>, line_start: u64, initial_read: u64) -> bool {
        let mut id_scanner = if self.after_midline_gap {
            TopLevelIdScanner::disabled()
        } else {
            TopLevelIdScanner::default()
        };
        let mut tail = TailWindow::new();
        tail.push(raw, &mut id_scanner);
        raw.clear();
        raw.shrink_to(RAW_SHRINK_CAP);

        let mut total_oversized = initial_read;
        let mut discard = Vec::new();
        loop {
            discard.clear();
            match (&mut self.reader).take(self.discard_chunk as u64).read_until(b'\n', &mut discard).await {
                Ok(0) | Err(_) => return false,
                Ok(n) => {
                    tail.push(&discard, &mut id_scanner);
                    total_oversized = total_oversized.saturating_add(n as u64);
                    if discard.ends_with(b"\n") {
                        break;
                    }
                }
            }
        }

        if let Some(gap) = parse_trailing_gap(tail.as_slice(), line_start, total_oversized) {
            return self.emit_gap(gap, || {
                tail.flush_prefix(gap.marker_len, &mut id_scanner);
                id_scanner.has_rpc_id()
            });
        }

        tail.flush_all(&mut id_scanner);
        let has_rpc_id = !self.after_midline_gap && id_scanner.has_rpc_id();
        self.at = line_start.saturating_add(total_oversized);
        self.after_midline_gap = false;
        tracing::warn!(bytes = total_oversized, has_rpc_id, "session shim skipped oversized stdout line");
        self.send(Output::Oversized {
            bytes: total_oversized,
            has_rpc_id,
        })
    }

    /// Emit events for a verified standalone (`prefix_bytes == 0`) or mid-line
    /// (`prefix_bytes > 0`) gap marker and advance `self.at` to `gap.to`.
    fn emit_gap(&mut self, gap: TrailingGap, prefix_has_rpc_id: impl FnOnce() -> bool) -> bool {
        if gap.prefix_bytes == 0 {
            self.at = gap.to;
            // Preserve `after_midline_gap` across consecutive standalone gaps.
            return self.send(Output::Gap { from: gap.from, to: gap.to });
        }

        let has_rpc_id = !self.after_midline_gap && prefix_has_rpc_id();
        tracing::warn!(
            bytes = gap.prefix_bytes,
            from = gap.from,
            to = gap.to,
            has_rpc_id,
            "session shim detected mid-line gap"
        );
        self.at = gap.from;
        if !self.send(Output::Oversized {
            bytes: gap.prefix_bytes,
            has_rpc_id,
        }) {
            return false;
        }
        self.at = gap.to;
        self.after_midline_gap = true;
        self.send(Output::Gap { from: gap.from, to: gap.to })
    }

    fn send(&self, output: Output) -> bool {
        self.inbound_tx.send((output, self.at)).is_ok()
    }
}

/// Check whether a Phase 1 line arriving after a mid-line gap is a complete
/// JSON object rather than a headless tail fragment.
///
/// Uses [`serde::de::IgnoredAny`] so validation allocates no DOM while
/// rejecting any truncated prefix/suffix, trailing tokens, or plain-text tail.
fn is_complete_json_object_line(raw: &[u8]) -> bool {
    let trimmed = strip_trailing_eol(raw).trim_ascii();
    trimmed.starts_with(b"{") && trimmed.ends_with(b"}") && serde_json::from_slice::<serde::de::IgnoredAny>(trimmed).is_ok()
}

/// Strip trailing `\n` then `\r` bytes to match line-delivery trimming.
fn strip_trailing_eol(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes.strip_suffix(b"\n") {
        bytes = rest;
    }
    while let Some(rest) = bytes.strip_suffix(b"\r") {
        bytes = rest;
    }
    bytes
}

/// Streaming, constant-memory scanner checking whether a JSON object line
/// carries a non-null top-level `"id"` member (JSON-RPC response or
/// server-initiated request), ignoring nested `"id"` members inside `params` or
/// `result`.
#[derive(Debug, Default)]
pub(super) struct TopLevelIdScanner {
    done: bool,
    has_rpc_id: bool,
    started: bool,
    depth: usize,
    in_string: bool,
    escape: bool,
    expect_key: bool,
    capturing_key: bool,
    key_buf: [u8; 2],
    key_len: usize,
    awaiting_id_colon: bool,
    awaiting_id_value: bool,
}

impl TopLevelIdScanner {
    fn disabled() -> Self {
        Self {
            done: true,
            ..Self::default()
        }
    }

    pub(super) fn has_rpc_id(&self) -> bool {
        self.has_rpc_id
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) {
        if self.done {
            return;
        }
        let mut i = 0;
        while i < bytes.len() {
            if !self.started {
                let b = bytes[i];
                if b.is_ascii_whitespace() {
                    i += 1;
                    continue;
                }
                if b == b'{' {
                    self.started = true;
                    self.depth = 1;
                    self.expect_key = true;
                    i += 1;
                    continue;
                }
                self.done = true;
                return;
            }
            if self.in_string {
                i = self.feed_string(bytes, i);
                continue;
            }
            let b = bytes[i];
            if self.awaiting_id_value {
                if b.is_ascii_whitespace() {
                    i += 1;
                    continue;
                }
                if !matches!(b, b'n' | b',' | b'}' | b']') {
                    self.has_rpc_id = true;
                    self.done = true;
                    return;
                }
                self.awaiting_id_value = false;
            }
            if self.awaiting_id_colon {
                if b.is_ascii_whitespace() {
                    i += 1;
                    continue;
                }
                self.awaiting_id_colon = false;
                if b == b':' {
                    self.awaiting_id_value = true;
                    self.expect_key = false;
                    i += 1;
                    continue;
                }
            }
            match b {
                b'"' => {
                    self.in_string = true;
                    if self.depth == 1 && self.expect_key {
                        self.capturing_key = true;
                        self.key_len = 0;
                    }
                }
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 0 {
                        self.done = true;
                        return;
                    }
                }
                b':' if self.depth == 1 => self.expect_key = false,
                b',' if self.depth == 1 => self.expect_key = true,
                _ => {}
            }
            i += 1;
        }
    }

    /// Consume bytes while inside a JSON string literal, returning the next index.
    fn feed_string(&mut self, bytes: &[u8], mut i: usize) -> usize {
        if self.escape {
            self.escape = false;
            return i + 1;
        }
        if !self.capturing_key {
            return match bytes[i..].iter().position(|&b| b == b'"' || b == b'\\') {
                Some(offset) => {
                    i += offset;
                    if bytes[i] == b'\\' {
                        self.escape = true;
                    } else {
                        self.in_string = false;
                    }
                    i + 1
                }
                None => bytes.len(),
            };
        }
        let b = bytes[i];
        if b == b'\\' {
            self.escape = true;
            self.capturing_key = false;
        } else if b == b'"' {
            self.in_string = false;
            self.capturing_key = false;
            if self.key_len == 2 && &self.key_buf == b"id" {
                self.awaiting_id_colon = true;
            }
        } else if self.key_len < 2 {
            self.key_buf[self.key_len] = b;
            self.key_len += 1;
        } else {
            self.capturing_key = false;
        }
        i + 1
    }
}

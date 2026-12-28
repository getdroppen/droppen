//! Bounded and lossy-UTF-8 line readers for JSONL transcript files.
//!
//! Provides byte-capped head and tail readers ([`read_head_lines`],
//! [`read_tail_lines`]), a growing-chunk backwards line scanner
//! ([`BackwardLines`]), and a streaming lossy line reader ([`LossyLines`])
//! alongside its terminator-stripping helper ([`line_text`]).

use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::compressed;

/// Read at most `max_bytes` from the tail of a file and return complete JSONL lines.
///
/// The transcript in the form it is on disk ([`crate::compressed`]): a
/// compressed one is decoded from its start to reach its tail, and the tail
/// kept for the next ask.
pub async fn read_tail_lines(path: &Path, max_bytes: u64) -> std::io::Result<Vec<String>> {
    let (found, mut file) = compressed::open(path).await?;
    let (buf, cut) = if compressed::is_compressed(&found) {
        compressed::tail(&found, file, max_bytes).await?
    } else {
        let size = file.metadata().await?.len();
        let start = size.saturating_sub(max_bytes);
        file.seek(std::io::SeekFrom::Start(start)).await?;
        let mut buf = Vec::with_capacity((size - start) as usize);
        file.read_to_end(&mut buf).await?;
        (buf, start > 0)
    };
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The first line is almost certainly cut in half unless we read from 0.
    if cut && !lines.is_empty() {
        lines.remove(0);
    }
    Ok(lines.into_iter().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
}

/// The first chunk [`BackwardLines`] reads, and the size every fixed-window
/// tail reader in this crate uses: the common case is one read of this much.
const BACKWARD_FIRST_CHUNK: usize = 64 * 1024;
/// The ceiling the chunk size doubles to once the first one was not enough.
const BACKWARD_MAX_CHUNK: usize = 1024 * 1024;

/// Complete JSONL lines from the end of a file backwards, newest first.
///
/// A fixed-size tail window answers "what happened last" only when the last
/// interesting entry is *small*. Real Claude transcripts are not: a single
/// `tool_result` line can be 1.35 MB and a pair of `queue-operation` entries can
/// be 88 KB, so any question answered by scanning back to the first entry that
/// settles it needs a window that grows until the answer is found rather than
/// one measured in bytes.
///
/// The read policy is what keeps that affordable. The first chunk is
/// [`BACKWARD_FIRST_CHUNK`] — the same single read a 64 KiB tail costs — and
/// only a caller whose answer is *not* in it pays for a second, doubling to
/// [`BACKWARD_MAX_CHUNK`]. `budget` caps the total read; once it is spent
/// [`BackwardLines::next_line`] answers `None` and [`BackwardLines::capped`]
/// says why, so a caller can tell "the file ended" from "I stopped looking".
pub struct BackwardLines {
    file: tokio::fs::File,
    /// Offset of the earliest byte read so far; everything below is unread.
    cursor: u64,
    /// The leading fragment of the last chunk, whose start lies below `cursor`.
    pending: Vec<u8>,
    /// Complete lines from the last chunk, newest first, not yet handed out.
    ready: Vec<String>,
    /// Total bytes read, against `budget`.
    scanned: u64,
    budget: u64,
    /// Set when `budget` ran out with the file not fully read.
    capped: bool,
    step: usize,
}

impl BackwardLines {
    /// Open `path` for backwards reading, reading at most `budget` bytes.
    pub async fn open(path: &Path, budget: u64) -> std::io::Result<Self> {
        Self::open_until(path, u64::MAX, budget).await
    }

    /// [`BackwardLines::open`], from `end` back rather than from the end the
    /// file has when it is opened: a caller that measured the file reads what
    /// it measured, not also what was appended since — which would push the
    /// start of its budget past what it meant to read.
    pub async fn open_until(path: &Path, end: u64, budget: u64) -> std::io::Result<Self> {
        let file = tokio::fs::File::open(path).await?;
        let size = file.metadata().await?.len().min(end);
        Ok(Self {
            file,
            cursor: size,
            pending: Vec::new(),
            ready: Vec::new(),
            scanned: 0,
            budget,
            capped: false,
            step: BACKWARD_FIRST_CHUNK,
        })
    }

    /// Whether the walk stopped at its byte budget rather than at the file's start.
    pub fn capped(&self) -> bool {
        self.capped
    }

    /// How many bytes have been read so far.
    pub fn scanned(&self) -> u64 {
        self.scanned
    }

    /// The next line back from the end, without its terminator.
    ///
    /// `None` means either the start of the file or the budget; ask
    /// [`BackwardLines::capped`] which. Blank lines are skipped, matching
    /// [`read_tail_lines`].
    pub async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            if let Some(line) = self.ready.pop() {
                return Ok(Some(line));
            }
            if self.cursor == 0 {
                // The last thing left is the file's first line, which is whole.
                let first = std::mem::take(&mut self.pending);
                if first.iter().any(|byte| !byte.is_ascii_whitespace()) {
                    return Ok(Some(String::from_utf8_lossy(&first).into_owned()));
                }
                return Ok(None);
            }
            if self.scanned >= self.budget {
                self.capped = true;
                return Ok(None);
            }
            self.read_chunk().await?;
        }
    }

    /// Read one more chunk below `cursor` and split it into lines.
    async fn read_chunk(&mut self) -> std::io::Result<()> {
        let step = self.step.min(usize::try_from(self.budget - self.scanned).unwrap_or(usize::MAX)).max(1);
        let start = self.cursor.saturating_sub(step as u64);
        let len = (self.cursor - start) as usize;
        self.file.seek(std::io::SeekFrom::Start(start)).await?;
        let mut buf = vec![0u8; len];
        self.file.read_exact(&mut buf).await?;
        self.cursor = start;
        self.scanned += len as u64;
        self.step = self.step.saturating_mul(2).min(BACKWARD_MAX_CHUNK);

        // The fragment held from last time completes the chunk's final line: it
        // ran up to a newline that was consumed when that chunk was split.
        buf.append(&mut self.pending);
        let mut parts = buf.split(|byte| *byte == b'\n');
        // The first piece starts below `start`, so it is only whole at offset 0.
        let parts_head = parts.next().unwrap_or_default().to_vec();
        // The rest are kept in file order: `next_line` pops from the end, the
        // newest of them. The fragment is held back — at offset 0 it is the
        // file's own first line and `next_line` yields it last of all.
        self.ready = parts
            .filter(|part| part.iter().any(|byte| !byte.is_ascii_whitespace()))
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect();
        self.pending = parts_head;
        Ok(())
    }
}

/// Read at most `max_bytes` from the head of a file and return complete JSONL lines.
///
/// The transcript in the form it is on disk ([`crate::compressed`]): a
/// compressed one is decoded only as far as that.
pub async fn read_head_lines(path: &Path, max_bytes: usize) -> std::io::Result<Vec<String>> {
    let mut buf = Vec::new();
    compressed::open_text(path, compressed::PART_READ)
        .await?
        .take(max_bytes as u64)
        .read_to_end(&mut buf)
        .await?;
    let read = buf.len();
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // Drop the final partial line unless we read the whole file.
    if read == max_bytes {
        lines.pop();
    }
    Ok(lines.into_iter().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
}

/// A JSONL reader that decodes lossily, so bad bytes cost one line, not the file.
///
/// [`tokio::io::AsyncBufReadExt::lines`] answers `Err(InvalidData)` for a line
/// that is not valid UTF-8, and every caller propagates that with `?` — so a
/// single stray byte anywhere in a transcript abandons the rest of the walk and
/// blanks the session. Reading raw bytes and decoding each line with
/// [`String::from_utf8_lossy`] is what [`read_tail_lines`] and
/// [`read_head_lines`] already do; this is the streaming form of it, for files
/// far too large to hold in memory.
///
/// Only a genuine I/O error is still an error.
pub struct LossyLines<R> {
    reader: R,
    buffer: Vec<u8>,
}

impl LossyLines<Box<dyn tokio::io::AsyncBufRead + Send + Unpin>> {
    /// Open `path` for line-by-line lossy reading, in the form it is on disk:
    /// a compressed transcript ([`crate::compressed`]) as the text it decodes
    /// to.
    ///
    /// A plain one is read [`compressed::WHOLE_READ`] at a time: what reads a
    /// transcript line by line reads all of it, and a long one read 8 KiB at a
    /// time spent most of its parse waiting on the reads.
    pub async fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            reader: compressed::open_text(path, compressed::WHOLE_READ).await?,
            buffer: Vec::new(),
        })
    }
}

impl<R: tokio::io::AsyncBufRead + Unpin> LossyLines<R> {
    /// The next line without its terminator, or `None` at end of file.
    pub async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        use tokio::io::AsyncBufReadExt;

        self.buffer.clear();
        if self.reader.read_until(b'\n', &mut self.buffer).await? == 0 {
            return Ok(None);
        }
        Ok(Some(line_text(&self.buffer)))
    }
}

/// A line as read, its terminator included if it has one, as text: without
/// the terminator, and decoded lossily ([`LossyLines`]).
pub(crate) fn line_text(raw: &[u8]) -> String {
    let mut end = raw.len();
    if end > 0 && raw[end - 1] == b'\n' {
        end -= 1;
    }
    // A file written on Windows keeps the carriage return out of the JSON.
    if end > 0 && raw[end - 1] == b'\r' {
        end -= 1;
    }
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

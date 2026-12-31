//! Shared runtime primitives for ACP-backed providers: child process group
//! supervision, rolling stderr capture, multimodal `session/prompt` content
//! block construction, and append-only JSONL transcript writing.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    ContentBlock as WireContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, ResourceLink,
    TextContent, TextResourceContents,
};
use droppen_instance::paths::Paths;
use droppen_provider::chat_attachments::{
    read_chat_image, read_chat_text_file, ChatAttachmentError, MAX_IMAGE_TOTAL_BYTES,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::process::Child;

use crate::protocol::PromptCapabilities;

/// How much of the agent's stderr is kept for the message a failure is
/// reported with.
pub const STDERR_TAIL: usize = 4 * 1024;
/// How long a killed agent is waited for.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// How long the end of the agent's stderr is waited for once it is gone: a
/// failure is reported with what it said last, which can still be in the pipe.
const STDERR_SETTLE: Duration = Duration::from_secs(2);

/// The agent process, leading a process group of its own: what it starts — a
/// helper, a language server, a shell it forked — is stopped with it.
pub struct Process(Child);

impl Process {
    /// Wrap a spawned child that leads its own process group.
    pub fn new(child: Child) -> Self {
        Self(child)
    }

    /// The OS process id of the agent process while it is alive.
    pub fn pid(&self) -> Option<u32> {
        self.0.id()
    }

    /// Wait up to `grace` for it to exit on its own, then [`Process::kill`] it
    /// — exited or not, while it is unreaped, so what it left running in its
    /// group goes too.
    pub async fn end(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        while !self.exited() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.kill().await;
    }

    /// Whether it has exited, seen without reaping it: `waitid` with
    /// `WNOWAIT` leaves it a zombie, so its pid still names its group.
    fn exited(&self) -> bool {
        let Some(pid) = self.0.id() else { return true };
        // SAFETY: a zeroed `siginfo_t` is a valid out-parameter, and `waitid`
        // with `WNOHANG | WNOWAIT` on a child of this process only reads its
        // state.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let found = libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            // macOS reports a stopped child here too: only an exit counts.
            found == 0
                && info.si_pid() != 0
                && matches!(info.si_code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED)
        }
    }

    /// Kill it and everything in its group, and reap it.
    pub async fn kill(&mut self) {
        self.kill_group();
        let _ = tokio::time::timeout(KILL_WAIT, self.0.wait()).await;
    }

    /// `SIGKILL` its group. Only while it is unreaped: until then its pid, and
    /// so the group's id, cannot be anybody else's.
    fn kill_group(&self) {
        if let Some(pid) = self.0.id() {
            droppen_base::procs::signal_group(pid, libc::SIGKILL);
        }
    }
}

impl Drop for Process {
    /// A process dropped before it was reaped — by a check whose request was
    /// cancelled, or a session the server stopped with — takes its group with
    /// it.
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// The last [`STDERR_TAIL`] bytes the agent wrote to stderr.
#[derive(Clone)]
pub struct StderrTail {
    kept: Arc<Mutex<Ring>>,
    /// `true` once stderr is closed.
    ended: tokio::sync::watch::Receiver<bool>,
}

/// The bytes [`StderrTail`] keeps.
#[derive(Debug, Default)]
struct Ring {
    bytes: VecDeque<u8>,
    /// Bytes were dropped off the front: the first line is the end of one.
    wrapped: bool,
}

impl Ring {
    fn push(&mut self, read: &[u8]) {
        self.bytes.extend(read);
        let excess = self.bytes.len().saturating_sub(STDERR_TAIL);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.wrapped = true;
        }
    }

    /// The last few non-empty lines. A line the ring cut is left out: the
    /// start of a value it held is gone, so the rest of it could not be
    /// recognised to be redacted.
    fn text(&self) -> String {
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        let whole = if self.wrapped {
            text.split_once('\n').map_or("", |(_, rest)| rest)
        } else {
            &text
        };
        let lines: Vec<&str> = whole.lines().filter(|line| !line.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(8)..].join("\n")
    }
}

impl StderrTail {
    /// Spawn a background task draining `stderr` into a bounded tail buffer.
    pub fn follow(mut stderr: tokio::process::ChildStderr) -> Self {
        let (ended_tx, ended) = tokio::sync::watch::channel(false);
        let tail = Self {
            kept: Arc::default(),
            ended,
        };
        let kept = tail.kept.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(read) = stderr.read(&mut buffer).await {
                if read == 0 {
                    break;
                }
                kept.lock().unwrap_or_else(|e| e.into_inner()).push(&buffer[..read]);
            }
            let _ = ended_tx.send(true);
        });
        tail
    }

    /// The last few non-empty lines.
    pub fn text(&self) -> String {
        self.kept.lock().unwrap_or_else(|e| e.into_inner()).text()
    }

    /// [`StderrTail::text`] once stderr is closed, or [`STDERR_SETTLE`] has
    /// passed: for a process that is gone, what it wrote last.
    pub async fn settled(&self) -> String {
        let mut ended = self.ended.clone();
        let _ = tokio::time::timeout(STDERR_SETTLE, ended.wait_for(|ended| *ended)).await;
        self.text()
    }
}

/// Build an RFC 8089 `file://` URI for an absolute local path, percent-encoding
/// characters outside the unreserved/path-safe set.
pub fn file_uri(path: &str) -> String {
    let mut encoded = String::with_capacity("file://".len() + path.len());
    encoded.push_str("file://");
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn file_display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// Build ACP `session/prompt` content blocks matching what the agent declared
/// in `initialize.agentCapabilities.promptCapabilities`:
///
/// * Images -> `ContentBlock::Image` (base64 + mimeType + `file://` URI) when
///   `caps.image` is true and the image is valid PNG/JPEG/GIF/WebP within caps;
///   otherwise `ContentBlock::ResourceLink` plus a concise path fallback.
/// * Files -> `ContentBlock::Resource(TextResourceContents)` when
///   `caps.embedded_context` is true and the file is UTF-8 within caps;
///   otherwise `ContentBlock::ResourceLink` plus a concise path fallback.
/// * Escaped or hard-linked uploads fail loudly.
pub async fn build_prompt_blocks(
    paths: &Paths,
    text: &str,
    images: &[String],
    files: &[String],
    caps: &PromptCapabilities,
) -> Result<Vec<WireContentBlock>, String> {
    if images.is_empty() && files.is_empty() {
        return Ok(vec![WireContentBlock::Text(TextContent::new(text.to_string()))]);
    }

    let mut extra_blocks = Vec::new();
    let mut fallback_paths = Vec::new();
    let mut image_total = 0u64;
    let mut text_total = 0u64;

    for path in images {
        let uri = file_uri(path);
        if caps.image {
            match read_chat_image(paths, path).await {
                Ok(img) if image_total.saturating_add(img.raw_len) <= MAX_IMAGE_TOTAL_BYTES => {
                    image_total = image_total.saturating_add(img.raw_len);
                    extra_blocks.push(WireContentBlock::Image(
                        ImageContent::new(img.data, img.media_type).uri(uri),
                    ));
                    continue;
                }
                Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                    return Err(error.to_string());
                }
                Ok(_) | Err(_) => {}
            }
        }
        extra_blocks.push(WireContentBlock::ResourceLink(ResourceLink::new(file_display_name(path), uri)));
        fallback_paths.push(path.clone());
    }

    for path in files {
        let uri = file_uri(path);
        if caps.embedded_context {
            match read_chat_text_file(paths, path, &mut text_total).await {
                Ok(content) => {
                    extra_blocks.push(WireContentBlock::Resource(EmbeddedResource::new(
                        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(content, uri)),
                    )));
                    continue;
                }
                Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                    return Err(error.to_string());
                }
                Err(_) => {}
            }
        }
        extra_blocks.push(WireContentBlock::ResourceLink(ResourceLink::new(file_display_name(path), uri)));
        fallback_paths.push(path.clone());
    }

    let prompt_text = if fallback_paths.is_empty() {
        text.to_string()
    } else {
        let list = fallback_paths
            .iter()
            .map(|path| format!("- {path}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{text}\n\n[{} attached file(s):]\n{list}", fallback_paths.len())
    };
    let mut blocks = Vec::with_capacity(1 + extra_blocks.len());
    if !prompt_text.is_empty() || extra_blocks.is_empty() {
        blocks.push(WireContentBlock::Text(TextContent::new(prompt_text)));
    }
    blocks.extend(extra_blocks);
    Ok(blocks)
}

/// An append-only ACP JSONL transcript file handle.
pub struct Transcript {
    path: PathBuf,
    file: tokio::fs::File,
    /// Check the file's final byte before the next write so a trailing half-line
    /// gets a leading `\n` (set on open and after any failed write; cleared on
    /// success so steady-state appends do not read disk).
    check_newline: bool,
}

impl Transcript {
    /// Open or create `path` for appending JSONL records.
    pub async fn open(path: &Path) -> std::io::Result<Self> {
        let file = tokio::fs::OpenOptions::new().read(true).create(true).append(true).open(path).await?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            check_newline: true,
        })
    }

    /// Open an existing transcript at `path` for appending JSONL records
    /// without creating a new file if it has been moved or removed.
    pub async fn open_existing(path: &Path) -> std::io::Result<Self> {
        let file = tokio::fs::OpenOptions::new().read(true).append(true).open(path).await?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            check_newline: true,
        })
    }

    /// The path of this transcript file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append records. They are in the file when this returns `true`: the feed
    /// is poked, or the session seen gone, right after, and whoever reads the
    /// transcript then must find them. A failed write is logged and the turn
    /// goes on: losing a line of the view is better than stopping the work it
    /// describes — and this returns `false` so callers know the transcript was
    /// not updated.
    pub async fn append(&mut self, records: &[Value]) -> bool {
        if records.is_empty() {
            return true;
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(false) = crate::testing::intercept_append_at(&self.path, records).await {
            self.check_newline = true;
            return false;
        }
        // A tokio file's write only hands the bytes to a blocking task; the
        // flush waits for that write to finish.
        let check_newline = self.check_newline;
        let written: std::io::Result<()> = async {
            let mut text = String::new();
            if check_newline {
                let len = self.file.metadata().await?.len();
                if len > 0 {
                    let mut last = [0u8; 1];
                    self.file.seek(std::io::SeekFrom::Start(len - 1)).await?;
                    self.file.read_exact(&mut last).await?;
                    if last[0] != b'\n' {
                        text.push('\n');
                    }
                }
            }
            for record in records {
                text.push_str(&record.to_string());
                text.push('\n');
            }
            self.file.write_all(text.as_bytes()).await?;
            self.file.flush().await
        }
        .await;
        if let Err(error) = written {
            self.check_newline = true;
            tracing::warn!(%error, "cannot write an ACP transcript");
            return false;
        }
        self.check_newline = false;
        true
    }

    /// Translate and append `replay` updates only when the transcript on disk
    /// does not yet hold any conversation records (e.g., reopening a session
    /// whose local JSONL file was empty or lost).
    pub async fn append_replay_if_empty(&mut self, replay: &[crate::protocol::SessionUpdate]) {
        if replay.is_empty() || crate::transcript::has_conversation(&self.path).await {
            return;
        }
        let mut translator = crate::transcript::Translator::default();
        let mut records: Vec<Value> = replay.iter().flat_map(|update| translator.replayed(update)).collect();
        records.extend(translator.flush());
        self.append(&records).await;
    }

    /// Best-effort clear of a dangerous permission mode (`turbo`, `yolo`, etc.)
    /// from an existing ACP-format transcript while preserving its `model`,
    /// `effort`, original record timestamp (`at`), file modification time, and
    /// any safe permission selection.
    ///
    /// Appends a clearing `config` record without creating a missing file;
    /// write errors are logged by [`Self::append`].
    pub async fn clear_dangerous_permission(path: &Path) {
        let Some(choice) = crate::transcript::read_cli_choice(path).await else {
            return;
        };
        if !choice
            .permission
            .0
            .as_deref()
            .is_some_and(droppen_provider::models::is_dangerous_permission)
        {
            return;
        }
        let original_mtime = tokio::fs::metadata(path).await.ok().and_then(|meta| meta.modified().ok());
        let Ok(mut transcript) = Self::open_existing(path).await else {
            return;
        };
        transcript
            .append(&[crate::transcript::Record::Config {
                model: choice.model.0.as_deref(),
                effort: choice.effort.0.as_deref(),
                permission: None,
            }
            .stamped_at(choice.at.0.as_deref())])
            .await;
        drop(transcript);
        if let Some(mtime) = original_mtime {
            let restore_path = path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(file) = std::fs::File::options().write(true).open(&restore_path) {
                    let _ = file.set_modified(mtime);
                }
            })
            .await;
        }
    }
}

/// Append an `error` record to an existing active transcript without creating
/// missing files or modifying archived ones. Returns `true` when written or
/// when no active transcript exists; returns `false` on I/O failure.
pub async fn append_active_error(store: &crate::store::TranscriptStore, session_id: &str, message: &str) -> bool {
    let Some((_, path)) = store.locate(session_id).await else { return true };
    let mut transcript = match Transcript::open_existing(&path).await {
        Ok(transcript) => transcript,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(error) => {
            tracing::warn!(session = %session_id, %error, "cannot open active transcript for restart notice");
            return false;
        }
    };
    transcript.append(&[crate::transcript::Record::Error { message }.stamped()]).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_the_stderr_ring_cut_is_left_out() {
        let mut ring = Ring::default();
        ring.push(b"first\n\nsecond\n");
        assert_eq!(ring.text(), "first\nsecond", "nothing cut: every line");

        // 28 bytes, then enough to push all but the last 10 of them out.
        let mut ring = Ring::default();
        ring.push(b"token tok-very-secret-value\n");
        let mut rest = vec![b'x'; STDERR_TAIL - 21];
        rest.extend_from_slice(b"\nlast line\n");
        ring.push(&rest);
        let text = ring.text();
        assert!(!text.contains("value"), "the cut line's end is not shown: {text}");
        assert!(text.ends_with("xx\nlast line"), "{text}");
    }

    #[test]
    fn file_uri_encodes_spaces_and_unicode() {
        assert_eq!(file_uri("/tmp/a b/图片.png"), "file:///tmp/a%20b/%E5%9B%BE%E7%89%87.png");
    }

    #[tokio::test]
    async fn build_prompt_blocks_uses_native_blocks_when_supported_and_falls_back_cleanly() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let dir = paths.uploads_dir().join("u1");
        std::fs::create_dir_all(&dir).expect("uploads dir");
        let png_path = dir.join("shot.png");
        let txt_path = dir.join("notes.txt");
        let bin_path = dir.join("blob.bin");
        std::fs::write(&png_path, [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2]).expect("png");
        std::fs::write(&txt_path, b"hello world").expect("txt");
        std::fs::write(&bin_path, [0xff, 0xfe, 0x00]).expect("bin");

        let images = vec![png_path.to_string_lossy().into_owned()];
        let files = vec![
            txt_path.to_string_lossy().into_owned(),
            bin_path.to_string_lossy().into_owned(),
        ];

        // Agent with both image and embedded_context capabilities:
        // PNG -> ImageContent, UTF-8 txt -> EmbeddedResource, binary -> ResourceLink + fallback path.
        let capable = PromptCapabilities {
            image: true,
            audio: false,
            embedded_context: true,
        };
        let blocks = build_prompt_blocks(&paths, "inspect", &images, &files, &capable)
            .await
            .expect("capable blocks");
        let encoded: Vec<Value> = blocks.iter().map(|b| serde_json::to_value(b).unwrap()).collect();
        assert_eq!(encoded.len(), 4);
        assert_eq!(encoded[0]["type"], "text");
        assert!(encoded[0]["text"].as_str().unwrap().contains("blob.bin"));
        assert!(!encoded[0]["text"].as_str().unwrap().contains("shot.png"));
        assert!(!encoded[0]["text"].as_str().unwrap().contains("notes.txt"));
        assert_eq!(encoded[1]["type"], "image");
        assert_eq!(encoded[1]["mimeType"], "image/png");
        assert!(encoded[1]["uri"].as_str().unwrap().starts_with("file://"));
        assert_eq!(encoded[2]["type"], "resource");
        assert_eq!(encoded[2]["resource"]["text"], "hello world");
        assert_eq!(encoded[3]["type"], "resource_link");

        // Agent with no multimodal capabilities: everything becomes ResourceLink + fallback suffix.
        let basic = PromptCapabilities::default();
        let blocks = build_prompt_blocks(&paths, "inspect", &images, &files, &basic)
            .await
            .expect("basic blocks");
        let encoded: Vec<Value> = blocks.iter().map(|b| serde_json::to_value(b).unwrap()).collect();
        assert_eq!(encoded.len(), 4);
        assert_eq!(encoded[0]["type"], "text");
        assert!(encoded[0]["text"].as_str().unwrap().contains("shot.png"));
        assert!(encoded[0]["text"].as_str().unwrap().contains("notes.txt"));
        assert_eq!(encoded[1]["type"], "resource_link");
        assert_eq!(encoded[2]["type"], "resource_link");
        assert_eq!(encoded[3]["type"], "resource_link");
    }

    #[tokio::test]
    async fn open_existing_does_not_create_missing_file_and_appends_to_existing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("moved.jsonl");
        let err = Transcript::open_existing(&missing).await.err().expect("missing file must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert!(!missing.exists(), "open_existing must never create a missing transcript file");

        let existing = dir.path().join("active.jsonl");
        std::fs::write(&existing, "{\"type\":\"session\"}\n").expect("seed file");
        let mut transcript = Transcript::open_existing(&existing).await.expect("open existing");
        transcript.append(&[serde_json::json!({"type": "config", "permission": "plan"})]).await;
        let content = std::fs::read_to_string(&existing).expect("read back");
        assert_eq!(content.lines().count(), 2);
        assert!(content.contains("\"permission\":\"plan\""));
    }

    #[tokio::test]
    async fn clear_dangerous_permission_preserves_timestamp_and_mtime_and_leaves_safe_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("danger.jsonl");
        let old_ts = "2025-01-01T00:00:00.000Z";
        let old_mtime = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_735_689_600);
        let mut transcript = Transcript::open(&path).await.expect("open");
        transcript
            .append(&[crate::transcript::Record::Config {
                model: Some("m:old"),
                effort: Some("high"),
                permission: Some("turbo"),
            }
            .stamped_at(Some(old_ts))])
            .await;
        drop(transcript);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open for mtime")
            .set_modified(old_mtime)
            .expect("set mtime");

        Transcript::clear_dangerous_permission(&path).await;

        let choice = crate::transcript::read_cli_choice(&path).await.expect("choice");
        assert_eq!(choice.model.0.as_deref(), Some("m:old"));
        assert_eq!(choice.effort.0.as_deref(), Some("high"));
        assert_eq!(choice.permission.0.as_deref(), None);
        assert_eq!(
            choice.at.0.as_deref(),
            Some(old_ts),
            "clearing record must preserve original config timestamp"
        );
        let mtime_after = std::fs::metadata(&path).expect("meta").modified().expect("mtime");
        assert_eq!(mtime_after, old_mtime, "clearing record must preserve transcript mtime");

        // A config record without a timestamp must remain without a timestamp.
        let untimed = dir.path().join("untimed.jsonl");
        let mut t2 = Transcript::open(&untimed).await.expect("open untimed");
        t2.append(&[crate::transcript::Record::Config {
            model: Some("m:old"),
            effort: None,
            permission: Some("yolo"),
        }
        .stamped_at(None)])
        .await;
        drop(t2);
        Transcript::clear_dangerous_permission(&untimed).await;
        let untimed_choice = crate::transcript::read_cli_choice(&untimed).await.expect("untimed choice");
        assert_eq!(untimed_choice.permission.0.as_deref(), None);
        assert_eq!(untimed_choice.at.0.as_deref(), None);

        // Safe permission files are left byte-for-byte untouched.
        let safe = dir.path().join("safe.jsonl");
        let mut t3 = Transcript::open(&safe).await.expect("open safe");
        t3.append(&[crate::transcript::Record::Config {
            model: Some("m:old"),
            effort: None,
            permission: Some("plan"),
        }
        .stamped_at(Some(old_ts))])
        .await;
        drop(t3);
        let safe_before = std::fs::read(&safe).expect("read safe");
        Transcript::clear_dangerous_permission(&safe).await;
        assert_eq!(std::fs::read(&safe).expect("read safe after"), safe_before);
    }

    #[tokio::test]
    async fn transcript_recovers_after_partial_write_failure_on_same_handle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("partial.jsonl");
        let mut transcript = Transcript::open(&path).await.expect("open");
        assert!(
            transcript
                .append(&[crate::transcript::Record::User {
                    text: "first ok",
                    images: &[],
                    files: &[],
                }
                .stamped()])
                .await
        );

        // Simulate a failed write on the same handle that left a half-line without `\n`.
        let (reached, release) = crate::testing::intercept_append(&path, "user");
        let failed_rec = [crate::transcript::Record::User {
            text: "fails mid-write",
            images: &[],
            files: &[],
        }
        .stamped()];
        let fail_fut = transcript.append(&failed_rec);
        let path_for_partial = path.clone();
        let (ok, ()) = tokio::join!(fail_fut, async move {
            reached.await.expect("reached");
            use std::io::Write;
            let mut fh = std::fs::OpenOptions::new().append(true).open(&path_for_partial).expect("open");
            fh.write_all(br#"{"type":"user","text":"half-written"#).expect("write half");
            fh.flush().expect("flush");
            release.send(false).expect("release false");
        });
        assert!(!ok, "failed write must return false");

        // Next append on the exact same handle must prepend `\n` so the new record is readable.
        assert!(
            transcript
                .append(&[crate::transcript::Record::User {
                    text: "readable after partial failure",
                    images: &[],
                    files: &[],
                }
                .stamped()])
                .await
        );
        let items = crate::transcript::parse_transcript(&path).await.expect("parse");
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts.contains(&"first ok"), "{texts:?}");
        assert!(
            texts.contains(&"readable after partial failure"),
            "record after partial failure must be readable in transcript: {texts:?}"
        );
    }

    #[tokio::test]
    async fn transcript_recovers_trailing_half_line_on_reopen_and_adds_no_blank_line_after_newline() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Case 1: file already ends in a half-line when reopened.
        let half = dir.path().join("half.jsonl");
        let first = crate::transcript::Record::User {
            text: "before cut",
            images: &[],
            files: &[],
        }
        .stamped();
        std::fs::write(&half, format!("{first}\n{{\"type\":\"user\",\"text\":\"cut")).expect("seed half");
        let mut t_half = Transcript::open_existing(&half).await.expect("open half");
        assert!(
            t_half
                .append(&[crate::transcript::Record::User {
                    text: "after reopen",
                    images: &[],
                    files: &[],
                }
                .stamped()])
                .await
        );
        let items = crate::transcript::parse_transcript(&half).await.expect("parse");
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts.contains(&"before cut"), "{texts:?}");
        assert!(
            texts.contains(&"after reopen"),
            "record after reopened half-line must be readable in transcript: {texts:?}"
        );

        // Case 2: file ends with `\n` -> reopening and appending must not insert a blank line.
        let clean = dir.path().join("clean.jsonl");
        std::fs::write(&clean, format!("{first}\n")).expect("seed clean");
        let mut t_clean = Transcript::open_existing(&clean).await.expect("open clean");
        assert!(
            t_clean
                .append(&[crate::transcript::Record::User {
                    text: "second clean line",
                    images: &[],
                    files: &[],
                }
                .stamped()])
                .await
        );
        let raw = std::fs::read_to_string(&clean).expect("read clean");
        assert!(!raw.contains("\n\n"), "must not insert blank line when file ends in newline: {raw:?}");
        assert_eq!(raw.lines().count(), 2, "expected exactly 2 JSONL lines: {raw:?}");
    }
}

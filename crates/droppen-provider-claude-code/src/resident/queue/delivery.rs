//! Message delivery, turn starts, and steer absorption from the transcript for [`Driver`].

use super::super::*;

/// How far the driver has read the session's transcript for steered messages
/// claude took into the turn in flight. See [`Driver::absorb`].
#[derive(Debug, Default)]
pub(in super::super) struct AbsorbWatch {
    /// Where reading starts, or `None` while no steered message is outstanding.
    pub(in super::super) anchor: Option<AbsorbAnchor>,
    /// Whether a poll is already on its way, so a steer does not start a second.
    pub(in super::super) armed: bool,
    /// Whether something was taken out of the queue since the session's feed
    /// was last poked about it. See [`Driver::on_absorb`].
    pub(in super::super) unannounced: bool,
}

#[derive(Debug)]
pub(in super::super) struct AbsorbAnchor {
    /// The session id the transcript was looked up under. An `init` that moves
    /// the session — a fork — moves the file, and a fork's file opens with a
    /// copy of the history, folds and all: so the anchor is dropped and taken
    /// again at the new file's end rather than read from its start.
    pub(in super::super) session: String,
    /// The transcript, once it exists.
    pub(in super::super) file: Option<PathBuf>,
    /// The byte offset everything before which has been read, or predates the
    /// first steer it is watching for.
    pub(in super::super) offset: u64,
}

/// What a fold read out of the transcript could be: the prompt as it went in,
/// and as the CLI wrote it back.
///
/// Whitespace at the ends and line endings are the only differences allowed:
/// the CLI records the very text it was handed, and anything looser would let a
/// short message — "继续" — match a fold of some other message.
pub(in super::super) fn same_prompt(written: &str, recorded: &str) -> bool {
    let normal = |text: &str| {
        let stripped = droppen_sessions::chat_delivery::strip_image_markers(text.trim());
        let without_suffix = droppen_sessions::util::parse_attachment_suffix(stripped).text;
        without_suffix.trim().replace("\r\n", "\n")
    };
    normal(written) == normal(recorded)
}

/// The whole lines appended to `path` past `offset`, and the offset after them.
///
/// A line still being written is left for the next read, and a file that is
/// now shorter than `offset` — replaced, not appended to — is read from its new
/// end on: whatever it says now cannot be told apart from what was read before.
/// `needle` filters lines before they are parsed, so megabytes of tool output
/// cost a byte scan and not a JSON parse.
pub(in super::super) async fn appended_lines(path: &Path, offset: u64, needle: &[u8]) -> (Vec<Value>, u64) {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return (Vec::new(), offset);
    };
    let Ok(len) = file.metadata().await.map(|meta| meta.len()) else {
        return (Vec::new(), offset);
    };
    if len < offset {
        return (Vec::new(), len);
    }
    if len == offset || file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return (Vec::new(), offset);
    }
    let mut bytes = Vec::with_capacity((len - offset) as usize);
    if (&mut file).take(len - offset).read_to_end(&mut bytes).await.is_err() {
        return (Vec::new(), offset);
    }
    let Some(end) = memchr::memrchr(b'\n', &bytes) else {
        return (Vec::new(), offset);
    };
    let finder = memchr::memmem::Finder::new(needle);
    let lines = bytes[..end]
        .split(|byte| *byte == b'\n')
        .filter(|line| finder.find(line).is_some())
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .collect();
    (lines, offset + end as u64 + 1)
}

impl Driver {
    /// The stdin line for one message: its text plus whatever its attachments
    /// become at this moment, and the delivery to record **after** the line is
    /// written.
    ///
    /// Messages carry upload paths rather than bytes, so the journal stays
    /// small while attachments can be megabytes each. At delivery:
    ///
    /// * **Instant chats** (`chat == true`, `--disallowedTools *`) are strict:
    ///   images become native `image` blocks, PDFs become native `document`
    ///   blocks (sharing the 20 MiB binary budget), and other files are
    ///   inlined as UTF-8 text blocks. Unsupported or oversized files fail
    ///   loudly rather than passing an unreadable path.
    /// * **Coding sessions** (`chat == false`) send valid PNG/JPEG/GIF/WebP
    ///   images as native `image` blocks and valid PDFs as native `document`
    ///   blocks within the size caps, and fall back to appending the path
    ///   suffix on the wire for non-PDF files or oversized/unsupported media
    ///   so the agent can still inspect them via tools. Path escapes and
    ///   hardlinks still fail loudly.
    pub(super) async fn user_line_for(&self, pending: &Pending) -> Result<(String, Option<DeliveryRecord>), String> {
        use droppen_provider::chat_attachments::{
            is_pdf_path, read_chat_image, read_chat_pdf, read_chat_text_file, ChatAttachmentError, MAX_IMAGE_TOTAL_BYTES,
        };
        let paths = &self.runs.host.paths;
        if pending.images.is_empty() && pending.files.is_empty() {
            // A chat message with nothing attached still gets a delivery row:
            // it is what tells the parser that this identical text had no
            // attachments, rather than reaching back to an earlier one.
            let delivery = pending.fingerprint.chat.then(|| DeliveryRecord {
                id: pending.id.clone(),
                text: pending.text.clone(),
                images: Vec::new(),
                files: Vec::new(),
            });
            return Ok((user_line(&pending.text), delivery));
        }

        if pending.fingerprint.chat {
            let mut images = Vec::with_capacity(pending.images.len());
            let mut documents = Vec::new();
            let mut binary_total = 0u64;
            for path in &pending.images {
                let image = read_chat_image(paths, path).await.map_err(|error| error.to_string())?;
                binary_total = binary_total.saturating_add(image.raw_len);
                if binary_total > MAX_IMAGE_TOTAL_BYTES {
                    return Err(ChatAttachmentError::ImagesTooLarge {
                        limit: MAX_IMAGE_TOTAL_BYTES,
                    }
                    .to_string());
                }
                images.push((image.media_type, image.data));
            }
            let mut inlined = String::new();
            let mut text_total = 0u64;
            for path in &pending.files {
                if is_pdf_path(path) {
                    let doc = read_chat_pdf(paths, path).await.map_err(|error| error.to_string())?;
                    binary_total = binary_total.saturating_add(doc.raw_len);
                    if binary_total > MAX_IMAGE_TOTAL_BYTES {
                        return Err(ChatAttachmentError::ImagesTooLarge {
                            limit: MAX_IMAGE_TOTAL_BYTES,
                        }
                        .to_string());
                    }
                    documents.push((doc.media_type, doc.data));
                } else {
                    let content = read_chat_text_file(paths, path, &mut text_total)
                        .await
                        .map_err(|error| error.to_string())?;
                    inlined.push_str(&droppen_sessions::util::chat_file_block(path, &content));
                }
            }
            let text = if inlined.is_empty() {
                pending.text.clone()
            } else {
                format!("{}{inlined}", pending.text)
            };
            let delivery = Some(DeliveryRecord {
                id: pending.id.clone(),
                text: text.clone(),
                images: pending.images.clone(),
                files: pending.files.clone(),
            });
            return Ok((user_line_with_blocks(&text, &images, &documents), delivery));
        }

        // Coding session: prefer native image/document blocks; fall back to
        // path suffix on the wire for non-PDF files or oversized/unsupported
        // media so the agent can still read them with tools.
        let mut images = Vec::new();
        let mut documents = Vec::new();
        let mut native_images = Vec::new();
        let mut native_files = Vec::new();
        let mut fallback_paths = Vec::new();
        let mut binary_total = 0u64;

        for path in &pending.images {
            match read_chat_image(paths, path).await {
                Ok(image) if binary_total.saturating_add(image.raw_len) <= MAX_IMAGE_TOTAL_BYTES => {
                    binary_total = binary_total.saturating_add(image.raw_len);
                    images.push((image.media_type, image.data));
                    native_images.push(path.clone());
                }
                Ok(_) => fallback_paths.push(path.clone()),
                Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                    return Err(error.to_string());
                }
                Err(_) => fallback_paths.push(path.clone()),
            }
        }
        for path in &pending.files {
            if is_pdf_path(path) {
                match read_chat_pdf(paths, path).await {
                    Ok(doc) if binary_total.saturating_add(doc.raw_len) <= MAX_IMAGE_TOTAL_BYTES => {
                        binary_total = binary_total.saturating_add(doc.raw_len);
                        documents.push((doc.media_type, doc.data));
                        native_files.push(path.clone());
                    }
                    Ok(_) => fallback_paths.push(path.clone()),
                    Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                        return Err(error.to_string());
                    }
                    Err(_) => fallback_paths.push(path.clone()),
                }
            } else {
                fallback_paths.push(path.clone());
            }
        }

        let wire_text = if fallback_paths.is_empty() {
            pending.text.clone()
        } else {
            format!("{}{}", pending.text, droppen_provider::attachment_suffix(&fallback_paths))
        };
        let delivery = (!native_images.is_empty() || !native_files.is_empty()).then(|| DeliveryRecord {
            id: pending.id.clone(),
            text: wire_text.clone(),
            images: native_images,
            files: native_files,
        });
        Ok((user_line_with_blocks(&wire_text, &images, &documents), delivery))
    }

    /// Write the row the transcript parser reads for this delivery.
    ///
    /// Called only after the line reached the CLI: a write that failed leaves
    /// no row, and a retry travels under the same queue id and replaces the
    /// row a failed attempt might have written.
    pub(super) fn record_delivery(&self, delivery: &DeliveryRecord) {
        droppen_sessions::chat_delivery::record(
            &self.runs.host.paths,
            Source::Claude,
            &self.id,
            &delivery.id,
            &delivery.text,
            &delivery.images,
            &delivery.files,
        );
    }

    /// Write one message to claude's stdin and open a turn for it.
    pub(in super::super) async fn start_turn(&mut self, pending: Pending) {
        let (message, delivery) = match self.user_line_for(&pending).await {
            Ok(prepared) => prepared,
            Err(why) => {
                self.receipt(&pending, ReceiptStatus::Failed);
                self.fail_message(&why);
                return;
            }
        };
        let turn = Turn {
            run: self.open_turn(),
            at: self.link.at(),
            seq: self.seq,
            ladder: None,
            provisional: false,
            rotation_attempt: pending.rotation_attempt,
            asked_at_ms: Some(rest::now_ms()),
        };
        // Written *before* the prompt, in one rewrite that both takes this
        // message out of the queue and says where its turn began. A crash in the
        // microsecond between this and the write below leaves a mark for a turn
        // that never started, which the next boot reads as in flight and the
        // process' own silence never contradicts — recoverable with Stop. The
        // other order sends the same message twice.
        self.note_progress(Some(turn.at));
        if let Err(error) = self.link.send_line(&message).await {
            // The socket is gone, which means the shim is: the recv loop is
            // about to see the same thing, so the turn is failed here and the
            // driver is left to wind up normally.
            self.receipt(&pending, ReceiptStatus::Failed);
            self.close_turn(&turn, InjectionRunState::Failed, Some(format!("cannot reach claude: {error}")));
            return;
        }
        // Only now, after the line really went in: a write that failed leaves
        // no row, and a retry overwrites the row under the same queue id.
        if let Some(delivery) = &delivery {
            self.record_delivery(delivery);
        }
        self.receipt(&pending, ReceiptStatus::Sent);
        if let Some(target) = parse_slash_model(&pending.text) {
            self.pending_slash_model = Some(PendingSlashModel {
                target,
                awaiting_init: false,
            });
        } else if !self.pending_slash_model.as_ref().is_some_and(|p| p.awaiting_init) {
            self.pending_slash_model = None;
        }
        self.touch();
        self.set_phase(Phase::Working);
        self.turn = Some(turn);
    }

    /// Open a turn for a message claude was already handed.
    ///
    /// The steered half of [`Driver::start_turn`], and the difference is the
    /// whole of it: nothing is written. The prompt went into claude's stdin
    /// when the steer was accepted, possibly minutes ago and certainly during
    /// somebody else's turn; writing it again here would run it twice.
    ///
    /// # Why this turn is only provisional
    ///
    /// Because the CLI has two answers to a message written mid-turn and does
    /// not say which it gave. Against claude 2.1.231, both are real:
    ///
    /// * it **buffers** the line and runs it as the next turn, with a
    ///   `system:init` of its own and its own `result` — the case this driver
    ///   was written for, and the one a probe that writes between turns sees;
    /// * it **injects** the line into the turn already running, at the next
    ///   tool boundary, and the model answers both messages in one reply under
    ///   the *original* turn's `result`. Nothing on stdout marks it: there is
    ///   no `user` echo, no second `result`, nothing. Only the transcript,
    ///   which this driver does not read, records a `queued_command`.
    ///
    /// A turn opened unconditionally for the second case is a turn nothing will
    /// ever end — the session shows `working` for ever and everything behind it
    /// in the queue is held there — which is exactly what happened to a live
    /// session and is why this function no longer simply asserts a turn exists.
    ///
    /// So it opens one and gives it [`ClaudeCodeRuns::steer_settle`] to
    /// prove itself. The journal mark is the one piece of bookkeeping that
    /// waits for that proof: a mark is what the next boot reconstructs a turn
    /// in flight from, and a mark for a turn that was folded into a previous
    /// one would resurrect the ghost across a restart.
    pub(super) fn start_delivered_turn(&mut self, pending: &Pending) {
        let turn = Turn {
            run: self.open_turn(),
            // Where the *turn* starts, not where the prompt was written: from
            // this offset on, everything claude says belongs to this message,
            // which is what a replay after a restart has to reconstruct.
            at: self.link.at(),
            seq: self.seq,
            ladder: None,
            provisional: true,
            rotation_attempt: pending.rotation_attempt,
            asked_at_ms: None,
        };
        tracing::info!(session = %self.id, qid = %pending.id, "a steered message reached the front of the queue");
        // Deliberately `None`: the queue moved and has to be written down, but
        // the turn is not yet one a restart should believe in.
        self.note_progress(None);
        self.set_phase(Phase::Working);
        // Never set `pending_slash_model` for a steered message: Claude may
        // fold steered text into the running turn as plain text rather than
        // executing `/model`, and setting it here would also clobber an active
        // turn's pending `/model`.
        let seq = turn.seq;
        self.turn = Some(turn);
        self.arm_settle(seq, self.runs.steer_settle);
    }

    /// Schedule the moment a provisional turn is judged, without waiting for it.
    ///
    /// The sibling of [`Driver::arm`], and separate from it for the same reason
    /// the two commands are separate: this one must not touch a turn that has
    /// since been replaced, and the only thing that can say so is the sequence
    /// number it carries.
    pub(super) fn arm_settle(&self, turn: u64, after: Duration) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(Cmd::Settle { turn });
        });
    }

    /// Take out of [`Driver::delivered_ahead`] every steered message claude has
    /// already folded into the turn in flight, by reading the transcript for it.
    ///
    /// # Why
    ///
    /// The CLI does not always hold a `user` line written mid-turn until the
    /// turn ends. At the next tool boundary it may fold the line into the turn
    /// that is running instead: the model reads it in its next request and
    /// answers it inside the same turn, and the transcript records it — as a
    /// `queued_command` attachment, where it landed — while stdout says nothing
    /// at all. A driver that only found out at the turn's end kept the message
    /// queued for the whole rest of that turn: the row said "delivered, waiting
    /// to start" beside a Stop hint, and the row, the list badge and the
    /// "1 message queued" line all counted it, while the transcript above them
    /// showed the agent already answering it.
    ///
    /// # How
    ///
    /// The transcript is read from the moment of the steer on — only the bytes
    /// past [`AbsorbAnchor::offset`], only lines that name a queued command, and
    /// only the folds of a person's message (see
    /// [`crate::sessions::transcript::absorbed_prompt`]). A fold whose text is a
    /// steered message's takes the oldest such message out. Its turn will never
    /// open, nothing about it is queued any more, and it is not this driver's to
    /// deliver again: it is in the conversation now rather than in the pipe, so
    /// a process that dies after this must not have [`Driver::requeue_delivered`]
    /// hand it to the replacement a second time.
    ///
    /// A message the CLI *buffers* for a turn of its own leaves no such entry —
    /// its record is an ordinary `user` line, written as that turn starts — so
    /// it stays exactly where it was, for [`Driver::start_delivered_turn`] and
    /// the settle to decide as before. A fold that matches nothing outstanding
    /// is left alone, and a fold this misses (inherited across a restart, say)
    /// is still caught by the settle once the turn ends: this only ever makes
    /// the queue right sooner.
    ///
    /// Returns whether anything was taken.
    pub(super) async fn absorb(&mut self) -> bool {
        if self.delivered_ahead.is_empty() {
            self.absorb.anchor = None;
            return false;
        }
        // History still being replayed may change what is outstanding.
        if self.replaying {
            return false;
        }
        if !self.absorb_anchored() {
            // Nothing this driver steered is in the file yet: the messages were
            // inherited from the last server, or the session moved to a fork.
            // Starting from the end can only miss a fold, and a missed fold is
            // the settle's to find at the turn's end.
            self.anchor_absorb().await;
            return false;
        }
        let anchor = self.absorb.anchor.as_mut().expect("checked just above");
        if anchor.file.is_none() {
            // There was no transcript when the watch began, so all of it is newer.
            anchor.file = crate::sessions::claude::find_claude_session_file(&self.runs.host.paths, &self.id).await;
        }
        let Some(path) = anchor.file.clone() else { return false };
        let (lines, offset) = appended_lines(&path, anchor.offset, b"\"queued_command\"").await;
        anchor.offset = offset;
        let mut taken = Vec::new();
        for text in lines.iter().filter_map(crate::sessions::transcript::absorbed_prompt) {
            if let Some(at) = self.delivered_ahead.iter().position(|pending| same_prompt(&pending.text, &text)) {
                taken.push(self.delivered_ahead.remove(at).expect("the index came from this queue"));
            }
        }
        if self.delivered_ahead.is_empty() {
            self.absorb.anchor = None;
        }
        if taken.is_empty() {
            return false;
        }
        for pending in &taken {
            tracing::info!(session = %self.id, qid = %pending.id, "claude folded a steered message into the turn in flight");
        }
        self.absorb.unannounced = true;
        self.publish();
        // The list's `+1` and queued chips count it too.
        self.runs.host.refresh_list();
        // Out of the journal too, or the next server inherits a steered message
        // that is already in the conversation and opens a turn for it.
        self.note_progress(self.turn.as_ref().filter(|turn| !turn.provisional).map(|turn| turn.at));
        true
    }

    /// Whether the transcript watch is reading this session's current file.
    pub(super) fn absorb_anchored(&self) -> bool {
        self.absorb.anchor.as_ref().is_some_and(|anchor| anchor.session == self.id)
    }

    /// Watch the transcript from where it ends now.
    ///
    /// Called before a steer writes anything, so the fold that message may
    /// become is always past the anchor. The end of the file may be the middle
    /// of a line claude is still writing; that fragment fails to parse and is
    /// stepped over, and it cannot be the fold of a message not yet written.
    pub(super) async fn anchor_absorb(&mut self) {
        let file = crate::sessions::claude::find_claude_session_file(&self.runs.host.paths, &self.id).await;
        let offset = match &file {
            Some(path) => tokio::fs::metadata(path).await.map(|meta| meta.len()).unwrap_or(0),
            None => 0,
        };
        self.absorb.anchor = Some(AbsorbAnchor {
            session: self.id.clone(),
            file,
            offset,
        });
    }

    /// [`Cmd::Absorb`]: look now, and keep looking while anything is outstanding.
    ///
    /// The feed's nudge is the moment to poke it, too: it has just sent the
    /// transcript frame that shows the folded message, so the state frame that
    /// takes the message off the queue follows right behind — not seconds
    /// later, when the screen would show it twice, and not ahead of it, when it
    /// would briefly be in neither place. The driver's own poll can read the
    /// file before the feed has, so it leaves the poke to that nudge, or to the
    /// feed's own tick for a session nobody has open.
    pub(in super::super) async fn on_absorb(&mut self, nudged: bool) {
        if !nudged {
            self.absorb.armed = false;
        }
        self.absorb().await;
        if nudged && std::mem::take(&mut self.absorb.unannounced) {
            self.runs.host.poke_feed(Source::Claude, &self.id);
        }
        self.arm_absorb();
    }

    /// Schedule the next look, unless one is coming or nothing is outstanding.
    pub(in super::super) fn arm_absorb(&mut self) {
        if self.absorb.armed || self.delivered_ahead.is_empty() {
            return;
        }
        self.absorb.armed = true;
        let tx = self.tx.clone();
        let after = self.runs.absorb_poll;
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(Cmd::Absorb { nudged: false });
        });
    }
}

/// Parse a standalone `/model <id>` command sent inside a Claude session.
///
/// Bare `/model` queries, multi-word prompts, and invalid model names return
/// `None`.
pub(in super::super) fn parse_slash_model(text: &str) -> Option<String> {
    droppen_provider::models::parse_slash_model(text).map(str::to_owned)
}

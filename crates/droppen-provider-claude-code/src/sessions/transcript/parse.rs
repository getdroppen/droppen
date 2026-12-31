//! Resumable line-by-line state machine ([`ClaudeParse`]) and queued-command
//! classification for Claude JSONL transcripts.

use std::any::Any;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use droppen_http::openapi_ext::Nullable;
use droppen_sessions::chat_delivery::{ChatDeliveries, DeliveredAttachments};
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::mentions::Mentions;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::tool_display::{extract_questions, shorten_tool_name};
use droppen_sessions::util::{make_item, make_tool_item, try_parse, ItemKind, PatchHunk, Role, TranscriptItem};
use droppen_sessions::{chats_cwd, Source};
use futures_util::future::BoxFuture;
use serde_json::Value;

use super::super::claude::tool_display::{display_claude_tool_result, display_claude_tool_use};
use super::items::{
    apply_delivery, attach_command_output, attach_compact_summary, block_text, clamped_timestamp, claude_user_item, compact_boundary_item,
    content_blocks, local_command_output, model_fallback_item, peer_message_item, result_images, structured_patch, Json, UserLine,
};
use super::subagents::agent_metas_for;

/// The text of a message that was sitting in the CLI's input queue.
///
/// `prompt` is either a bare string or the block list of a user message, and a
/// block list may carry inline base64 images beside the text. Only the text
/// blocks are joined: the images are megabytes of data URI that no transcript
/// row could show, and the CLI already writes an `[Image #N]` marker into the
/// text block for each one, so nothing the reader can see is lost.
fn queued_prompt_text(attachment: &Json) -> Option<String> {
    match attachment.get("prompt")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => Some(
            blocks
                .iter()
                .filter_map(Value::as_object)
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .map(block_text)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

/// Whether a `queued_command` prompt block list carried native `image` or
/// `document` blocks.
fn queued_prompt_has_media(attachment: &Json) -> bool {
    attachment.get("prompt").and_then(Value::as_array).is_some_and(|blocks| {
        blocks
            .iter()
            .filter_map(Value::as_object)
            .any(|block| matches!(block.get("type").and_then(Value::as_str), Some("image" | "document")))
    })
}

/// The message a `queued_command` attachment carries, when it is somebody's.
///
/// The CLI's input queue holds the user's steers, slash commands, its own task
/// notifications, and other agents' hand-backs. The notifications are the one
/// thing that must stay invisible; everything else is a message.
struct QueuedMessage {
    /// The message text, with the inline base64 images dropped (the CLI's
    /// `[Image #N]` markers remain).
    text: String,
    /// Whether the prompt carried native `image` or `document` content blocks.
    has_media: bool,
    /// The `from` of a peer origin, when another agent wrote it. `Some(None)`
    /// is a peer that did not name itself; `None` is the user.
    peer_from: Option<Option<String>>,
}

impl QueuedMessage {
    /// Read the message `entry` carries, when it is a `queued_command` that is
    /// somebody's rather than the CLI's own bookkeeping.
    fn from_entry(entry: &Json) -> Option<Self> {
        let attachment = entry.get("attachment").and_then(Value::as_object)?;
        if attachment.get("type").and_then(Value::as_str) != Some("queued_command")
            || attachment.get("commandMode").and_then(Value::as_str) == Some("task-notification")
        {
            return None;
        }
        let text = queued_prompt_text(attachment)?;
        let has_media = queued_prompt_has_media(attachment);
        let peer_from = attachment
            .get("origin")
            .and_then(Value::as_object)
            .filter(|origin| origin.get("kind").and_then(Value::as_str) == Some("peer"))
            .map(|origin| origin.get("from").and_then(Value::as_str).map(str::to_owned));
        Some(Self { text, has_media, peer_from })
    }

    /// Whether another agent wrote this rather than the user: its origin says
    /// so, or it is wrapped in the `<agent-message` envelope.
    fn from_peer(&self) -> bool {
        self.peer_from.is_some() || self.text.trim_start().starts_with("<agent-message")
    }
}

/// A message that reached the CLI while a turn was already in flight.
///
/// The CLI absorbs such a message into the running turn as a steer, and never
/// writes a `user` entry for it: the queue records `enqueue` then `remove`, and
/// this `attachment` is the only place the text survives. Skipping it — which
/// is what the blanket "attachments are chatter" rule did — deleted the message
/// from the rendered transcript while the turn's answer still reflected it, so
/// the user watched their own words vanish. It renders where it sits, which is
/// mid-turn, because mid-turn is where it landed.
///
/// A message that instead *waited* for the turn to finish is `dequeue`d and
/// arrives as a real `user` entry, and no attachment is written for it — so
/// materializing every queued command cannot double-render one. The CLI feeds
/// its own task-notifications through the same queue and does write attachments
/// for them; those carry `commandMode: "task-notification"` and are the one
/// thing here that must stay invisible.
fn queued_command_line(entry: &Json, parse: &mut ClaudeParse, paths: &droppen_instance::paths::Paths, timestamp: Option<&str>) -> Option<UserLine> {
    let queued = QueuedMessage::from_entry(entry)?;
    // Another agent's report rides the same queue with the same mode; its
    // `origin` is what says it is not the user. See `peer_message_item`.
    if queued.from_peer() {
        let from = queued.peer_from.flatten();
        return Some(UserLine::Item(Box::new(peer_message_item(&queued.text, from.as_deref(), timestamp))));
    }
    // The queue also carries slash commands and, defensively, notification text
    // under some other mode; `claude_user_item` already classifies all of those.
    let delivery = if parse.is_chat || queued.has_media {
        parse
            .ensure_deliveries(paths)
            .and_then(|deliveries| deliveries.lookup(&queued.text, timestamp))
    } else {
        None
    };
    claude_user_item(&queued.text, timestamp, delivery.as_ref())
}

/// The words of a person's message the CLI folded into a running turn, when
/// `entry` is the record of one.
///
/// The same `queued_command` attachment [`queued_command_line`] renders as the
/// user speaking mid-turn, minus everything else that rides the CLI's input
/// queue without being somebody's message: its own task notifications, another
/// agent's hand-back, and meta prompts. A sidechain entry is a subagent's, not
/// the session's.
///
/// What the resident driver reads to learn that a steered message has been
/// *taken in* rather than left waiting for a turn of its own: claude writes
/// nothing on stdout when it folds one, and this entry is the only record of
/// it — see `droppen_provider_claude_code::resident::Driver::absorb`.
pub(crate) fn absorbed_prompt(entry: &Value) -> Option<String> {
    let entry = entry.as_object()?;
    if entry.get("type").and_then(Value::as_str) != Some("attachment")
        || entry.get("isSidechain") == Some(&Value::Bool(true))
        || entry
            .get("attachment")
            .and_then(Value::as_object)
            .and_then(|attachment| attachment.get("isMeta"))
            == Some(&Value::Bool(true))
    {
        return None;
    }
    let queued = QueuedMessage::from_entry(entry)?;
    (!queued.from_peer()).then_some(queued.text)
}

/// A parse of a Claude transcript under way: what reading one entry needs to
/// know of the entries before it. A parse that goes on from this one takes it
/// over whole ([`Resumed::state`]).
pub(super) struct ClaudeParse {
    /// Whether entries marked `isSidechain` are kept (they are the subagent's
    /// own transcript, browsed separately).
    sidechain: bool,
    /// The session's id, which a chat's delivery records are filed under.
    session_id: String,
    /// tool_use id -> the tool's short name, which its result is labelled with.
    tool_names: HashMap<String, String>,
    /// tool_use id -> index of its item, so subagent metas can tag their spawning Task call.
    tool_items: HashMap<String, usize>,
    /// The same, for the result that answers it: a subagent's verdict is a
    /// `tool_result` like any other and would otherwise fold into a step group.
    result_items: HashMap<String, usize>,
    /// Question items stay interactive until their tool_result arrives.
    pending_questions: HashMap<String, usize>,
    /// tool_use id -> the file it named, so a result that came back as an image
    /// can offer that file as a thumbnail. See `result_images`.
    tool_paths: HashMap<String, String>,
    /// Session cwd resolves relative file mentions in assistant output.
    cwd: Option<String>,
    /// Whether this transcript belongs to an instant chat (cwd == chats_cwd).
    is_chat: bool,
    /// Native attachment links are read lazily from the delivery rows the
    /// driver wrote: eagerly for chats, and on demand when a coding session's
    /// user entry contains inline `image` or `document` blocks. An ordinary
    /// text-only coding session never constructs this, doing no database work.
    deliveries: Option<ChatDeliveries>,
    deliveries_ready: bool,
    /// The delivery rows as they stood before the first was looked up
    /// ([`ChatDeliveries::rows`]): a parse can go on from this one only while
    /// they still stand so ([`ClaudeParse::current`]).
    deliveries_rows: Option<(i64, i64)>,
    /// The items the subagents' metas tagged last time, and with which agent.
    tagged: HashMap<usize, String>,
    /// The mentioned-file chips.
    mentions: Mentions,
    /// How many items the parse made: a parse goes on from those items alone.
    made: usize,
}

/// Per-line context (`paths` and the entry's `timestamp`) shared across entry
/// handlers.
struct LineContext<'a> {
    paths: &'a droppen_instance::paths::Paths,
    timestamp: Option<&'a str>,
}

/// Attribution carried by an `assistant` entry: whether the CLI wrote it in
/// the model's voice (`<synthetic>`) and, otherwise, the non-blank model name.
struct AssistantAuthor<'a> {
    synthetic: bool,
    model: Option<&'a str>,
}

impl<'a> AssistantAuthor<'a> {
    /// Extract attribution from an `assistant` entry's `message.model` field.
    fn from_entry(entry: &'a Json) -> Self {
        // `<synthetic>` is the CLI writing in the model's voice: a rate-limit
        // wall, a "Not logged in", an API error. Marked rather than dropped,
        // because a reader who cannot tell those from the model's own words
        // reads a session limit as the agent giving up.
        let named = entry
            .get("message")
            .and_then(Value::as_object)
            .and_then(|message| message.get("model"))
            .and_then(Value::as_str);
        let synthetic = named == Some("<synthetic>");
        // Which model actually answered, per entry rather than per session:
        // a rate limit or a fallback moves the conversation to another model
        // mid-way and only the entries themselves say where it went. Nothing
        // to attribute on a `<synthetic>` line, since no model wrote it.
        let model = named.filter(|_| !synthetic).filter(|model| !model.trim().is_empty());
        Self { synthetic, model }
    }

    /// Stamp `synthetic` and `model` onto an assistant-authored item.
    ///
    /// `fallback` blocks bypass this method because they render as system lines
    /// rather than model or synthetic assistant output.
    fn mark(&self, mut item: TranscriptItem) -> TranscriptItem {
        if self.synthetic {
            item.synthetic = Some(true);
        }
        // Only the agent's own items: a `tool_result` is the user turn
        // that carries it, and a system line is remote-hand's own voice.
        if item.role == Role::Assistant {
            item.model = self.model.map(str::to_owned);
        }
        item
    }
}

impl ClaudeParse {
    /// Nothing read yet.
    pub(super) fn new(file_path: &Path, sidechain: bool) -> Self {
        Self {
            sidechain,
            session_id: file_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default(),
            tool_names: HashMap::new(),
            tool_items: HashMap::new(),
            result_items: HashMap::new(),
            pending_questions: HashMap::new(),
            tool_paths: HashMap::new(),
            cwd: None,
            is_chat: false,
            deliveries: None,
            deliveries_ready: false,
            deliveries_rows: None,
            tagged: HashMap::new(),
            mentions: Mentions::new(),
            made: 0,
        }
    }

    /// Lazily open the delivery store for this session (never for sidechain
    /// subagents), snapshotting `deliveries_rows` before the first lookup.
    fn ensure_deliveries(&mut self, paths: &droppen_instance::paths::Paths) -> Option<&mut ChatDeliveries> {
        if self.sidechain {
            return None;
        }
        if self.deliveries.is_none() {
            let deliveries = ChatDeliveries::new(paths, Source::Claude, &self.session_id);
            self.deliveries_rows = deliveries.rows();
            self.deliveries = Some(deliveries);
        }
        self.deliveries.as_mut()
    }

    /// Whether a parse can go on from this one: the session's delivery rows
    /// are as they were before this parse looked any up. A row recorded since
    /// may belong to an entry already read without it (the driver records a
    /// delivery after it sends the message), and one pruned since is gone
    /// from a parse from the start; either way the session is read whole.
    fn current(&self) -> bool {
        self.deliveries
            .as_ref()
            .is_none_or(|deliveries| deliveries.rows() == self.deliveries_rows)
    }

    /// Read one line of the transcript into `items`.
    fn line(&mut self, paths: &droppen_instance::paths::Paths, line: &str, items: &mut ItemLog) {
        if line.trim().is_empty() {
            return;
        }
        let Some(entry) = try_parse(line) else { return };
        if entry.get("isSidechain") == Some(&Value::Bool(true)) && !self.sidechain {
            return;
        }
        self.latch_cwd(paths, &entry);
        let ctx = LineContext {
            paths,
            timestamp: entry.get("timestamp").and_then(Value::as_str),
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("system") => Self::handle_system_entry(&entry, ctx.timestamp, items),
            Some("assistant") => self.handle_assistant_entry(&entry, ctx.timestamp, items),
            Some("user") if entry.get("isMeta") != Some(&Value::Bool(true)) => self.handle_user_entry(&ctx, &entry, items),
            Some("attachment") => self.handle_attachment_entry(&ctx, &entry, items),
            _ => {}
        }
    }

    /// Record the session's first `cwd` and, once known on a non-sidechain
    /// transcript, open the chat delivery store when `cwd` is the chats directory.
    fn latch_cwd(&mut self, paths: &droppen_instance::paths::Paths, entry: &Json) {
        if self.cwd.is_none() {
            self.cwd = entry.get("cwd").and_then(Value::as_str).map(str::to_owned);
        }
        if self.deliveries_ready {
            return;
        }
        let Some(cwd) = self.cwd.as_deref() else { return };
        self.deliveries_ready = true;
        if !self.sidechain && Path::new(cwd) == chats_cwd(paths) {
            self.is_chat = true;
            let _ = self.ensure_deliveries(paths);
        }
    }

    /// Handle the two visible `system` subtypes (`compact_boundary` and
    /// `local_command`); other subtypes carry CLI routing chatter and emit nothing.
    fn handle_system_entry(entry: &Json, timestamp: Option<&str>, items: &mut ItemLog) {
        // The two `system` subtypes with anything to show; the rest is
        // routing chatter the CLI keeps for itself.
        match entry.get("subtype").and_then(Value::as_str) {
            Some("compact_boundary") => {
                let at = clamped_timestamp(items, timestamp);
                items.push(compact_boundary_item(entry, at.as_deref()));
            }
            Some("local_command") => {
                // A local command's own answer, or the reason it did not work
                // (a `/compact` over the image limit says so only here).
                let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
                if let Some((body, failed)) = local_command_output(content) {
                    let at = clamped_timestamp(items, timestamp);
                    if let Some(item) = attach_command_output(items, &body, failed, at.as_deref()) {
                        items.push(item);
                    }
                }
            }
            _ => {}
        }
    }

    /// Render an `assistant` entry's content blocks, stamping attribution onto
    /// assistant items while leaving `fallback` blocks as unmarked system lines.
    fn handle_assistant_entry(&mut self, entry: &Json, timestamp: Option<&str>, items: &mut ItemLog) {
        let author = AssistantAuthor::from_entry(entry);
        for block in content_blocks(entry.get("message")) {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block_text(&block);
                    if !text.trim().is_empty() {
                        items.push(author.mark(make_item(Role::Assistant, ItemKind::Text, &text, timestamp)));
                    }
                }
                Some("thinking") => {
                    if let Some(thinking) = block.get("thinking").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        items.push(author.mark(make_item(Role::Assistant, ItemKind::Thinking, thinking, timestamp)));
                    }
                }
                // The CLI silently moved the turn to another model. Its own
                // block type, with no text in it, so the block whitelist used
                // to drop it — and a hundred answers came back from a
                // different model than the one that was asked, with nothing
                // anywhere saying so.
                Some("fallback") => items.push(model_fallback_item(&block, timestamp)),
                Some("tool_use") => self.handle_tool_use(&block, &author, timestamp, items),
                _ => {}
            }
        }
    }

    /// Record tool-call lookup state (`tool_names`, `tool_paths`, `tool_items`,
    /// and `pending_questions` for `AskUserQuestion`) at the pre-push index and
    /// append the formatted `tool_use` item.
    fn handle_tool_use(&mut self, block: &Json, author: &AssistantAuthor<'_>, timestamp: Option<&str>, items: &mut ItemLog) {
        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
        let id = block.get("id").and_then(Value::as_str).map(str::to_owned);
        let input = block.get("input").and_then(Value::as_object).cloned().unwrap_or_default();
        if let Some(id) = &id {
            self.tool_names.insert(id.clone(), shorten_tool_name(name));
            if let Some(named) = ["file_path", "path"]
                .iter()
                .find_map(|key| input.get(*key).and_then(Value::as_str))
                .filter(|path| !path.trim().is_empty())
            {
                self.tool_paths.insert(id.clone(), named.to_string());
            }
        }
        let display = display_claude_tool_use(name, &input);
        let mut item = make_tool_item(Role::Assistant, ItemKind::ToolUse, display, timestamp);
        // Launched in the background: keep it visible instead of folding it
        // into a step group, since its result lands much later.
        if input.get("run_in_background") == Some(&Value::Bool(true)) {
            item.background = Some(true);
        }
        if name == "AskUserQuestion" {
            item.question = Nullable(extract_questions(&input));
            if let Some(id) = &id {
                self.pending_questions.insert(id.clone(), items.len());
            }
        }
        if let Some(id) = &id {
            self.tool_items.insert(id.clone(), items.len());
        }
        item.tool_use_id = id;
        items.push(author.mark(item));
    }

    /// Render a non-meta `user` entry: short-circuit compact summaries before
    /// looking up deliveries, emit text and `tool_result` blocks in order, and
    /// append an empty-text item when an attached delivery goes unused.
    fn handle_user_entry(&mut self, ctx: &LineContext<'_>, entry: &Json, items: &mut ItemLog) {
        // Written as a user turn, but nobody typed it: it is the compact's
        // own output, and belongs to the boundary entry just before it.
        if entry.get("isCompactSummary") == Some(&Value::Bool(true)) {
            let summary = content_blocks(entry.get("message")).iter().map(block_text).collect::<Vec<_>>().join("\n");
            if !summary.trim().is_empty() {
                if let Some(item) = attach_compact_summary(items, &summary, ctx.timestamp) {
                    items.push(item);
                }
            }
            return;
        }
        let blocks = content_blocks(entry.get("message"));
        let mut pending_delivery = self.lookup_user_delivery(ctx, &blocks);
        let results = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .count();
        // Entry-level, so it can only be attributed when there is one result.
        let patch = (results == 1).then(|| structured_patch(entry)).flatten();
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let line = claude_user_item(&block_text(&block), ctx.timestamp, pending_delivery.as_ref());
                    if Self::push_user_line(items, line, ctx.timestamp) {
                        pending_delivery = None;
                    }
                }
                Some("tool_result") => self.handle_tool_result(ctx, &block, patch.as_deref(), items),
                _ => {}
            }
        }
        // Attachment-only user turns (e.g., an image or PDF sent with no
        // text block at all) still emit a user item carrying thumbnails/chips.
        if let Some(delivery) = pending_delivery {
            if !delivery.images.is_empty() || !delivery.files.is_empty() {
                let mut item = make_item(Role::User, ItemKind::Text, "", ctx.timestamp);
                apply_delivery(&mut item, &delivery);
                items.push(item);
            }
        }
    }

    /// Look up the delivery record matching a `user` entry's joined text blocks.
    ///
    /// Chats always consult the store; coding sessions only open it when the
    /// entry carries native `image` or `document` blocks.
    fn lookup_user_delivery(&mut self, ctx: &LineContext<'_>, blocks: &[Json]) -> Option<DeliveredAttachments> {
        // Attachment links come from the delivery record the driver wrote,
        // keyed by this exact text. Chats always check (for inlined text
        // files too); coding sessions only check when the entry actually
        // carries native `image` or `document` content blocks.
        let has_media_blocks = blocks
            .iter()
            .any(|block| matches!(block.get("type").and_then(Value::as_str), Some("image" | "document")));
        if !self.is_chat && !has_media_blocks {
            return None;
        }
        let joined = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .map(block_text)
            .collect::<Vec<_>>()
            .join("\n");
        self.ensure_deliveries(ctx.paths)
            .and_then(|deliveries| deliveries.lookup(&joined, ctx.timestamp))
    }

    /// Resolve a `tool_result` block against earlier `tool_use` state, clearing
    /// any answered `AskUserQuestion`, inheriting the tool name and image path,
    /// indexing the result at its pre-push position, and appending the item.
    fn handle_tool_result(&mut self, ctx: &LineContext<'_>, block: &Json, patch: Option<&[PatchHunk]>, items: &mut ItemLog) {
        let tool_use_id = block.get("tool_use_id").and_then(Value::as_str).map(str::to_owned);
        let name = tool_use_id.as_ref().and_then(|id| self.tool_names.get(id)).cloned();
        if let Some(index) = tool_use_id.as_deref().and_then(|id| self.pending_questions.remove(id)) {
            if let Some(asked) = items.get_mut(index) {
                asked.question = Nullable(None); // answered: back to plain display
            }
        }
        let is_error = block.get("is_error") == Some(&Value::Bool(true));
        let mut display = display_claude_tool_result(block.get("content"), is_error);
        display.tool_name = name;
        let mut item = make_tool_item(Role::User, ItemKind::ToolResult, display, ctx.timestamp);
        item.images = result_images(
            block.get("content"),
            tool_use_id.as_deref(),
            &self.tool_paths,
            &ctx.paths.home,
            self.cwd.as_deref(),
        );
        if let Some(id) = &tool_use_id {
            self.result_items.insert(id.clone(), items.len());
        }
        item.result_of = tool_use_id;
        item.structured_patch = patch.map(ToOwned::to_owned);
        items.push(item);
    }

    /// Render a `queued_command` attachment absorbed into a running turn; all
    /// other attachments are CLI chatter and emit nothing.
    fn handle_attachment_entry(&mut self, ctx: &LineContext<'_>, entry: &Json, items: &mut ItemLog) {
        // Almost every attachment is a reminder the CLI wrote to itself, but
        // one shape — a queued command absorbed into a running turn — is the
        // only record of something the user said. See `queued_command_line`.
        let line = queued_command_line(entry, self, ctx.paths, ctx.timestamp);
        Self::push_user_line(items, line, ctx.timestamp);
    }

    /// Append a classified [`UserLine`] to `items`, folding command stdout onto
    /// a preceding command when present. Returns `true` only when a `Role::User`
    /// item was emitted.
    fn push_user_line(items: &mut ItemLog, line: Option<UserLine>, timestamp: Option<&str>) -> bool {
        match line {
            Some(UserLine::Item(item)) => {
                let is_user = item.role == Role::User;
                items.push(*item);
                is_user
            }
            Some(UserLine::CommandOutput(body)) => {
                if let Some(item) = attach_command_output(items, &body, false, timestamp) {
                    items.push(item);
                }
                false
            }
            None => false,
        }
    }

    /// What a parse adds once the lines are read, from more than the
    /// transcript: the subagents' tags and the mentioned-file chips. Done
    /// again whenever a parse goes on, since either can change with no line
    /// written, and left as a parse from the start would leave them.
    async fn finish(&mut self, paths: &droppen_instance::paths::Paths, file_path: &Path, items: &mut ItemLog) {
        // Tag Task tool_use items with the subagent they spawned, so the UI can
        // offer the drill-down. Metas land on disk right when the agent starts.
        //
        // The *result* is tagged too. It is the child's verdict — the one line that
        // says how the whole delegated job went — and untagged it is an anonymous
        // `tool_result` that a renderer folds into the step group of whatever ran
        // next, so the end of a subagent had no marker anywhere while its launch had
        // one. Same id on both ends, which is also what pairs them.
        //
        // A subagent's own transcript gets the same treatment, against the children
        // that name *it* as their parent. Those metas sit in the same directory as
        // the agent's own file and their `toolUseId` points into this transcript
        // rather than the session's, which is why looking for them in the main file
        // finds nothing: without this, a grandchild — 116 of them in one recorded
        // session — has no entry point anywhere in the UI.
        let mut tags: HashMap<usize, String> = HashMap::new();
        for meta in agent_metas_for(file_path, self.sidechain).await {
            let Some(tool_use_id) = meta.tool_use_id else { continue };
            for index in [self.tool_items.get(&tool_use_id), self.result_items.get(&tool_use_id)]
                .into_iter()
                .flatten()
            {
                tags.insert(*index, meta.agent_id.clone());
            }
        }
        // Nothing else writes a tag, so the items tagged are exactly these:
        // one whose meta went, or names another agent now, is put right, and
        // only an item whose tag moves counts as changed.
        for (index, agent) in &tags {
            if items.get(*index).is_some_and(|item| item.agent.as_deref() != Some(agent.as_str())) {
                if let Some(item) = items.get_mut(*index) {
                    item.agent = Some(agent.clone());
                }
            }
        }
        for index in self.tagged.keys().filter(|index| !tags.contains_key(*index)) {
            if items.get(*index).is_some_and(|item| item.agent.is_some()) {
                if let Some(item) = items.get_mut(*index) {
                    item.agent = None;
                }
            }
        }
        self.tagged = tags;

        // Claude Code has no file markup of its own: every file it names is
        // found in its prose.
        self.mentions
            .annotate(&paths.home, items, self.cwd.as_deref(), droppen_sessions::mentions::no_citations)
            .await;
    }
}

/// The main chain's parse, which the loader goes on from.
impl Resumable for super::super::claude::ClaudeCodeSessions {
    fn read<'a>(
        &'a self,
        paths: &'a droppen_instance::paths::Paths,
        file_path: &'a Path,
        lines: ResumableLines,
    ) -> BoxFuture<'a, std::io::Result<Resumed>> {
        Box::pin(run(paths, file_path, lines, ClaudeParse::new(file_path, false), ItemLog::new()))
    }

    // Not when the items are not the ones the parse made, nor when a chat's
    // delivery rows moved since it looked them up ([`ClaudeParse::current`]).
    fn resume<'a>(
        &'a self,
        paths: &'a droppen_instance::paths::Paths,
        file_path: &'a Path,
        lines: ResumableLines,
        items: Vec<Arc<TranscriptItem>>,
        state: Box<dyn Any + Send>,
    ) -> BoxFuture<'a, std::io::Result<Option<Resumed>>> {
        Box::pin(async move {
            let Ok(parse) = state.downcast::<ClaudeParse>() else {
                return Ok(None);
            };
            if items.len() != parse.made || !parse.current() {
                return Ok(None);
            }
            run(paths, file_path, lines, *parse, ItemLog::resume(items)).await.map(Some)
        })
    }

    // The subagents' metas, which tag the items, and a chat's delivery rows,
    // which give its messages their attachments.
    fn inputs<'a>(&'a self, paths: &'a droppen_instance::paths::Paths, file_path: &'a Path) -> BoxFuture<'a, u64> {
        Box::pin(async move {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            // Sorted: the metas come in the order a directory lists them.
            let mut metas: Vec<(String, Option<String>)> = agent_metas_for(file_path, false)
                .await
                .into_iter()
                .map(|meta| (meta.agent_id, meta.tool_use_id))
                .collect();
            metas.sort();
            metas.hash(&mut hasher);
            let session = file_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
            ChatDeliveries::new(paths, Source::Claude, &session).rows().hash(&mut hasher);
            hasher.finish()
        })
    }
}

/// Read `lines` into `items` with `parse`, and finish.
pub(super) async fn run(
    paths: &droppen_instance::paths::Paths,
    file_path: &Path,
    mut lines: ResumableLines,
    mut parse: ClaudeParse,
    mut items: ItemLog,
) -> std::io::Result<Resumed> {
    while let Some(line) = lines.next_line().await? {
        parse.line(paths, &line, &mut items);
    }
    parse.finish(paths, file_path, &mut items).await;
    parse.made = items.len();
    let point = lines.point();
    let (items, changed_from) = items.into_parts();
    Ok(Resumed {
        items,
        changed_from,
        point,
        state: Box::new(parse),
    })
}

#[cfg(test)]
mod tests;

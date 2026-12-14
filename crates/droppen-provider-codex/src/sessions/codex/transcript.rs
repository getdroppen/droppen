//! Codex rollout transcript parsing, resumable streaming state, CLI choice
//! inspection, context usage reading, and structured file citations.

use std::path::Path;
use std::sync::LazyLock;

use droppen_base::time::mtime_ms;
use droppen_instance::paths::Paths;
use droppen_sessions::compressed;
use droppen_sessions::context::ContextUsage;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::mentions::{FileCitation, Mentions};
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::util::{make_item, read_tail_lines, try_parse, FileCache, ItemKind, Role, TranscriptItem};
use droppen_sessions::{CliChoice, Source};
use futures_util::future::BoxFuture;
use serde_json::Value;

use super::super::codex_tools::{CodexTools, Context};
use super::{id_from_file_name, is_wrapper_text, CodexSessions, CACHE_MAX};

/// The model/effort/permission a Codex session last ran with: its newest
/// `turn_context`, however far back ([`CliChoice::read_back`]). Codex writes
/// one only as a turn starts, and a turn's output can run to many MB.
///
/// Port of `codexChoice` in the former TypeScript server's `session-choice.ts`.
pub async fn read_codex_cli_choice(file_path: &Path) -> Option<CliChoice> {
    CliChoice::read_back(
        file_path,
        &["\"turn_context\""],
        |entry| {
            let payload = turn_payload(entry)?;
            let model = payload.get("model").and_then(Value::as_str).map(str::to_owned);
            let effort = payload.get("effort").and_then(Value::as_str).map(str::to_owned);
            (model.is_some() || effort.is_some()).then_some((model, effort))
        },
        |entry| {
            let payload = turn_payload(entry)?;
            Some(permission_of_turn(payload))
        },
    )
    .await
}

/// A `turn_context`'s payload, which is where one codex turn says how it ran.
fn turn_payload(entry: &serde_json::Map<String, Value>) -> Option<&serde_json::Map<String, Value>> {
    if entry.get("type").and_then(Value::as_str) != Some("turn_context") {
        return None;
    }
    entry.get("payload").and_then(Value::as_object)
}

/// Whether `approval_policy` in a Codex `turn_context` is Droppen's granular
/// MCP-only policy (`mcp_elicitations = true` and every other approval flag
/// `false`).
fn is_droppen_granular_approval(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.len() != 1 {
        return false;
    }
    let Some(granular) = obj.get("granular").and_then(Value::as_object) else {
        return false;
    };
    let is_false_or_absent = |key: &str| granular.get(key).is_none_or(|v| v.as_bool() == Some(false));
    granular.get("mcp_elicitations").and_then(Value::as_bool) == Some(true)
        && granular.get("sandbox_approval").and_then(Value::as_bool) == Some(false)
        && granular.get("rules").and_then(Value::as_bool) == Some(false)
        && is_false_or_absent("skill_approval")
        && is_false_or_absent("request_permissions")
}

/// The droppen permission mode a `turn_context` describes, if it describes one.
///
/// Codex records the effective policy per turn: `sandbox_policy` is the file
/// and network envelope, and droppen's modes use either `approval_policy: "never"`
/// (full-access, bypass-all, legacy runs, and older Codex CLIs) or Droppen's
/// MCP-only `granular` policy (read-only and workspace-write). A turn that says
/// anything else (such as `on-request`, `untrusted`, or `granular` with
/// non-MCP approvals enabled or on `danger-full-access`) is not a run this
/// server can claim a mode for, and the caller settles on "unrecorded" rather
/// than reaching for an older turn.
///
/// `bypass-all` and `full-access` are the same envelope on the wire
/// (`danger-full-access`, approvals never), so a `bypass-all` run reads back as
/// `full-access`. Neither is broader than the other — both drop the sandbox and
/// every prompt — so the next message runs exactly as the last one did.
fn permission_of_turn(payload: &serde_json::Map<String, Value>) -> Option<String> {
    let approval = payload.get("approval_policy")?;
    let is_never = approval.as_str() == Some("never");
    let is_mcp_granular = is_droppen_granular_approval(approval);
    if !is_never && !is_mcp_granular {
        return None;
    }
    let sandbox = payload.get("sandbox_policy")?;
    let kind = sandbox.get("type").and_then(Value::as_str).or_else(|| sandbox.as_str())?;
    Some(
        match kind {
            "workspace-write" => "auto",
            "read-only" => "read-only",
            "danger-full-access" if is_never => "full-access",
            _ => return None,
        }
        .to_string(),
    )
}

/// Codex JSONL -> normalized transcript items.
///
/// Read as a stream rather than into memory: a long session's rollout runs to
/// hundreds of megabytes, and every line is independent — except for tool
/// calls, which [`CodexTools`] pairs with their outputs and, in code mode, with
/// the `item_completed` events that say what a cell actually ran.
pub async fn parse_codex_transcript(paths: &Paths, file_path: &Path) -> std::io::Result<Vec<TranscriptItem>> {
    let parsed = read_codex_transcript(paths, file_path).await?;
    Ok(parsed.items.into_iter().map(std::sync::Arc::unwrap_or_clone).collect())
}

/// [`parse_codex_transcript`], as shared items, with what a later parse goes
/// on from ([`Resumable::resume`]).
pub async fn read_codex_transcript(paths: &Paths, file_path: &Path) -> std::io::Result<Resumed> {
    let lines = ResumableLines::open(file_path).await?;
    run(paths, lines, CodexParse::new(file_path), ItemLog::new()).await
}

/// Extract a session id from a Codex rollout path (filename UUID or stem).
fn session_id_from_path(file_path: &Path) -> String {
    file_path
        .file_name()
        .and_then(|name| id_from_file_name(&name.to_string_lossy()))
        .or_else(|| file_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// A parse of a Codex rollout under way: what reading one line needs to know
/// of the lines before it. A parse that goes on from this one takes it over
/// whole ([`Resumed::state`]).
#[derive(Default)]
struct CodexParse {
    /// The session's id, used to look up `chat_deliveries` rows.
    session_id: String,
    /// The calls waiting for their outputs, and the cell open.
    tools: CodexTools,
    /// The session's directory, from its `session_meta`.
    cwd: Option<String>,
    /// Whether this rollout belongs to an instant chat (`cwd == chats_cwd`).
    is_chat: bool,
    /// Lazily opened delivery store for chat file inlines and image fallbacks.
    deliveries: Option<droppen_sessions::chat_delivery::ChatDeliveries>,
    /// Snapshot of `deliveries.rows()` before the first lookup.
    deliveries_rows: Option<(i64, i64)>,
    /// `local_images` read from an `event_msg` `user_message` that preceded
    /// its matching `response_item` `message`.
    pending_user_images: Vec<String>,
    /// Index of the most recently emitted user text item, so a trailing
    /// `event_msg` `user_message` carrying `local_images` can attach to it.
    last_user_item: Option<usize>,
    /// The model the turn being read runs on. Codex names it once, in the
    /// `turn_context` that opens each turn, so every item below one belongs
    /// to it until the next one says otherwise — which is the only record of
    /// a silent downgrade mid-session. `None` before the first one: the
    /// rollout has not said yet, and guessing would attribute a turn to the
    /// wrong model.
    model: Option<String>,
    /// The mentioned-file chips.
    mentions: Mentions,
    /// How many items the parse made: a parse goes on from those items alone.
    made: usize,
}

impl CodexParse {
    fn new(file_path: &Path) -> Self {
        Self {
            session_id: session_id_from_path(file_path),
            ..Self::default()
        }
    }

    fn ensure_deliveries(&mut self, paths: &Paths) -> Option<&mut droppen_sessions::chat_delivery::ChatDeliveries> {
        if self.session_id.is_empty() {
            return None;
        }
        if self.deliveries.is_none() {
            let deliveries = droppen_sessions::chat_delivery::ChatDeliveries::new(paths, Source::Codex, &self.session_id);
            self.deliveries_rows = deliveries.rows();
            self.deliveries = Some(deliveries);
        }
        self.deliveries.as_mut()
    }

    fn current(&self) -> bool {
        self.deliveries
            .as_ref()
            .is_none_or(|deliveries| deliveries.rows() == self.deliveries_rows)
    }

    /// Read one line of the rollout into `items`.
    fn line(&mut self, paths: &Paths, line: &str, items: &mut ItemLog) {
        if line.trim().is_empty() {
            return;
        }
        let Some(entry) = try_parse(line) else { return };
        if entry.get("type").and_then(Value::as_str) == Some("session_meta") {
            self.cwd = entry.get("payload").and_then(|p| p.get("cwd")).and_then(Value::as_str).map(str::to_owned);
            if let Some(id) = entry.get("payload").and_then(|p| p.get("id")).and_then(Value::as_str) {
                if !id.is_empty() {
                    self.session_id = id.to_string();
                }
            }
            if let Some(cwd) = self.cwd.as_deref() {
                if Path::new(cwd) == droppen_sessions::chats_cwd(paths) {
                    self.is_chat = true;
                    let _ = self.ensure_deliveries(paths);
                }
            }
            return;
        }
        if entry.get("type").and_then(Value::as_str) == Some("turn_context") {
            self.model = entry
                .get("payload")
                .and_then(Value::as_object)
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
                .map(str::to_owned);
            return;
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            return;
        };
        let timestamp = entry.get("timestamp").and_then(Value::as_str);
        let model = self.model.as_deref();
        let context = Context {
            home: &paths.home,
            cwd: self.cwd.as_deref(),
        };

        match entry.get("type").and_then(Value::as_str) {
            Some("event_msg") => match payload.get("type").and_then(Value::as_str) {
                Some("item_completed") => {
                    self.last_user_item = None;
                    self.tools.item_completed(items, payload, timestamp, model, context);
                }
                Some("user_message") => {
                    let local_images: Vec<String> = payload
                        .get("local_images")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .filter(|path| !path.trim().is_empty())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    if !local_images.is_empty() {
                        if let Some(idx) = self.last_user_item.take() {
                            if let Some(item) = items.get_mut(idx) {
                                merge_images(item, &local_images);
                                return;
                            }
                        }
                        self.pending_user_images.extend(local_images);
                    }
                }
                _ => {}
            },
            Some("response_item") => match payload.get("type").and_then(Value::as_str) {
                Some("message") => self.push_message(paths, items, payload, timestamp),
                Some("reasoning") => {
                    self.last_user_item = None;
                    push_reasoning(items, payload, timestamp, model);
                }
                Some("custom_tool_call") | Some("function_call") | Some("local_shell_call") => {
                    self.last_user_item = None;
                    self.tools.call(items, payload, timestamp, model);
                }
                Some("function_call_output") | Some("custom_tool_call_output") => {
                    self.last_user_item = None;
                    self.tools.output(items, payload, timestamp, context);
                }
                Some("web_search_call") => {
                    self.last_user_item = None;
                    self.tools.web_search_call(items, payload, timestamp, model);
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// A user or assistant message, preserving native `local_images`,
    /// `input_image` attachment-only turns, and chat delivery metadata.
    fn push_message(&mut self, paths: &Paths, items: &mut ItemLog, payload: &serde_json::Map<String, Value>, timestamp: Option<&str>) {
        // system/developer messages carry injected instructions; skip them.
        let role = match payload.get("role").and_then(Value::as_str) {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => return,
        };
        let parts = payload.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
        if role == Role::Assistant {
            self.last_user_item = None;
            let model = self.model.as_deref();
            for part in parts {
                let Some(text) = part.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if text.trim().is_empty() || is_wrapper_text(text) {
                    continue;
                }
                items.push(by_model(make_item(role, ItemKind::Text, text, timestamp), model));
            }
            return;
        }

        let has_input_image = parts
            .iter()
            .any(|part| part.get("type").and_then(Value::as_str) == Some("input_image") || part.get("image_url").is_some());
        let text_parts: Vec<&str> = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .filter(|text| !text.trim().is_empty() && !is_wrapper_text(text))
            .collect();
        let joined = text_parts.join("\n");
        let delivery = if self.is_chat || has_input_image {
            self.ensure_deliveries(paths).and_then(|deliveries| deliveries.lookup(&joined, timestamp))
        } else {
            None
        };
        let mut extra_images = std::mem::take(&mut self.pending_user_images);
        if let Some(delivery) = &delivery {
            for path in &delivery.images {
                if !extra_images.contains(path) {
                    extra_images.push(path.clone());
                }
            }
        }
        let delivery_files: Vec<String> = delivery.as_ref().map(|d| d.files.clone()).unwrap_or_default();

        if text_parts.is_empty() {
            if has_input_image || !extra_images.is_empty() || !delivery_files.is_empty() {
                let mut item = make_item(Role::User, ItemKind::Text, "", timestamp);
                merge_images(&mut item, &extra_images);
                merge_files(&mut item, &delivery_files);
                self.last_user_item = Some(items.len());
                items.push(item);
            }
            return;
        }

        let mut attached_once = false;
        for text in text_parts {
            let mut item = TranscriptItem::user_text(text, timestamp);
            if !attached_once {
                attached_once = true;
                if !delivery_files.is_empty() {
                    item.text = droppen_sessions::util::strip_chat_file_blocks(&item.text, &delivery_files)
                        .trim()
                        .to_string();
                    merge_files(&mut item, &delivery_files);
                }
                merge_images(&mut item, &extra_images);
                self.last_user_item = Some(items.len());
            }
            items.push(item);
        }
    }
}

/// Merge `extra` image paths onto `item.images`, preserving order and avoiding duplicates.
fn merge_images(item: &mut TranscriptItem, extra: &[String]) {
    if extra.is_empty() {
        return;
    }
    let mut merged = extra.to_vec();
    if let Some(existing) = item.images.take() {
        for path in existing {
            if !merged.contains(&path) {
                merged.push(path);
            }
        }
    }
    item.images = Some(merged);
}

/// Merge `extra` file paths onto `item.files`, preserving order and avoiding duplicates.
fn merge_files(item: &mut TranscriptItem, extra: &[String]) {
    if extra.is_empty() {
        return;
    }
    let mut merged: Vec<droppen_sessions::util::FileRef> = extra
        .iter()
        .map(|path| droppen_sessions::util::FileRef {
            name: Path::new(path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.clone(),
        })
        .collect();
    if let Some(existing) = item.files.take() {
        for file in existing {
            if !merged.iter().any(|seen| seen.path == file.path) {
                merged.push(file);
            }
        }
    }
    item.files = Some(merged);
}

/// Codex's parse, which the loader goes on from.
impl Resumable for CodexSessions {
    fn read<'a>(&'a self, paths: &'a Paths, file_path: &'a Path, lines: ResumableLines) -> BoxFuture<'a, std::io::Result<Resumed>> {
        Box::pin(run(paths, lines, CodexParse::new(file_path), ItemLog::new()))
    }

    // Not when the items are not the ones the parse made, nor when delivery rows moved.
    fn resume<'a>(
        &'a self,
        paths: &'a Paths,
        _file_path: &'a Path,
        lines: ResumableLines,
        items: Vec<std::sync::Arc<TranscriptItem>>,
        state: Box<dyn std::any::Any + Send>,
    ) -> BoxFuture<'a, std::io::Result<Option<Resumed>>> {
        Box::pin(async move {
            let Ok(parse) = state.downcast::<CodexParse>() else {
                return Ok(None);
            };
            if items.len() != parse.made || !parse.current() {
                return Ok(None);
            }
            run(paths, lines, *parse, ItemLog::resume(items)).await.map(Some)
        })
    }

    fn inputs<'a>(&'a self, paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, u64> {
        Box::pin(async move {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            let session = session_id_from_path(file_path);
            droppen_sessions::chat_delivery::ChatDeliveries::new(paths, Source::Codex, &session)
                .rows()
                .hash(&mut hasher);
            hasher.finish()
        })
    }
}

/// Read `lines` into `items` with `parse`, and annotate the files named.
async fn run(paths: &Paths, mut lines: ResumableLines, mut parse: CodexParse, mut items: ItemLog) -> std::io::Result<Resumed> {
    while let Some(line) = lines.next_line().await? {
        parse.line(paths, &line, &mut items);
    }
    parse
        .mentions
        .annotate(&paths.home, &mut items, parse.cwd.as_deref(), file_citations)
        .await;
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

/// Attribute an agent-produced item to the model of the turn it came from.
fn by_model(mut item: TranscriptItem, model: Option<&str>) -> TranscriptItem {
    item.model = model.map(str::to_owned);
    item
}

/// Extended thinking, which Codex re-emits cumulatively.
fn push_reasoning(items: &mut ItemLog, payload: &serde_json::Map<String, Value>, timestamp: Option<&str>, model: Option<&str>) {
    let summaries = payload.get("summary").and_then(Value::as_array).cloned().unwrap_or_default();
    let text = summaries
        .iter()
        .filter_map(|entry| entry.get("text").and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    if text.is_empty() {
        return;
    }

    // Each reasoning entry extends the last, so keep only the longest variant
    // instead of stacking near-duplicates.
    if let Some(previous) = items.last() {
        if previous.kind == ItemKind::Thinking && (text.starts_with(&previous.text) || previous.text.starts_with(text)) {
            if text.len() > previous.text.len() {
                let index = items.len() - 1;
                items.replace(index, by_model(make_item(Role::Assistant, ItemKind::Thinking, text, timestamp), model));
            }
            return;
        }
    }
    items.push(by_model(make_item(Role::Assistant, ItemKind::Thinking, text, timestamp), model));
}

/// Per-file cache for [`read_codex_context`], keyed on the on-disk path, mtime
/// and size: every open session view polls it every 2 s, and a compressed
/// rollout is decoded whole to read it.
static CONTEXT_CACHE: LazyLock<FileCache<Option<ContextUsage>>> = LazyLock::new(|| FileCache::new(CACHE_MAX));

/// Codex's occupancy: the newest `token_count` event's `last_token_usage`.
///
/// Deliberately *not* `total_token_usage`, which is cumulative over the session —
/// a long thread reports tens of millions against a 258k window, which is spend,
/// not occupancy. `last_token_usage.input_tokens` is the per-turn figure and
/// already includes whatever was replayed out of the cache, matching what the
/// Claude arm sums by hand.
pub(super) async fn read_codex_context(file_path: &Path) -> Option<ContextUsage> {
    let (found, metadata) = compressed::locate(file_path).await.ok()?;
    let (mtime, len) = (mtime_ms(&metadata), metadata.len());
    if let Some(cached) = CONTEXT_CACHE.get(&found, mtime, len) {
        return cached;
    }
    let usage = read_codex_context_uncached(file_path).await;
    CONTEXT_CACHE.put(&found, mtime, len, usage.clone());
    usage
}

async fn read_codex_context_uncached(file_path: &Path) -> Option<ContextUsage> {
    let lines = read_tail_lines(file_path, droppen_sessions::context::TAIL_BYTES).await.ok()?;
    for line in lines.iter().rev() {
        let Some(entry) = try_parse(line) else { continue };
        if entry.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(info) = payload.get("info").and_then(Value::as_object) else {
            continue;
        };
        let window = info.get("model_context_window").and_then(Value::as_u64).filter(|w| *w > 0);
        let tokens = info
            .get("last_token_usage")
            .and_then(Value::as_object)
            .and_then(|last| last.get("input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if tokens > 0 {
            // No model is recorded here on purpose: codex states its own window
            // on the same event, so nothing downstream needs to infer one.
            return Some(ContextUsage { tokens, window, model: None });
        }
    }
    None
}

/// Codex's quoted file directive is structured data, not a prose token. In
/// particular, spaces, Unicode and parentheses are all part of the path.
pub fn file_citations(text: &str) -> Vec<FileCitation> {
    static CITATION: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#":codex-file-citation\{((?:[^"{}]|"(?:\\.|[^"\\])*")*)\}"#).expect("valid file-citation pattern"));
    static ATTRIBUTE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"^([A-Za-z][A-Za-z0-9_-]*)\s*=\s*("(?:\\.|[^"\\])*")"#).expect("valid citation-attribute pattern"));
    CITATION
        .captures_iter(text)
        .filter_map(|citation| {
            let mut attrs = citation[1].trim();
            let mut path = None;
            while !attrs.is_empty() {
                let attribute = ATTRIBUTE.captures(attrs)?;
                let value: String = serde_json::from_str(&attribute[2]).ok()?;
                if &attribute[1] == "path" && path.replace(value).is_some() {
                    return None;
                }
                attrs = &attrs[attribute[0].len()..];
                if !attrs.is_empty() && !attrs.starts_with(char::is_whitespace) {
                    return None;
                }
                attrs = attrs.trim_start();
            }
            let path = path.filter(|p| !p.is_empty() && p.len() <= 4096 && !p.chars().any(char::is_control))?;
            Some(FileCitation {
                range: citation.get(0)?.range(),
                path,
            })
        })
        .collect()
}

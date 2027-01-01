//! JSON-RPC wire types and framing helpers for the Codex App Server.

use super::*;

/// A request to codex. Its app server speaks JSON-RPC 2.0 without the
/// `jsonrpc` member on the wire.
#[derive(Serialize)]
pub(super) struct Request<'a, P> {
    pub(super) id: &'a str,
    pub(super) method: &'a str,
    pub(super) params: P,
}

/// A notification to codex: a request without an id, which nothing answers.
#[derive(Serialize)]
pub(super) struct Notification<'a, P> {
    pub(super) method: &'a str,
    pub(super) params: P,
}

/// The params of a call that takes none, written `{}`.
#[derive(Serialize)]
pub(super) struct NoParams {}

/// A successful answer to a request codex makes of us, with the request's id
/// echoed in the type it came in.
#[derive(Serialize)]
pub(super) struct Response<'a, R> {
    // JSON-RPC `id` is an open string | number | null echoed verbatim from the server request.
    pub(super) id: &'a Value,
    pub(super) result: R,
}

/// The answer to a request codex makes of us, with the request's id echoed in
/// the type it came in.
#[derive(Serialize)]
pub(super) struct ErrorResponse<'a> {
    pub(super) id: &'a Value,
    pub(super) error: RpcError,
}

#[derive(Serialize)]
pub(super) struct RpcError {
    pub(super) code: i64,
    pub(super) message: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InitializeCapabilities {
    pub(super) experimental_api: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InitializeParams {
    pub(super) client_info: ClientInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) capabilities: Option<InitializeCapabilities>,
}

#[derive(Serialize)]
pub(super) struct ClientInfo {
    pub(super) name: &'static str,
    pub(super) title: &'static str,
    pub(super) version: &'static str,
}

/// Approval policy sent on `thread/start`, `thread/resume`, and `turn/start`.
///
/// `read-only` and `workspace-write` (including `auto`) use granular approval
/// enabling only `mcp_elicitations` (keeping shell, patch, rules, skills, and
/// `request_permissions` at `false`). `full-access`, `bypass-all`, and legacy
/// Codex CLIs that do not support `experimentalApi` use `Never`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum ApprovalPolicy {
    Never,
    Granular(GranularApproval),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct GranularApproval {
    pub(super) sandbox_approval: bool,
    pub(super) rules: bool,
    pub(super) skill_approval: bool,
    pub(super) request_permissions: bool,
    pub(super) mcp_elicitations: bool,
}

impl ApprovalPolicy {
    pub(super) fn mcp_only() -> Self {
        Self::Granular(GranularApproval {
            sandbox_approval: false,
            rules: false,
            skill_approval: false,
            request_permissions: false,
            mcp_elicitations: true,
        })
    }

    pub(super) fn is_granular(&self) -> bool {
        matches!(self, Self::Granular(_))
    }
}

/// The params of `thread/start`, and of `thread/resume` when they name the
/// thread.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadParams<'a> {
    pub(super) cwd: &'a str,
    pub(super) approval_policy: ApprovalPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) approvals_reviewer: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) thread_id: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) exclude_turns: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) model_provider: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) base_instructions: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) config: Option<&'a serde_json::Map<String, Value>>,
}

/// A thread answer's settings as [`State::settings`] keeps them: what codex
/// said, and `null` for any it left out.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadSettings<'a> {
    pub(super) model: &'a Value,
    pub(super) effort: &'a Value,
    pub(super) sandbox_policy: &'a Value,
}

/// A message's `turn/start` params as [`Message::params`] keeps them. The
/// thread and the message's id are added when it is sent, by
/// [`TurnStartOnThread`].
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnStartParams<'a> {
    pub(super) input: Vec<UserInput<'a>>,
    pub(super) approval_policy: ApprovalPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sandbox_policy: Option<SandboxPolicy>,
}

/// One item of a turn's input.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum UserInput<'a> {
    Text { text: String },
    LocalImage { path: &'a str },
}

/// The sandbox a turn runs in. A turn that names none runs in the thread's.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum SandboxPolicy {
    WorkspaceWrite,
    ReadOnly,
    DangerFullAccess,
}

impl SandboxPolicy {
    /// The policy a Droppen permission id runs its turns under, as
    /// [`build_message`] sends it. `None` for an id Codex has no mode for,
    /// which [`codex_permission_flags`] refuses.
    pub(super) fn of_permission(permission: &str) -> Option<Self> {
        match permission {
            "auto" | "workspace-write" => Some(Self::WorkspaceWrite),
            "read-only" => Some(Self::ReadOnly),
            "full-access" | "danger-full-access" | "bypass-all" => Some(Self::DangerFullAccess),
            _ => None,
        }
    }

    /// The policy a turn or a thread is under, in either shape Codex writes
    /// it: a `sandboxPolicy` object's `type`, or a thread's `sandbox` string.
    pub(super) fn of_value(value: &Value) -> Option<Self> {
        match value.get("type").and_then(Value::as_str).or_else(|| value.as_str())? {
            "workspaceWrite" | "workspace-write" => Some(Self::WorkspaceWrite),
            "readOnly" | "read-only" => Some(Self::ReadOnly),
            "dangerFullAccess" | "danger-full-access" => Some(Self::DangerFullAccess),
            _ => None,
        }
    }
}

/// Whether `permission` runs turns under the policy `sandbox_policy` names.
pub(super) fn names_policy(sandbox_policy: &Value, permission: &str) -> bool {
    SandboxPolicy::of_value(sandbox_policy).is_some_and(|running| SandboxPolicy::of_permission(permission) == Some(running))
}

/// The permission mode an app server runs a session's turns in, as the
/// composer's picker names it ([`droppen_sessions::ResidentInfo::permission_mode`]).
///
/// The inverse of [`build_message`]'s mapping, which is not one-to-one:
/// `full-access` and `bypass-all` both run turns under `dangerFullAccess`
/// with no approval ever asked, so the two are the same process and nothing
/// on the wire tells them apart. `named` — the id the session last asked for
/// ([`super::State::permission`]) — names the policy whenever it is one of
/// the ids that map to it. Otherwise the policy's own id; and for
/// `dangerFullAccess` nothing, because either guess would tell a client that
/// picked the other one that its pick is still waiting to apply.
pub(super) fn permission_mode(sandbox_policy: &Value, named: Option<&str>) -> Option<String> {
    let running = SandboxPolicy::of_value(sandbox_policy)?;
    if let Some(named) = named.filter(|named| SandboxPolicy::of_permission(named) == Some(running)) {
        // The picker's ids for the two raw sandbox names older picks stored.
        let id = match named {
            "workspace-write" => "auto",
            "danger-full-access" => "full-access",
            other => other,
        };
        return Some(id.to_owned());
    }
    match running {
        SandboxPolicy::WorkspaceWrite => Some("auto".to_owned()),
        SandboxPolicy::ReadOnly => Some("read-only".to_owned()),
        SandboxPolicy::DangerFullAccess => None,
    }
}

/// `turn/start`'s params as sent: a queued message's params as the journal
/// holds them, then the resolved `approvalPolicy`, thread id, and message id.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnStartOnThread<'a> {
    #[serde(flatten)]
    pub(super) params: StoredParams<'a>,
    pub(super) approval_policy: ApprovalPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) approvals_reviewer: Option<&'static str>,
    pub(super) thread_id: &'a str,
    pub(super) client_user_message_id: &'a str,
}

/// A queued message's stored params, less `approvalPolicy`,
/// `approvalsReviewer`, `threadId`, and `clientUserMessageId` which
/// [`TurnStartOnThread`] writes after them so none is duplicated and the live
/// process capability / thread policy wins.
pub(super) struct StoredParams<'a>(pub(super) &'a Value);

impl Serialize for StoredParams<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(params) => serializer.collect_map(params.iter().filter(|(key, _)| {
                !matches!(
                    key.as_str(),
                    "approvalPolicy" | "approvalsReviewer" | "threadId" | "clientUserMessageId"
                )
            })),
            other => other.serialize(serializer),
        }
    }
}

/// `turn/steer`'s params: a queued message's input, into the turn it expects
/// to be running.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnSteerParams<'a> {
    pub(super) thread_id: &'a str,
    pub(super) expected_turn_id: Option<&'a str>,
    pub(super) input: &'a Value,
    pub(super) client_user_message_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnInterruptParams<'a> {
    pub(super) thread_id: &'a str,
    pub(super) turn_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadArchiveParams<'a> {
    pub(super) thread_id: &'a str,
}

/// Format a non-image file path suffix for Codex sessions without naming
/// Claude's `Read` tool.
pub(crate) fn codex_attachment_suffix(paths: &[String]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    let list = paths.iter().map(|path| format!("- {path}")).collect::<Vec<_>>().join("\n");
    format!("\n\n[{} attached file(s):]\n{list}", paths.len())
}

/// codex has no flag for non-image files, so point it at them in the prompt text.
fn with_codex_files(text: &str, files: &[String]) -> String {
    if files.is_empty() {
        text.to_string()
    } else {
        format!("{text}{}", codex_attachment_suffix(files))
    }
}

/// Mode names aligned with current Codex terminology, mapped onto what
/// `codex exec` actually supports (approvals are always "never" headless).
/// Raw sandbox values are kept as aliases for older stored preferences.
pub(crate) fn codex_permission_flags(permission: &str) -> Result<Vec<&'static str>, InjectError> {
    Ok(match permission {
        "auto" | "workspace-write" => vec!["--sandbox", "workspace-write"],
        "read-only" => vec!["--sandbox", "read-only"],
        "full-access" | "danger-full-access" => vec!["--sandbox", "danger-full-access"],
        "bypass-all" => vec!["--dangerously-bypass-approvals-and-sandbox"],
        other => return Err(InjectError::message(format!("unknown codex permission mode: {other}"))),
    })
}

#[cfg(test)]
pub(super) fn message(text: &str, options: &SendOptions) -> Result<Message, InjectError> {
    let wire_text = with_codex_files(text, &options.files);
    build_message(text, &wire_text, &options.images, None, options)
}

/// Validate uploaded attachments and assemble one queued Codex message.
///
/// * **Chats** (`options.chat`): images are validated by magic bytes and size
///   (refused if invalid/oversized) and non-image files are inlined as UTF-8
///   text blocks so read-only / tool-less instant chats can read them.
/// * **Coding sessions**: valid PNG/JPEG/GIF/WebP images within caps travel as
///   native `localImage` items; oversized or unsupported image formats fall
///   back to the file path suffix so Codex can still inspect them. Escapes and
///   hardlinks always fail loudly.
pub(super) async fn prepare_message(
    paths: &droppen_instance::paths::Paths,
    text: &str,
    options: &SendOptions,
) -> Result<Message, InjectError> {
    use droppen_provider::chat_attachments::{
        read_chat_image, read_chat_text_file, ChatAttachmentError, MAX_IMAGE_TOTAL_BYTES,
    };
    if options.images.is_empty() && options.files.is_empty() {
        let delivery = options.chat.then(|| DeliveryRecord {
            text: text.to_string(),
            images: Vec::new(),
            files: Vec::new(),
        });
        return build_message(text, text, &[], delivery, options);
    }

    if options.chat {
        let mut valid_images = Vec::with_capacity(options.images.len());
        let mut image_total = 0u64;
        for path in &options.images {
            let image = read_chat_image(paths, path)
                .await
                .map_err(|error| InjectError::message(error.to_string()))?;
            image_total = image_total.saturating_add(image.raw_len);
            if image_total > MAX_IMAGE_TOTAL_BYTES {
                return Err(InjectError::message(
                    ChatAttachmentError::ImagesTooLarge {
                        limit: MAX_IMAGE_TOTAL_BYTES,
                    }
                    .to_string(),
                ));
            }
            valid_images.push(path.clone());
        }
        let mut inlined = String::new();
        let mut text_total = 0u64;
        for path in &options.files {
            let content = read_chat_text_file(paths, path, &mut text_total)
                .await
                .map_err(|error| InjectError::message(error.to_string()))?;
            inlined.push_str(&droppen_sessions::util::chat_file_block(path, &content));
        }
        let wire_text = if inlined.is_empty() {
            text.to_string()
        } else {
            format!("{text}{inlined}")
        };
        let delivery = Some(DeliveryRecord {
            text: wire_text.clone(),
            images: valid_images.clone(),
            files: options.files.clone(),
        });
        return build_message(text, &wire_text, &valid_images, delivery, options);
    }

    let mut valid_images = Vec::new();
    let mut fallback_files = Vec::new();
    let mut image_total = 0u64;
    for path in &options.images {
        match read_chat_image(paths, path).await {
            Ok(image) if image_total.saturating_add(image.raw_len) <= MAX_IMAGE_TOTAL_BYTES => {
                image_total = image_total.saturating_add(image.raw_len);
                valid_images.push(path.clone());
            }
            Ok(_) => fallback_files.push(path.clone()),
            Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                return Err(InjectError::message(error.to_string()));
            }
            Err(_) => fallback_files.push(path.clone()),
        }
    }
    fallback_files.extend(options.files.iter().cloned());
    let wire_text = with_codex_files(text, &fallback_files);
    let delivery = (!valid_images.is_empty()).then(|| DeliveryRecord {
        text: wire_text.clone(),
        images: valid_images.clone(),
        files: Vec::new(),
    });
    build_message(text, &wire_text, &valid_images, delivery, options)
}

fn build_message(
    display_text: &str,
    wire_text: &str,
    images: &[String],
    delivery: Option<DeliveryRecord>,
    options: &SendOptions,
) -> Result<Message, InjectError> {
    let mut input = Vec::with_capacity(1 + images.len());
    if !wire_text.is_empty() || images.is_empty() {
        input.push(UserInput::Text {
            text: wire_text.to_string(),
        });
    }
    input.extend(images.iter().map(|path| UserInput::LocalImage { path }));
    let permission = if options.chat {
        Some("read-only")
    } else {
        options.permission.as_deref()
    };
    let sandbox_policy = match permission {
        Some(permission) => {
            codex_permission_flags(permission)?;
            SandboxPolicy::of_permission(permission)
        }
        None => None,
    };
    let approval_policy = match sandbox_policy {
        Some(SandboxPolicy::DangerFullAccess) => ApprovalPolicy::Never,
        _ => ApprovalPolicy::mcp_only(),
    };
    let params = TurnStartParams {
        input,
        approval_policy,
        model: options.model.as_deref(),
        effort: options.effort.as_deref(),
        sandbox_policy,
    };
    Ok(Message {
        // The send path's choice when a client named the message, so its
        // receipt can follow it; see [`droppen_provider::receipts`].
        id: options.message_id.clone().unwrap_or_else(new_uuid),
        permission: permission.map(str::to_owned),
        text: display_text.into(),
        // A stored value, because the journal reads back rows other builds
        // wrote.
        params: serde_json::to_value(params).expect("turn/start params encode"),
        request: None,
        uncertain: false,
        delivery,
    })
}

pub(super) async fn write(link: &mut shim::Link, message: &impl Serialize) -> Result<(), InjectError> {
    let line = serde_json::to_string(message).expect("Codex App Server message encode");
    tokio::time::timeout(RPC_TIMEOUT, link.send_line(&line))
        .await
        .map_err(|_| InjectError::message("Codex App Server write timed out"))?
        .map_err(|e| InjectError::Internal(e.to_string()))
}

// Headless permissions remain `never`. Unexpected interactive requests must get
// an explicit error, not hang the CLI or silently approve a tool invocation.
pub(super) async fn reject_request(link: &mut shim::Link, value: &Value) -> Result<(), InjectError> {
    let answer = ErrorResponse {
        id: &value["id"],
        error: RpcError {
            code: -32601,
            message: "interactive requests are not supported by Droppen",
        },
    };
    write(link, &answer).await
}

/// User-facing error when a Codex handshake response or request exceeds the
/// 32 MiB line cap.
pub(super) const OVERSIZED_RESPONSE_ERROR: &str =
    "Codex returned a response larger than the 32 MiB limit; update Codex or start a new session";

/// User-facing error when a Codex runtime request or response exceeds the
/// 32 MiB line cap.
pub(super) const OVERSIZED_MESSAGE_ERROR: &str = "Codex sent a message larger than the 32 MiB limit";

/// Structured outcome of a handshake JSON-RPC call so `thread/resume` can
/// distinguish an older Codex CLI rejecting `excludeTurns` from unrelated
/// errors or transport failures.
pub(super) enum RpcFailure {
    JsonRpc {
        code: Option<i64>,
        message: String,
        data: Option<Box<Value>>,
        redacted: String,
    },
    Other(InjectError),
}

impl RpcFailure {
    pub(super) fn into_inject_error(self) -> InjectError {
        match self {
            Self::JsonRpc { redacted, .. } => InjectError::message(redacted),
            Self::Other(error) => error,
        }
    }

    /// What a log line may say about this failure: its JSON-RPC code and how
    /// long its message was, never the message itself.
    pub(super) fn log_fields(&self) -> (Option<i64>, usize) {
        match self {
            Self::JsonRpc { code, message, .. } => (*code, message.len()),
            Self::Other(error) => (None, error.to_string().len()),
        }
    }

    /// Whether this failure indicates an older Codex CLI rejecting
    /// `excludeTurns` on `thread/resume` (such as `-32600` requiring
    /// `experimentalApi` in Codex `0.129.0..=0.150.x`, or `-32602` for an
    /// unknown/invalid `excludeTurns` parameter).
    pub(super) fn is_exclude_turns_rejection(&self) -> bool {
        let Self::JsonRpc { code, message, .. } = self else {
            return false;
        };
        if !matches!(code, Some(-32600 | -32602)) {
            return false;
        }
        let lower = message.to_ascii_lowercase();
        lower.contains("excludeturns") || lower.contains("exclude_turns")
    }

    /// Whether this failure indicates an older Codex CLI rejecting
    /// `capabilities.experimentalApi` on `initialize`.
    ///
    /// Relies on JSON-RPC `-32602` (Invalid Params — schema rejection of the
    /// added `capabilities` field) or structured `data` / capability naming on
    /// `-32600`, rather than blindly matching any `-32600` request error.
    pub(super) fn is_initialize_capabilities_rejection(&self) -> bool {
        let Self::JsonRpc { code, message, data, .. } = self else {
            return false;
        };
        match code {
            Some(-32602) => true,
            Some(-32600) => {
                data_mentions_any(data.as_deref(), &["capabilities", "experimentalapi", "experimental_api"])
                    || message_mentions_any(&message.to_ascii_lowercase(), &["capabilities", "experimentalapi", "experimental_api"])
            }
            _ => false,
        }
    }

    /// Whether this failure indicates an older Codex CLI rejecting
    /// `approvalPolicy: { granular: ... }` or `approvalsReviewer` on
    /// `thread/start`, `thread/resume`, or `turn/start`.
    pub(super) fn is_granular_approval_rejection(&self) -> bool {
        let Self::JsonRpc { code, message, data, .. } = self else {
            return false;
        };
        is_granular_approval_error(*code, message, data.as_deref())
    }

    /// Whether Codex rejected `thread/start` or `thread/resume` due to a
    /// configuration load error involving `mcp_servers.*`.
    pub(super) fn is_mcp_config_error(&self) -> bool {
        let Self::JsonRpc { message, .. } = self else {
            return false;
        };
        super::codex_config::is_mcp_config_error(message)
    }
}

fn data_mentions_any(data: Option<&Value>, needles: &[&str]) -> bool {
    let Some(data) = data else {
        return false;
    };
    let lower = data.to_string().to_ascii_lowercase();
    needles.iter().any(|needle| lower.contains(needle))
}

fn message_mentions_any(lower: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| lower.contains(needle))
}

const APPROVAL_FIELD_NEEDLES: &[&str] = &[
    "granular",
    "mcp_elicitations",
    "approvalpolicy",
    "approval_policy",
    "askforapproval",
    "ask_for_approval",
    "approvalsreviewer",
    "approvals_reviewer",
];

/// Classify a JSON-RPC error code + structured `data` + message as a rejection
/// of the granular `approvalPolicy` or `approvalsReviewer` parameters (for
/// example an older Codex CLI without `granular` / `experimentalApi` gating).
pub(super) fn is_granular_approval_error(code: Option<i64>, message: &str, data: Option<&Value>) -> bool {
    let lower = message.to_ascii_lowercase();
    match code {
        // `-32600` (Invalid Request): Codex's experimentalApi gate. Require
        // structured data or an approval field paired with an experimental /
        // unsupported qualifier so unrelated policy errors never downgrade.
        Some(-32600) => {
            if data_mentions_any(data, APPROVAL_FIELD_NEEDLES) {
                return true;
            }
            let names_field = message_mentions_any(&lower, APPROVAL_FIELD_NEEDLES);
            let is_compat_gate = message_mentions_any(
                &lower,
                &["experimentalapi", "experimental_api", "experimental", "unsupported", "unknown"],
            );
            names_field && is_compat_gate
        }
        // `-32602` (Invalid Params): serde deserialization failure on older
        // Codex CLIs where `AskForApproval` is a string-only enum or
        // `approvalsReviewer` is unknown.
        Some(-32602) => {
            if data_mentions_any(data, APPROVAL_FIELD_NEEDLES) {
                return true;
            }
            message_mentions_any(
                &lower,
                &["granular", "mcp_elicitations", "approvalsreviewer", "approvals_reviewer"],
            ) || (lower.contains("invalid type: map") && lower.contains("expected"))
                || (message_mentions_any(&lower, &["unknown field", "unknown variant"])
                    && message_mentions_any(&lower, APPROVAL_FIELD_NEEDLES))
        }
        _ => false,
    }
}

pub(super) async fn rpc_raw(
    runs: &CodexRuns,
    link: &mut shim::Link,
    method: &str,
    params: impl Serialize,
) -> Result<Value, RpcFailure> {
    let id = new_uuid();
    write(link, &Request { id: &id, method, params })
        .await
        .map_err(RpcFailure::Other)?;
    tokio::time::timeout(RPC_TIMEOUT, async {
        while let Some(output) = link.recv().await {
            let line = match output {
                shim::Output::Line(line) => line,
                shim::Output::Gap { .. } => {
                    return Err(RpcFailure::Other(InjectError::message("Codex handshake output was lost")));
                }
                shim::Output::Oversized { bytes, has_rpc_id: true } => {
                    tracing::warn!(method, bytes, "Codex handshake RPC message exceeded line limit");
                    return Err(RpcFailure::Other(InjectError::message(OVERSIZED_RESPONSE_ERROR)));
                }
                shim::Output::Oversized { bytes, has_rpc_id: false } => {
                    tracing::warn!(method, bytes, "Codex handshake skipped oversized notification");
                    continue;
                }
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
            if value.get("method").is_some() && value.get("id").is_some() {
                reject_request(link, &value).await.map_err(RpcFailure::Other)?;
            }
            if value["id"] == id {
                if let Some(error) = value.get("error") {
                    let code = error.get("code").and_then(Value::as_i64);
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| error.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let data = error.get("data").cloned().map(Box::new);
                    let redacted = runs.host.redact(&error.to_string());
                    return Err(RpcFailure::JsonRpc { code, message, data, redacted });
                }
                return Ok(value["result"].clone());
            }
        }
        Err(RpcFailure::Other(InjectError::message(
            "Codex App Server disconnected during handshake",
        )))
    })
    .await
    .map_err(|_| RpcFailure::Other(InjectError::message("Codex App Server handshake timed out")))?
}

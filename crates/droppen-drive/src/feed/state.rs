//! A session's state, alone or read together with its transcript.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::Drive;
use droppen_instance::paths::ClaudeRoot;
use droppen_sessions::account::AccountRef;
use droppen_sessions::loader::Transcript;
use droppen_sessions::{file_signature, CliChoice, Injection, SessionDetail, SessionSummary, Source, TranscriptSources};

use super::paging::transcript_page;
#[cfg(doc)]
use super::registry::attach_session_feed_with;

/// The newest parse of `file_path` there is, and the signature it was taken
/// at, for a route that proves its answer against its client's fingerprint
/// (`holds`): served from instead of a load at `sig`, so that a transcript that
/// has only been appended to since is not parsed again, whole, per request.
///
/// What `holds` checks is that the parse is the client's own over a prefix
/// of it: the fingerprint the client sent, of items its window was cut from, is
/// the parse's fingerprint of those items. An answer that depends on nothing
/// past that prefix is then the one any parse holding the fingerprint gives,
/// a fresh one included; a fresh one that no longer holds it is a client whose
/// window the live feed is already replacing. `holds` is handed how far the
/// file has moved on from the parse too, for a caller that bounds it.
///
/// `None` — and the caller loads at `sig` as it always did — when nothing is
/// cached, when `holds` refuses, or when the signatures show the file was
/// rewritten rather than appended to ([`droppen_sessions::growth`]), which the
/// fingerprint of a parse taken before the rewrite could not.
///
/// A `sig` behind the parse's own is the one case two signatures cannot
/// settle. The file may have grown after the caller read `sig`, and the parse
/// is of the grown file: refusing it would parse a signature already gone and
/// push the newer parse out of the cache. Or the file may have been replaced
/// by a shorter copy whose mtime is no later — a `cp -p` restore, a rewrite
/// within one tick of a coarse clock. So the file is looked at once more, and
/// the parse is used only when the file now is that parse's file grown.
pub async fn newest_parse_holding(
    transcripts: &TranscriptSources,
    file_path: &Path,
    sig: &str,
    holds: impl FnOnce(droppen_sessions::Growth, &Transcript) -> bool,
) -> Option<(String, Arc<Transcript>)> {
    let (cached_sig, transcript) = transcripts.newest_cached(file_path)?;
    let lag = match droppen_sessions::growth(&cached_sig, sig) {
        Some(lag) => lag,
        None => droppen_sessions::growth(&cached_sig, &file_signature(file_path).await?)?,
    };
    holds(lag, &transcript).then_some((cached_sig, transcript))
}

/// The state half of a session, without any transcript.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    /// The list row.
    pub summary: SessionSummary,
    /// A remote-hand-injected run, when one exists.
    ///
    /// This is the seam onto `provider`: the feed reads it through the
    /// [`droppen_provider::InjectionRegistry`] handle inside [`Drive`] and knows
    /// nothing else about the injection subsystem.
    pub injection: Option<Injection>,
    /// Whether the composer may send.
    pub can_send: bool,
    /// Why it may not.
    pub send_block_reason: Option<String>,
    /// Model/effort the session last actually ran with.
    pub cli_choice: Option<CliChoice>,
    /// How much of the context window the last request occupied.
    ///
    /// Carried on the state, not just the REST detail, so the ring follows a
    /// live session instead of only moving when the page is reloaded.
    pub context_tokens: Option<u64>,
    /// The window `context_tokens` is measured against.
    pub context_window: u64,
    /// Which Claude config root the session runs out of; null for codex.
    pub claude_root: Option<ClaudeRoot>,
    /// Account a managed claude session runs under.
    pub account: Option<AccountRef>,
    /// The latest automatic account rotation of a claude session, or `null`.
    ///
    /// Always present on a frame, so a client can treat an absent field as
    /// "unchanged" and `null` as "none" — the frame is the whole state.
    /// Written by the session's driver the moment a rotation is decided, and
    /// the driver pokes this feed right after, so it arrives without waiting
    /// for the next poll.
    pub rotation: Option<droppen_sessions::account::SessionRotation>,
    /// The receipts of the messages clients named for this session, from the
    /// last two hours; see [`droppen_provider::receipts`]. Always present, like
    /// `rotation`, so an absent field means a server too old to send it.
    pub receipts: Vec<droppen_sessions::delivery::MessageReceipt>,
    /// The questions the agent stopped to ask, oldest first: the one it is
    /// blocked on (`pending`), and the recent ones with what became of them —
    /// who answered, and when. See [`droppen_provider::questions`]. Always
    /// present; empty for codex, which never asks.
    pub questions: Vec<droppen_sessions::delivery::SessionQuestion>,
    /// The tool permission prompts the agent asked, oldest first: the ones it
    /// is blocked on (`pending`), and the recent settled ones. Always present.
    pub permissions: Vec<droppen_sessions::delivery::SessionPermission>,
    /// User-visible notices recorded by the provider (e.g. skipped cold-resume settings).
    /// Always present, like `permissions`, so an empty list clears stale notices.
    pub notices: Vec<String>,
}

/// The model a session's CLI is asked for, and the model and effort its
/// transcript says it last ran with (`cliChoice`), named that way.
///
/// The transcript names the model without the `[1m]` a long-context ask
/// carries. What was asked is the process this server runs for the session
/// (`running_model`) or, with none, what the next message will ask for
/// (`Drive::asked_model`): both readings of the model are named as that.
/// Shared by a session's state and its peek ([`crate::peek`]), so the two
/// never name one session's model differently.
pub(crate) async fn cli_choice_of(
    drive: &Drive,
    source: Source,
    id: &str,
    file_path: &Path,
    running_model: Option<String>,
    account_id: Option<&str>,
) -> (Option<String>, Option<CliChoice>) {
    let asked_model = match running_model {
        Some(model) => Some(model),
        None => drive.asked_model(source, id, account_id).await,
    };
    let cli_choice = drive
        .transcripts
        .cli_choice(source, file_path)
        .await
        .map(|choice| choice.run_by(asked_model.as_deref()));
    (asked_model, cli_choice)
}

/// Read one session's live state, or `None` when it no longer exists.
pub async fn load_session_state(drive: &Arc<Drive>, source: Source, id: &str) -> Option<SessionState> {
    let paths = drive.paths.as_ref();
    let mut summary = drive.transcripts.find_summary(paths, source, id).await?;
    let injection = drive.providers.injection_for(source, id);
    let running = injection
        .as_ref()
        .map(|i| i.state == droppen_sessions::InjectionRunState::Running)
        .unwrap_or(false);
    let finished_at = injection
        .as_ref()
        .and_then(|i| {
            (i.state != droppen_sessions::InjectionRunState::Running)
                .then(|| i.finished_at.as_ref().map(String::as_str))
                .flatten()
        })
        .filter(|_| drive.transcripts.settles_reaped_runs(source));
    // The mirror whole, once: the API's half of it, and the model its process
    // runs, which the API does not carry.
    let resident_state = drive.providers.resident_state(source, id);
    let running_model = resident_state.as_ref().and_then(|state| state.model.clone());
    let resident: Option<droppen_sessions::ResidentInfo> = resident_state.map(Into::into);
    // Before `sendability`, and before `attention::apply` further down, for the
    // same reason the list applies it before both: `status` is what they read,
    // and the driver's answer is the one that is not a guess. Sendability is
    // unaffected in practice — a session with a resident is sendable whatever
    // its status says — but a rule that only holds because of a short-circuit
    // three functions away is a rule waiting to be broken.
    droppen_sessions::apply_driver(&mut summary, resident.as_ref(), running, finished_at);
    droppen_sessions::pins::apply(paths, std::slice::from_mut(&mut summary));
    // An ACP session whose agent was removed cannot be continued, whatever is
    // still running for it.
    let (can_send, send_block_reason) = match drive.providers.send_block(&summary) {
        Some(reason) => (false, Some(reason)),
        None => drive
            .transcripts
            .sendability(source, summary.scope, summary.status, running, resident.is_some()),
    };
    // One binding table, both CLIs: a codex thread started under a stored key
    // is pinned exactly as a claude session is, and the payload says so in the
    // same field.
    let account = drive.accounts.session_account_ref(id).await;
    let (asked_model, cli_choice) = cli_choice_of(
        drive,
        source,
        id,
        Path::new(&summary.file_path),
        running_model.clone(),
        account.as_ref().map(|a| a.id.as_str()),
    )
    .await;
    let context = drive
        .transcripts
        .context(source, Path::new(&summary.file_path))
        .await
        .map(|usage| usage.run_by(asked_model.as_deref()));
    // The CLI's own figure wins, then the model on the entry the reading came
    // from, then the reading itself; see `context::resolve_window`. With no
    // reading, or one that names no model, the process' model is the
    // session's choice.
    let context_window = droppen_sessions::context::resolve_window(
        context.as_ref(),
        running_model
            .as_deref()
            .or(cli_choice.as_ref().and_then(|c| c.model.as_ref()).map(String::as_str)),
    );
    let context_tokens = context.as_ref().map(|usage| usage.tokens);
    // The list route reports the binding on the summary too; keep both payloads
    // shaped the same so a client can read it from either.
    summary.account_id = account.as_ref().map(|a| a.id.clone());
    let claude_root = drive.transcripts.detail_root(source, &summary);
    // A row is a row wherever it is served from: the list route, the detail
    // route and this feed's `state` frames must not disagree about whether a
    // session is unread, or which repository it groups under.
    // `TranscriptSources::list_and_filter` says the same for the list; this is the
    // single-session path.
    droppen_sessions::children::apply(&drive.paths, &drive.transcripts, std::slice::from_mut(&mut summary)).await;
    droppen_sessions::attention::apply(&drive.paths, &drive.transcripts, std::slice::from_mut(&mut summary)).await;
    droppen_sessions::repo::apply(std::slice::from_mut(&mut summary)).await;
    // Only providers with rotations keep a rotation log for their sessions.
    let rotation = if drive.providers.capabilities(source).rotations {
        drive.accounts.rotation_log().latest(id)
    } else {
        None
    };
    let receipts = drive
        .injections
        .host
        .receipts()
        .for_session(source, id, droppen_provider::receipts::now_ms());
    let questions = if drive.providers.capabilities(source).questions {
        drive.injections.host.questions().for_session(id, droppen_provider::questions::now_ms())
    } else {
        Vec::new()
    };
    let permissions = if drive.providers.capabilities(source).permissions {
        drive
            .injections
            .host
            .permissions()
            .for_session(id, droppen_provider::permissions::now_ms())
    } else {
        Vec::new()
    };
    let notices = drive.injections.host.session_notices(source, id);
    Some(SessionState {
        summary,
        injection,
        can_send,
        send_block_reason,
        cli_choice,
        context_tokens,
        context_window,
        claude_root,
        account,
        rotation,
        receipts,
        questions,
        permissions,
        notices,
    })
}

/// How many times [`StateAndTranscript::read`] reads a session whose
/// transcript keeps moving before it serves the last read as it is.
const STATE_READS: usize = 3;

/// A session's state and transcript, of one transcript signature.
pub(super) struct StateAndTranscript {
    pub(super) state: SessionState,
    pub(super) file_path: PathBuf,
    /// The signature `transcript` is the parse at; empty when the read failed
    /// and it is the last good parse, or no items
    /// ([`TranscriptSources::load_checked`]). Empty names no version of the
    /// file: a watcher started from it reads the one on disk at its next poll,
    /// a client joining a watcher that has read one opens with that instead
    /// ([`attach_session_feed_with`]), and a client polling the REST detail is
    /// not told that the one on disk is the one it holds.
    pub(super) sig: String,
    pub(super) transcript: Arc<Transcript>,
}

impl StateAndTranscript {
    /// Read a session's state and its transcript while the transcript
    /// stands still, or `None` when the session no longer exists.
    ///
    /// The state is read off the transcript too (the row, `cliChoice`, the
    /// context), so a turn written between the two reads would pair its items
    /// with the state of the turn before. The signature is taken before the
    /// state and again after the transcript; while it moved, both are read
    /// again, [`STATE_READS`] times at most. A state that names another file
    /// than the one signed (the session moved in between) has the file
    /// looked up and read again too; the last read takes the file its state
    /// names. A transcript gone by the second signature is served as read.
    pub(super) async fn read(drive: &Arc<Drive>, source: Source, id: &str) -> Option<Self> {
        let mut file_path = drive.transcripts.find_file(&drive.paths, source, id).await?;
        let mut sig = file_signature(&file_path).await?;
        let mut reads = 0;
        loop {
            reads += 1;
            let last = reads == STATE_READS;
            let state = load_session_state(drive, source, id).await?;
            if Path::new(&state.summary.file_path) != file_path {
                file_path = if last {
                    PathBuf::from(&state.summary.file_path)
                } else {
                    drive.transcripts.find_file(&drive.paths, source, id).await?
                };
                sig = file_signature(&file_path).await?;
                if !last {
                    continue;
                }
            }
            let (transcript, current) = drive.transcripts.load_checked(&drive.paths, source, &file_path, &sig).await;
            match file_signature(&file_path).await {
                Some(now) if now != sig && !last => sig = now,
                _ => {
                    return Some(Self {
                        state,
                        file_path,
                        sig: if current { sig } else { String::new() },
                        transcript,
                    })
                }
            }
        }
    }
}

/// Load a session's state plus a full first page of its transcript.
pub async fn load_session_detail(drive: &Arc<Drive>, source: Source, id: &str) -> Option<SessionDetail> {
    load_session_detail_if_changed(drive, source, id, None, None).await
}

/// [`load_session_detail`], skipping transcript parsing and page cloning when
/// the client already holds the current file signature (`after` + `sig`).
pub async fn load_session_detail_if_changed(
    drive: &Arc<Drive>,
    source: Source,
    id: &str,
    after: Option<u32>,
    client_sig: Option<&str>,
) -> Option<SessionDetail> {
    if let (Some(after), Some(client_sig)) = (after, client_sig) {
        if !client_sig.is_empty() {
            let file_path = drive.transcripts.find_file(&drive.paths, source, id).await?;
            let sig = file_signature(&file_path).await?;
            if sig == client_sig {
                let state = load_session_state(drive, source, id).await?;
                if Path::new(&state.summary.file_path) == file_path && file_signature(&file_path).await.as_deref() == Some(client_sig) {
                    let after = after as usize;
                    return Some(SessionDetail {
                        summary: state.summary,
                        injection: droppen_http::openapi_ext::Nullable(state.injection),
                        can_send: state.can_send,
                        send_block_reason: droppen_http::openapi_ext::Nullable(state.send_block_reason),
                        cli_choice: droppen_http::openapi_ext::Nullable(state.cli_choice),
                        context_tokens: state.context_tokens,
                        context_window: state.context_window,
                        claude_root: state.claude_root,
                        account: state.account,
                        rotation: state.rotation,
                        receipts: state.receipts,
                        questions: state.questions,
                        permissions: state.permissions,
                        notices: state.notices,
                        sig,
                        items_changed: false,
                        reset: false,
                        items: vec![],
                        start_index: after,
                        end_index: after,
                        total_items: after,
                        has_more_before: after > 0,
                        omitted_items: 0,
                    });
                }
            }
        }
    }

    let StateAndTranscript { state, sig, transcript, .. } = StateAndTranscript::read(drive, source, id).await?;
    let items = &transcript.items;
    // A changed signature may have rewritten an existing normalized item, so
    // only a snapshot is safe.
    let page = transcript_page(items, items.len());
    Some(SessionDetail {
        summary: state.summary,
        injection: droppen_http::openapi_ext::Nullable(state.injection),
        can_send: state.can_send,
        send_block_reason: droppen_http::openapi_ext::Nullable(state.send_block_reason),
        cli_choice: droppen_http::openapi_ext::Nullable(state.cli_choice),
        context_tokens: state.context_tokens,
        context_window: state.context_window,
        claude_root: state.claude_root,
        account: state.account,
        rotation: state.rotation,
        receipts: state.receipts,
        questions: state.questions,
        permissions: state.permissions,
        notices: state.notices,
        sig,
        items_changed: true,
        reset: true,
        items: page.items,
        start_index: page.start_index,
        end_index: page.end_index,
        total_items: page.total_items,
        has_more_before: page.has_more_before,
        omitted_items: page.start_index,
    })
}

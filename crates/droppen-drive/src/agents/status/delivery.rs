//! Status receipt formatting, loop-depth limiting, delivery slots, and bounded retries.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use droppen_accounts::rest::iso_ms;
use droppen_base::time::now_ms;
use droppen_instance::db::scope::AGENT_STATUS_PENDING;
use droppen_sessions::{SessionSummary, Source};

use crate::Drive;

use super::super::bus::{escape_attr, neutralize_receipt_text};
use super::super::routes::{bus_send_options, can_receive};
use super::super::store::{self, AgentSessionMeta, AuditAction};
use super::super::token::AgentsCaller;
use super::store::{WatchStore, Watcher};
use super::{Drove, ErrorKind, InputKind, StatusEvent, DEPTH_FADES_AFTER, LAST_LINE_CHARS, STATUS_SENDER};

/// [`AGENT_STATUS_PENDING`]'s key for a receipt being sent, ahead of its flight.
pub(super) const SEND_PREFIX: &str = "send/";
/// Characters of a session name a receipt carries.
const NAME_CHARS: usize = 60;
// ------------------------------------------------------------------ delivery

/// Which state a receipt reports, for its debounce key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Slot {
    /// A turn's end, by its key, and when the turn ended.
    Turn(String, i64),
    /// The receipts of a turn whose `reportTo` receipt is held, by when the
    /// turn ended: its key is written when the held one is.
    Sent(i64),
    /// Legacy pending-prompt slot persisted before per-receiver waiting
    /// delivery existed (kept so `restore` can finish pre-upgrade records).
    Waiting(String, i64),
    /// A pending prompt for one receiver: `(request_id, created_ms, receiver)`.
    WaitingFor(String, i64, String),
    /// A process gone, when it was seen gone; [`super::tick`]'s look keeps these to
    /// one per process.
    Exit(i64),
    /// A `loop_limit` notice to its receiver.
    LoopLimit(String),
}

impl Slot {
    pub(super) fn flight(&self, subject: &str) -> String {
        match self {
            Slot::Turn(key, _) => format!("{subject}|turn|{key}"),
            Slot::Sent(at) => format!("{subject}|sent|{at}"),
            Slot::Waiting(request, _) => format!("{subject}|waiting|{request}"),
            Slot::WaitingFor(request, _, receiver) => format!("{subject}|waiting|{request}|{receiver}"),
            Slot::Exit(at) => format!("{subject}|exit|{at}"),
            Slot::LoopLimit(receiver) => format!("{subject}|loop|{receiver}"),
        }
    }
}

/// The session a flight ([`Slot::flight`]) is about.
pub(super) fn flight_subject(flight: &str) -> Option<&str> {
    flight.split_once('|').map(|(subject, _)| subject)
}

/// A receipt not yet handed over to everyone, as kept on disk until it is.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Sending {
    pub(super) slot: Slot,
    pub(super) notice: Notice,
    pub(super) receivers: Vec<String>,
}

/// Why one receipt did not reach one receiver.
enum Failure {
    /// Worth trying again: rate limited, busy, not there yet, a failed send,
    /// the server going down.
    Transient(String),
    /// Never going to work: archived, a chat, an external session, not a ref.
    Permanent(String),
}

pub(super) fn receivers_of(found: &[Watcher], event: StatusEvent) -> Vec<String> {
    found.iter().filter(|w| w.events.contains(&event)).map(|w| w.receiver.clone()).collect()
}

/// Send one state's receipt to `receivers`, as what drove it allows: never back
/// to a session whose receipt the turn took, and, past the depth limit, a
/// `loop_limit` notice once per chain instead.
pub(super) async fn send_receipts(drive: &Arc<Drive>, slot: Slot, mut notice: Notice, receivers: Vec<String>, drove: &Drove) {
    let receivers: Vec<String> = receivers.into_iter().filter(|receiver| !drove.receipts_from.contains(receiver)).collect();
    let depth = drove.depth.saturating_add(1);
    if let Some(max) = drive.agent_status.settings().max_depth.filter(|max| depth > *max) {
        for receiver in &receivers {
            StatusDelivery(drive).loop_limit(&notice, receiver, max).await;
        }
        settle(drive, &slot, &notice.subject);
        return;
    }
    notice.depth = depth;
    dispatch(drive, slot, notice, receivers).await;
}

/// Hand `notice` to every receiver, retrying the transient failures on
/// [`super::RETRY_AFTER`] in a task of its own, and write the state's key once every
/// receiver is settled: handed over, refused for good, or out of retries.
///
/// What is still to hand over is kept on disk from the first try
/// ([`AGENT_STATUS_PENDING`]) until it is settled, so a restart — or a
/// shutdown that stops the retries — leaves it for [`super::restore`] to send.
pub(super) async fn dispatch(drive: &Arc<Drive>, slot: Slot, notice: Notice, receivers: Vec<String>) {
    if receivers.is_empty() {
        settle(drive, &slot, &notice.subject);
        return;
    }
    let flight = slot.flight(&notice.subject);
    if !drive.agent_status.tracker().in_flight.insert(flight.clone()) {
        return;
    }
    let mut sending = Sending { slot, notice, receivers };
    StatusDelivery(drive).persist_sending(&flight, &sending);
    if drive.agent_status.stopping() {
        drive.agent_status.tracker().in_flight.remove(&flight);
        return;
    }
    let mut pending = Vec::new();
    for receiver in std::mem::take(&mut sending.receivers) {
        if let Err(receiver) = StatusDelivery(drive).try_deliver(receiver, &sending.notice).await {
            pending.push(receiver);
        }
    }
    if pending.is_empty() {
        StatusDelivery(drive).finish_sending(&flight, &sending);
        return;
    }
    sending.receivers = pending;
    StatusDelivery(drive).persist_sending(&flight, &sending);
    let retry_after = drive.agent_status.settings().retry_after;
    let cancel = drive.agent_status.cancel.get().cloned().unwrap_or_default();
    let weak = Arc::downgrade(drive);
    tokio::spawn(async move {
        for delay in retry_after {
            tokio::select! {
                // Left on disk, as it stands, for the next start.
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            let Some(drive) = weak.upgrade() else { return };
            let mut still = Vec::new();
            for receiver in std::mem::take(&mut sending.receivers) {
                if let Err(receiver) = StatusDelivery(&drive).try_deliver(receiver, &sending.notice).await {
                    still.push(receiver);
                }
            }
            if still.is_empty() {
                StatusDelivery(&drive).finish_sending(&flight, &sending);
                return;
            }
            sending.receivers = still;
            StatusDelivery(&drive).persist_sending(&flight, &sending);
        }
        let Some(drive) = weak.upgrade() else { return };
        tracing::warn!(
            subject = %sending.notice.subject,
            receivers = ?sending.receivers,
            event = sending.notice.event.as_str(),
            "agents: gave up on a status receipt after its retries"
        );
        StatusDelivery(&drive).finish_sending(&flight, &sending);
    });
}

/// Write the state's key, never over a newer one.
pub(super) fn settle(drive: &Drive, slot: &Slot, subject: &str) {
    match slot {
        Slot::Turn(key, at) => WatchStore(&drive.paths).update_last(subject, |last| {
            if *at >= last.turn_at {
                last.turn = Some(key.clone());
                last.turn_at = *at;
            }
        }),
        Slot::Waiting(request, at) => WatchStore(&drive.paths).update_last(subject, |last| {
            last.record_waiting_all(request, *at);
        }),
        Slot::WaitingFor(request, at, receiver) => WatchStore(&drive.paths).update_last(subject, |last| {
            last.record_waiting_receiver(request, *at, receiver);
        }),
        Slot::Sent(_) | Slot::Exit(_) | Slot::LoopLimit(_) => {}
    }
}

/// Context borrowing a [`Drive`] for status receipt persistence, loop-limit handling, and delivery helpers.
#[derive(Clone, Copy)]
struct StatusDelivery<'a>(&'a Arc<Drive>);

impl StatusDelivery<'_> {
    fn persist_sending(&self, flight: &str, sending: &Sending) {
        let drive = self.0;
        if let Ok(encoded) = serde_json::to_string(sending) {
            store::db(&drive.paths).kv_set(AGENT_STATUS_PENDING, &format!("{SEND_PREFIX}{flight}"), &encoded);
        }
    }

    fn forget_sending(&self, flight: &str) {
        let drive = self.0;
        store::db(&drive.paths).kv_remove(AGENT_STATUS_PENDING, &format!("{SEND_PREFIX}{flight}"));
    }

    /// The chain reached `max` at `receiver`: tell it once, for the chain.
    async fn loop_limit(&self, about: &Notice, receiver: &str, max: u32) {
        let drive = self.0;
        {
            let mut tracker = drive.agent_status.tracker();
            let track = tracker.sessions.entry(receiver.to_string()).or_default();
            let now = Instant::now();
            if track.loop_limited.is_some_and(|at| now.saturating_duration_since(at) < DEPTH_FADES_AFTER) {
                return;
            }
            track.loop_limited = Some(now);
        }
        store::record_audit(
            &drive.paths,
            &AuditAction {
                caller_ref: STATUS_SENDER,
                action: "status_loop_limit",
                target_ref: Some(receiver),
                request_id: None,
                summary: &format!("stopped passing {} receipts about {} at depth {max}", about.event.as_str(), about.subject),
                reason: None,
                content: &about.subject,
            },
        );
        let notice = Notice {
            event: StatusEvent::LoopLimit,
            subject: about.subject.clone(),
            name: about.name.clone(),
            status: "loop_limit".to_string(),
            error_kind: None,
            detail: None,
            last: None,
            last_truncated: false,
            background: 0,
            rotation: None,
            request_id: None,
            loop_limit: Some(LoopLimited {
                max_depth: max,
                held_back: about.event,
            }),
            since_ms: about.since_ms,
            now: about.now,
            depth: max.saturating_add(1),
            input: InputKind::LoopLimit,
            held: None,
        };
        dispatch(drive, Slot::LoopLimit(receiver.to_string()), notice, vec![receiver.to_string()]).await;
    }

    fn finish_sending(&self, flight: &str, sending: &Sending) {
        let drive = self.0;
        settle(drive, &sending.slot, &sending.notice.subject);
        self.forget_sending(flight);
        drive.agent_status.tracker().in_flight.remove(flight);
    }

    /// One try at one receiver; the receiver back when it is worth another.
    async fn try_deliver(&self, receiver: String, notice: &Notice) -> Result<(), String> {
        match self.deliver(&receiver, notice).await {
            Ok(qid) => {
                tracing::info!(subject = %notice.subject, %receiver, event = notice.event.as_str(), depth = notice.depth, %qid, "agents: sent a status receipt");
                Ok(())
            }
            Err(Failure::Permanent(reason)) => {
                tracing::info!(subject = %notice.subject, %receiver, event = notice.event.as_str(), %reason, "agents: status receipt refused");
                Ok(())
            }
            Err(Failure::Transient(reason)) => {
                tracing::info!(subject = %notice.subject, %receiver, event = notice.event.as_str(), %reason, "agents: status receipt not sent yet");
                Err(receiver)
            }
        }
    }

    /// Hand one receipt to `receiver` the way `send_message` hands a message: the
    /// same eligibility, the receiver's own picks, the same queue. No hop; the
    /// receiver's input record gets it, with its depth, and the receiver now
    /// waits for the subject to settle.
    async fn deliver(&self, receiver: &str, notice: &Notice) -> Result<String, Failure> {
        let drive = self.0;
        if drive.agent_status.stopping() {
            return Err(Failure::Transient("the server is shutting down".to_string()));
        }
        let parsed = AgentsCaller::parse(receiver).ok_or_else(|| Failure::Permanent("not a session ref".to_string()))?;
        let (source, id) = (parsed.source(), parsed.id());
        if receiver == notice.subject {
            return Err(Failure::Permanent("a session is never told about itself".to_string()));
        }
        if drive.transcripts.is_archived(&drive.paths, source, id).await {
            return Err(Failure::Permanent("the receiver is archived".to_string()));
        }
        let summary = drive.transcripts.find_summary(&drive.paths, source, id).await;
        let file_path = summary
            .as_ref()
            .filter(|s| !s.file_path.is_empty())
            .map(|s| Path::new(s.file_path.as_str()));
        let cwd = match &summary {
            Some(summary) => {
                if !can_receive(drive, summary) {
                    return Err(Failure::Permanent("the receiver cannot take cross-session messages".to_string()));
                }
                let (can_send, reason) = drive.transcripts.sendability(
                    summary.source,
                    summary.scope,
                    summary.status,
                    drive.providers.is_running(source, id),
                    drive.providers.has_resident(source, id),
                );
                if !can_send {
                    return Err(Failure::Transient(
                        reason.unwrap_or_else(|| "the receiver cannot accept input right now".to_string()),
                    ));
                }
                summary.cwd.0.clone()
            }
            None if drive.providers.has_resident(source, id) => store::get_meta(&drive.paths, source, id).and_then(|m| m.cwd),
            None => return Err(Failure::Transient("the receiver session was not found".to_string())),
        };
        let reservation = drive
            .agents
            .reserve_receipt(&notice.subject, receiver, Instant::now())
            .map_err(|_| Failure::Transient("rate limited".to_string()))?;
        let qid = uuid::Uuid::new_v4().to_string();
        let text = notice.render(&qid, notice.now.max(now_ms()));
        let mut options = bus_send_options(drive, source, id, file_path).await;
        options.message_id = Some(qid.clone());
        // On record before it is handed over, so a turn that takes it at once
        // finds it there; taken back if it is refused.
        let token = {
            let mut tracker = drive.agent_status.tracker();
            tracker.link(receiver, &notice.subject);
            tracker.note_input(receiver, Some(&qid), notice.input, Some(&notice.subject), notice.depth)
        };
        match drive.providers.send_to_session(source, id, cwd.as_deref(), &text, &options).await {
            Ok(_) => reservation.commit(),
            Err(error) => {
                reservation.rollback();
                drive.agent_status.tracker().forget_token(receiver, token);
                return Err(Failure::Transient(error.client_message("delivery failed")));
            }
        }
        store::record_audit(
            &drive.paths,
            &AuditAction {
                caller_ref: STATUS_SENDER,
                action: "status_receipt",
                target_ref: Some(receiver),
                request_id: Some(&qid),
                summary: &format!("{} receipt about {} (depth {})", notice.event.as_str(), notice.subject, notice.depth),
                reason: None,
                content: &text,
            },
        );
        Ok(qid)
    }
}

// ------------------------------------------------------------------ the receipt

/// What a receipt says about its session.
pub(super) struct Facts {
    /// `@agentName`, else the title, on one line.
    pub(super) name: Option<String>,
    /// The first line of the last thing it said, clipped, and whether that
    /// cut anything ([`first_line`]).
    pub(super) last: Option<(String, bool)>,
    /// Its transcript's length, which every turn moves.
    pub(super) length: Option<u64>,
}

impl Facts {
    pub(super) async fn read(drive: &Drive, source: Source, id: &str) -> Facts {
        let summary = drive.transcripts.find_summary(&drive.paths, source, id).await;
        let meta = store::get_meta(&drive.paths, source, id);
        let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, id);
        let last = match &summary {
            Some(summary) => drive
                .transcripts
                .read_echo(source, Path::new(&summary.file_path))
                .await
                .map(|echo| first_line(&echo.text))
                .filter(|(line, _)| !line.is_empty()),
            None => None,
        };
        Facts {
            name: display_name(summary.as_ref(), meta.as_ref(), stored_names.as_ref()),
            last,
            length: summary.map(|s| s.size_bytes),
        }
    }
}

fn display_name(
    summary: Option<&SessionSummary>,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> Option<String> {
    let agent = stored_names
        .and_then(|names| names.primary())
        .map(str::to_owned)
        .or_else(|| meta.and_then(|m| m.agent_name.clone()))
        .or_else(|| summary.and_then(|s| s.agent_name.clone()))
        .map(|name| one_line(&name, NAME_CHARS))
        .filter(|name| !name.is_empty());
    if let Some(agent) = agent {
        return Some(format!("@{agent}"));
    }
    summary.map(|s| one_line(&s.title, NAME_CHARS)).filter(|title| !title.is_empty())
}

/// How long a `turn_end` was held, and how many of the sessions it waited for
/// were still at work when the hold cap sent it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) struct HeldFor {
    pub(super) ms: i64,
    pub(super) busy: usize,
    /// Held from before a restart: whether the sessions it waited for have
    /// settled is not known, so it neither says nor counts them.
    #[serde(default)]
    pub(super) restored: bool,
}

/// One receipt, before it is addressed; kept on disk while it is being sent.
///
/// A row written by an earlier version reads back with the fields it lacks
/// at their defaults, and its own extra ones ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Notice {
    pub(super) event: StatusEvent,
    pub(super) subject: String,
    pub(super) name: Option<String>,
    pub(super) status: String,
    pub(super) error_kind: Option<ErrorKind>,
    /// An `error`'s text, or what a `waiting` session is asked, on one line.
    pub(super) detail: Option<String>,
    /// The first line of the last thing the session said, clipped.
    pub(super) last: Option<String>,
    /// Whether [`Notice::last`] was cut: by a line after it, or by the clip.
    #[serde(default)]
    pub(super) last_truncated: bool,
    /// Background tasks the session was still minding as its turn ended.
    #[serde(default)]
    pub(super) background: u32,
    /// What the account rotation decided about the limit an `error` hit,
    /// when it decided and the session did not carry on elsewhere.
    #[serde(default)]
    pub(super) rotation: Option<String>,
    /// The request id of the prompt a `waiting` session is stopped on.
    #[serde(default)]
    pub(super) request_id: Option<String>,
    /// A `loop_limit`'s cap and the receipt it held back.
    #[serde(default)]
    pub(super) loop_limit: Option<LoopLimited>,
    pub(super) since_ms: i64,
    /// When the state was seen, epoch milliseconds.
    pub(super) now: i64,
    /// Its automation depth: what drove the state, plus one.
    pub(super) depth: u32,
    /// What it is to the receiver's input record.
    pub(super) input: InputKind,
    /// Set when the hold cap sent a held `turn_end`.
    pub(super) held: Option<HeldFor>,
}

/// What a `loop_limit` notice says it stopped.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) struct LoopLimited {
    /// `[agents] status_receipt_max_depth`.
    pub(super) max_depth: u32,
    /// The event of the receipt that was not delivered.
    pub(super) held_back: StatusEvent,
}

impl Notice {
    /// A receipt about `subject`'s `event`, in a state since `since_ms` and
    /// seen at `now`, with what was read of it; nothing else said yet.
    pub(super) fn new(event: StatusEvent, subject: &str, facts: Facts, since_ms: i64, now: i64) -> Notice {
        let (last, last_truncated) = facts.last.map_or((None, false), |(line, cut)| (Some(line), cut));
        Notice {
            event,
            subject: subject.to_string(),
            name: facts.name,
            status: String::new(),
            error_kind: None,
            detail: None,
            last,
            last_truncated,
            background: 0,
            rotation: None,
            request_id: None,
            loop_limit: None,
            since_ms,
            now,
            depth: 0,
            input: InputKind::Receipt,
            held: None,
        }
    }

    /// The envelope, `send_message`'s from Droppen rather than a session, and
    /// one `<status-receipt>` in it.
    ///
    /// The envelope's attributes are stable, in name and order: `from` is
    /// always `droppen` (never a `<source>/<id>`, so nothing replies to it),
    /// `kind="status"`, `event`, `subject`, `subject-name`, `status`, `error`
    /// for an error, `since` (the state's start), `sent` (when it was handed
    /// over), `id` (the delivery's own), `depth` (its automation depth), and,
    /// for a `turn_end` the hold cap sent or a restart restored, `held` and
    /// `busy-children`. There is no `hop`: a receipt is no hop of anyone's.
    ///
    /// The body says only what a receiver acts on, each element only when it
    /// has something to say: the session, its state and for how long, why a
    /// `turn_end` was held, what a waiting session is asked, an error's kind
    /// and text, the rotation's decision, a `loop_limit`'s cap, and the first
    /// line of what the session last said. What the receipt is and how to
    /// answer it is in the `droppen-agents` tool descriptions, not repeated
    /// here. Everything a session wrote is escaped, its control characters
    /// but a tab are spaces, and lookalikes of the envelope's tag, the
    /// receipt's and its children's are neutralized in it ([`xml`]).
    pub(super) fn render(&self, id: &str, sent: i64) -> String {
        let mut attrs = format!(
            "from=\"{STATUS_SENDER}\" from-name=\"Droppen\" kind=\"status\" event=\"{}\" subject=\"{}\"",
            self.event.as_str(),
            escape_attr(&self.subject)
        );
        if let Some(name) = &self.name {
            attrs.push_str(&format!(" subject-name=\"{}\"", escape_attr(name)));
        }
        attrs.push_str(&format!(" status=\"{}\"", escape_attr(&self.status)));
        if let Some(kind) = self.error_kind {
            attrs.push_str(&format!(" error=\"{}\"", kind.as_str()));
        }
        let since = iso_ms(self.since_ms);
        attrs.push_str(&format!(
            " since=\"{since}\" sent=\"{}\" id=\"{}\" depth=\"{}\"",
            iso_ms(sent),
            escape_attr(id),
            self.depth
        ));
        match self.held {
            Some(held) if held.restored => attrs.push_str(" held=\"restored\""),
            Some(held) => attrs.push_str(&format!(" held=\"{}\" busy-children=\"{}\"", short_duration(held.ms), held.busy)),
            None => {}
        }

        let mut body = String::from("<status-receipt>\n");
        body.push_str(&format!("<session ref=\"{}\"", xml(&self.subject)));
        if let Some(name) = &self.name {
            body.push_str(&format!(" name=\"{}\"", xml(name)));
        }
        body.push_str("/>\n");
        body.push_str(&format!(
            "<state event=\"{}\" status=\"{}\" for=\"{}\"",
            self.event.as_str(),
            xml(&self.status),
            short_duration(sent.saturating_sub(self.since_ms))
        ));
        if self.background > 0 {
            body.push_str(&format!(" background=\"{}\"", self.background));
        }
        body.push_str("/>\n");
        match self.held {
            Some(held) if held.restored => body.push_str("<held reason=\"restored\"/>\n"),
            Some(held) => body.push_str(&format!(
                "<held reason=\"hold_cap\" for=\"{}\" busy-children=\"{}\"/>\n",
                short_duration(held.ms),
                held.busy
            )),
            None => {}
        }
        if self.event == StatusEvent::Waiting {
            let kind = if self.status == "waiting_question" { "question" } else { "permission" };
            body.push_str(&format!("<waiting-on kind=\"{kind}\""));
            if let Some(request) = &self.request_id {
                body.push_str(&format!(" request-id=\"{}\"", xml(request)));
            }
            body.push_str(&format!(">{}</waiting-on>\n", xml(self.detail.as_deref().unwrap_or_default())));
        }
        if let Some(kind) = self.error_kind {
            match self.detail.as_deref().filter(|detail| !detail.is_empty()) {
                Some(detail) => body.push_str(&format!("<error kind=\"{}\">{}</error>\n", kind.as_str(), xml(detail))),
                None => body.push_str(&format!("<error kind=\"{}\"/>\n", kind.as_str())),
            }
        }
        if let Some(rotation) = &self.rotation {
            body.push_str(&format!("<note>{}</note>\n", xml(rotation)));
        }
        if let Some(limited) = self.loop_limit {
            body.push_str(&format!(
                "<loop-limit max-depth=\"{}\" held-back=\"{}\"/>\n",
                limited.max_depth,
                limited.held_back.as_str()
            ));
        }
        if matches!(self.event, StatusEvent::TurnEnd | StatusEvent::Exit) {
            if let Some(last) = self.last.as_deref().filter(|last| !last.is_empty()) {
                body.push_str(&format!("<last-line truncated=\"{}\">{}</last-line>\n", self.last_truncated, xml(last)));
            }
        }
        body.push_str("</status-receipt>");
        format!("<cross-session-message {attrs}>\n\n{body}\n</cross-session-message>")
    }
}

/// `raw`, written by a session, as an attribute value or element text in a
/// receipt: on one line, with no control character but a tab (which strict
/// XML refuses), escaped, and with any lookalike of the envelope's, the
/// receipt's or one of its children's tags neutralized
/// ([`neutralize_receipt_text`]).
fn xml(raw: &str) -> String {
    let plain: String = raw.chars().map(|c| if c < ' ' && c != '\t' { ' ' } else { c }).collect();
    neutralize_receipt_text(&escape_attr(&plain))
}

/// The first line of `text`, its whitespace and control characters collapsed
/// and clipped to [`LAST_LINE_CHARS`], and whether that cut anything: a line
/// after it with something on it, or the clip.
pub(super) fn first_line(text: &str) -> (String, bool) {
    let text = text.trim();
    let (line, more) = match text.split_once('\n') {
        Some((line, rest)) => (line, !rest.trim().is_empty()),
        None => (text, false),
    };
    let plain: String = line.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let flat = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = flat.chars().take(LAST_LINE_CHARS).collect();
    let cut = clipped.chars().count() < flat.chars().count();
    (clipped, more || cut)
}

/// `ms` as `5m`, `90s`, `1h05m`.
pub(super) fn short_duration(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60),
    }
}

/// `text` as one line of at most `max` characters.
pub(super) fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

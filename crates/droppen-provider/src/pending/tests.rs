use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use droppen_instance::db::scope;
use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::Source;
use futures_util::future::BoxFuture;

use crate::host::{DriverStatesBuilder, ProviderRuns, RunHost};
use crate::pending::{build_preview, format_recovery_message, recover, PendingMessage};
use crate::receipts::{Claim, Kind, StoredReceipt, KEEP_FOR_MS};
use crate::testing::injection_registry;

struct RecordingRuns {
    source: Source,
    host: Arc<RunHost>,
    write_ok: AtomicBool,
    recorded: Mutex<Vec<(String, String)>>,
}

impl RecordingRuns {
    fn new(source: Source, host: Arc<RunHost>) -> Arc<Self> {
        Arc::new(Self {
            source,
            host,
            write_ok: AtomicBool::new(true),
            recorded: Mutex::new(Vec::new()),
        })
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.recorded.lock().expect("recorded").clone()
    }
}

impl ProviderRuns for RecordingRuns {
    fn source(&self) -> Source {
        self.source
    }

    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }

    fn add_to(&self, _states: &mut DriverStatesBuilder) {}

    fn cli_name(&self) -> &'static str {
        "stub"
    }

    fn record_lost_messages<'a>(&'a self, session_id: &'a str, message: &'a str) -> BoxFuture<'a, bool> {
        if !self.write_ok.load(Ordering::Acquire) {
            return Box::pin(std::future::ready(false));
        }
        let entry = (session_id.to_owned(), message.to_owned());
        self.recorded.lock().expect("recorded").push(entry);
        Box::pin(std::future::ready(true))
    }
}

fn claim_receipt(host: &RunHost, client_id: &str, source: Source, session: &str) -> String {
    let now = crate::receipts::now_ms();
    let qid = match host
        .receipts()
        .claim(client_id, Kind::Message, source, Some(session), now)
        .expect("claim")
    {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    };
    host.receipts()
        .complete(client_id, r#"{"accepted":true,"queued":true}"#, Some(session), now);
    qid
}

fn claim_pending(host: &RunHost, client_id: &str, source: Source, session: &str) -> String {
    let now = crate::receipts::now_ms();
    match host
        .receipts()
        .claim(client_id, Kind::Message, source, Some(session), now)
        .expect("claim")
    {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    }
}

#[test]
fn pending_store_records_clips_marks_taken_and_settles_via_note_receipt() {
    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let long = "汉".repeat(250);

    host.note_waiting(Source::Acp, "s1", "q1", &long);
    let rows = host.pending().all();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "q1");
    assert_eq!(rows[0].1.source, Source::Acp);
    assert_eq!(rows[0].1.session_id, "s1");
    assert_eq!(rows[0].1.preview.chars().count(), 200);
    assert!(rows[0].1.preview.ends_with('…'));
    assert!(!rows[0].1.taken);

    // Re-recording the same qid preserves the original timestamp and taken state.
    let first_ts = rows[0].1.received_ms;
    host.pending().mark_taken("q1");
    host.note_waiting(Source::Acp, "s1", "q1", "overwrite attempt");
    let updated = host.pending().all();
    assert_eq!(updated[0].1.received_ms, first_ts);
    assert!(updated[0].1.taken);
    assert!(updated[0].1.preview.starts_with('汉'));

    // Queued keeps the row; note_sent/note_failed only remove it when `told` is true.
    host.note_receipt(Source::Acp, "s1", "q1", ReceiptStatus::Queued);
    assert_eq!(host.pending().all().len(), 1);
    host.note_sent(Source::Acp, "s1", "q1", false);
    assert_eq!(host.pending().all().len(), 1, "untold sent must keep pending row");
    host.note_sent(Source::Acp, "s1", "q1", true);
    assert!(host.pending().all().is_empty());

    host.note_waiting(Source::Agy, "s2", "q2", "cross-session without receipt");
    host.note_failed(Source::Agy, "s2", "q2", false);
    assert_eq!(host.pending().all().len(), 1, "untold failure must keep pending row");
    host.note_failed(Source::Agy, "s2", "q2", true);
    assert!(host.pending().all().is_empty());
}

#[test]
fn recovery_message_caps_lists_at_five_separates_taken_and_redacts_secrets() {
    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let secret = format!("sk-ant-oat01-{}", "Zq7".repeat(20));
    // 2026-12-31T05:12:00.000Z in epoch ms.
    let ts_ms = droppen_base::time::parse_iso_ms("2026-12-31T05:12:00.000Z").expect("iso");
    let mut items = vec![PendingMessage {
        source: Source::Acp,
        session_id: "s1".into(),
        received_ms: ts_ms,
        preview: build_preview(&host, &format!("preparing\nwith {secret}")),
        taken: true,
    }];
    for i in 1..=7 {
        items.push(PendingMessage {
            source: Source::Acp,
            session_id: "s1".into(),
            received_ms: ts_ms + i as i64,
            preview: format!("waiting item {i}"),
            taken: false,
        });
    }
    let refs: Vec<&PendingMessage> = items.iter().collect();
    let text = format_recovery_message(&refs);
    assert!(
        text.contains("After a restart, Droppen found 1 message that may have already started. Check what was done before sending it again:"),
        "{text}"
    );
    assert!(!text.contains(&secret), "secrets must be redacted from recovery notice: {text}");
    assert!(
        text.contains("After a restart, Droppen found 7 messages that were never sent. Send them again if you still need them:"),
        "{text}"
    );
    assert!(text.contains("- 2026-12-31 05:12 UTC: waiting item 5"), "{text}");
    assert!(!text.contains("waiting item 6"), "{text}");
    assert!(text.contains("...and 2 more messages"), "{text}");
}

#[tokio::test]
async fn recover_preserves_sent_and_pending_prunes_malformed_and_expired_and_keeps_on_write_failure() {
    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let runs = RecordingRuns::new(Source::Acp, host.clone());
    let mut by_source: BTreeMap<Source, Arc<dyn ProviderRuns>> = BTreeMap::new();
    by_source.insert(Source::Acp, runs.clone());

    let c_sent = "11111111-1111-4111-8111-111111111111";
    let q_sent = claim_receipt(&host, c_sent, Source::Acp, "s1");
    host.receipts().mark(&q_sent, ReceiptStatus::Sent, "s1", crate::receipts::now_ms());
    host.note_waiting(Source::Acp, "s1", &q_sent, "already sent");

    let c_wait = "22222222-2222-4222-8222-222222222222";
    let q_wait = claim_receipt(&host, c_wait, Source::Acp, "s1");
    host.note_waiting(Source::Acp, "s1", &q_wait, "queued from web");

    let c_pending = "33333333-3333-4333-8333-333333333333";
    let q_pending = claim_pending(&host, c_pending, Source::Acp, "s1");
    host.note_waiting(Source::Acp, "s1", &q_pending, "unanswered cold web");
    let c_failed = "44444444-4444-4444-8444-444444444444";
    let q_failed = claim_receipt(&host, c_failed, Source::Acp, "s1");
    host.note_waiting(Source::Acp, "s1", &q_failed, "already failed untold");
    host.note_failed(Source::Acp, "s1", &q_failed, false);
    host.note_waiting(Source::Acp, "s1", "q-cross", "queued from peer");

    // Seed malformed rows (bad JSON, unknown source, missing receivedMs) and an expired row.
    let db = droppen_instance::db::at(host.paths.instance_db());
    db.kv_set(scope::PENDING_MESSAGES, "bad-json", "{not valid json");
    db.kv_set(
        scope::PENDING_MESSAGES,
        "bad-source",
        r#"{"source":"futurecli","sessionId":"s1","receivedMs":9999999999999,"preview":"x","taken":false}"#,
    );
    db.kv_set(
        scope::PENDING_MESSAGES,
        "no-time",
        r#"{"source":"acp","sessionId":"s1","preview":"x","taken":false}"#,
    );
    let old = PendingMessage {
        source: Source::Acp,
        session_id: "s1".into(),
        received_ms: droppen_base::time::now_ms() - KEEP_FOR_MS - 1_000,
        preview: "expired message".into(),
        taken: false,
    };
    db.kv_set(scope::PENDING_MESSAGES, "expired-row", &serde_json::to_string(&old).expect("json"));

    let six_days_ago_ms = droppen_base::time::now_ms() - 6 * 24 * 60 * 60 * 1_000;
    let six_days_date =
        droppen_base::time::iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_millis(six_days_ago_ms as u64))[..10].to_owned();
    let recent_old = PendingMessage {
        source: Source::Acp,
        session_id: "s1".into(),
        received_ms: six_days_ago_ms,
        preview: "six days old waiting".into(),
        taken: false,
    };
    db.kv_set(
        scope::PENDING_MESSAGES,
        "six-days-old",
        &serde_json::to_string(&recent_old).expect("json"),
    );

    // First attempt: transcript write fails -> all 6 valid rows (including Sent & 6-day-old) stay; malformed & expired pruned.
    runs.write_ok.store(false, Ordering::Release);
    recover(&host, &by_source).await;
    assert_eq!(db.kv_scope(scope::PENDING_MESSAGES).len(), 6, "all 6 valid rows remain on write failure");
    assert_eq!(host.receipts().stored_status(&q_sent), Some(StoredReceipt::Sent));
    assert_eq!(host.receipts().stored_status(&q_wait), Some(StoredReceipt::Queued));
    assert_eq!(host.receipts().stored_status(&q_pending), Some(StoredReceipt::Pending));
    assert_eq!(host.receipts().stored_status(&q_failed), Some(StoredReceipt::Failed));
    assert!(runs.notices().is_empty());

    // Second attempt: transcript write succeeds -> notice written, Sent listed as taken without changing receipt,
    // queued->failed, pending untouched, all rows gone.
    runs.write_ok.store(true, Ordering::Release);
    recover(&host, &by_source).await;
    assert!(
        db.kv_scope(scope::PENDING_MESSAGES).is_empty(),
        "all rows cleared after successful recovery"
    );
    assert_eq!(host.receipts().stored_status(&q_sent), Some(StoredReceipt::Sent));
    assert_eq!(host.receipts().stored_status(&q_wait), Some(StoredReceipt::Failed));
    assert_eq!(host.receipts().stored_status(&q_failed), Some(StoredReceipt::Failed));
    assert_eq!(
        host.receipts().stored_status(&q_pending),
        Some(StoredReceipt::Pending),
        "unanswered pending receipt must stay pending so same-id retry runs"
    );

    let notices = runs.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "s1");
    assert!(
        notices[0]
            .1
            .contains("After a restart, Droppen found 1 message that may have already started"),
        "{}",
        notices[0].1
    );
    assert!(notices[0].1.contains("already sent"), "{}", notices[0].1);
    assert!(
        notices[0].1.contains("After a restart, Droppen found 5 messages that were never sent"),
        "{}",
        notices[0].1
    );
    assert!(
        notices[0].1.contains(&format!("- {six_days_date} ")) && notices[0].1.contains("UTC: six days old waiting"),
        "6-day-old row must carry its original UTC date ({six_days_date}): {}",
        notices[0].1
    );
    assert!(notices[0].1.contains("queued from web"), "{}", notices[0].1);
    assert!(notices[0].1.contains("unanswered cold web"), "{}", notices[0].1);
    assert!(notices[0].1.contains("already failed untold"), "{}", notices[0].1);
    assert!(notices[0].1.contains("queued from peer"), "{}", notices[0].1);
    assert!(!notices[0].1.contains("expired message"), "{}", notices[0].1);
}

struct StubModels;

impl crate::models::Models for StubModels {
    fn list<'a>(&'a self, _query: &'a crate::models::ModelsQuery) -> BoxFuture<'a, Result<crate::models::ModelList, String>> {
        Box::pin(std::future::ready(Err("stub".into())))
    }
}

struct PanicProvider {
    runs: Arc<RecordingRuns>,
    models: StubModels,
}

impl crate::registry::Run for PanicProvider {
    fn send<'a>(&'a self, _gate: &'a crate::SpawnGate, _to: crate::SendTo<'a>) -> BoxFuture<'a, Result<crate::Sent, crate::InjectError>> {
        Box::pin(async { panic!("boom inside send") })
    }

    fn start<'a>(&'a self, _gate: &'a crate::SpawnGate, _at: crate::StartAt<'a>) -> BoxFuture<'a, Result<String, crate::InjectError>> {
        Box::pin(std::future::ready(Err(crate::InjectError::Internal("unused".into()))))
    }

    fn injection(&self, _id: &str) -> Option<droppen_sessions::Injection> {
        None
    }

    fn resident(&self, _id: &str) -> Option<crate::ResidentState> {
        None
    }

    fn schedule_busy(&self, _id: &str) -> Option<&'static str> {
        None
    }

    fn drop_queued<'a>(&'a self, _id: &'a str, _qid: &'a str) -> BoxFuture<'a, crate::QueueOutcome> {
        Box::pin(std::future::ready(crate::QueueOutcome::Unknown))
    }

    fn steer_queued<'a>(&'a self, _id: &'a str, _qid: &'a str) -> BoxFuture<'a, crate::QueueOutcome> {
        Box::pin(std::future::ready(crate::QueueOutcome::Unknown))
    }

    fn interrupt(&self, _id: &str) -> bool {
        false
    }

    fn archive<'a>(&'a self, _gate: &'a crate::SpawnGate, _id: &'a str) -> BoxFuture<'a, Result<crate::ArchiveCleanup, String>> {
        Box::pin(std::future::ready(Err("unused".into())))
    }
}

impl crate::Provider for PanicProvider {
    fn source(&self) -> Source {
        Source::Acp
    }

    fn capabilities(&self) -> crate::Capabilities {
        crate::Capabilities::default()
    }

    fn run(&self) -> &dyn crate::Run {
        self
    }

    fn runs(&self) -> Arc<dyn ProviderRuns> {
        self.runs.clone()
    }

    fn models(&self) -> &dyn crate::models::Models {
        &self.models
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn tracks_pending_messages(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn send_to_session_rethrows_panic_and_keeps_pending_row() {
    let home = tempfile::tempdir().expect("tempdir");
    let injections = injection_registry(home.path());
    let registry = crate::ProviderRegistry::new(injections.clone(), |reg, inj| {
        let runs = RecordingRuns::new(Source::Acp, inj.host.clone());
        reg.register(Arc::new(PanicProvider { runs, models: StubModels }));
    });
    let reg = registry.clone();
    let handle = tokio::spawn(async move {
        reg.send_to_session(
            Source::Acp,
            "s-panic",
            None,
            "panic payload",
            &crate::SendOptions {
                message_id: Some("q-panic".into()),
                ..crate::SendOptions::default()
            },
        )
        .await
    });
    let err = handle.await.expect_err("send_to_session must propagate task panic via resume_unwind");
    assert!(err.is_panic(), "expected panic join error, got: {err:?}");
    let payload = err.into_panic();
    let msg = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("");
    assert!(msg.contains("boom inside send"), "unexpected panic message: {msg:?}");
    let rows = injections.host.pending().all();
    assert_eq!(rows.len(), 1, "panic must leave pending row intact: {rows:?}");
    assert_eq!(rows[0].0, "q-panic");
}

#[tokio::test]
async fn note_waiting_redacts_opaque_secret_across_clip_boundary_and_strips_envelopes() {
    use droppen_accounts::store::{AccountProvider, Credential};
    use droppen_base::env_block::parse_env_block;

    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let runs = RecordingRuns::new(Source::Acp, host.clone());
    let mut by_source: BTreeMap<Source, Arc<dyn ProviderRuns>> = BTreeMap::new();
    by_source.insert(Source::Acp, runs.clone());

    // Synthesize a 36-char opaque stored credential at runtime (no `sk-`
    // prefix, distinct 8-char slices) so gitleaks does not flag a literal.
    let secret: String = (0u8..36)
        .map(|i| match i % 3 {
            0 => (b'A' + (i * 5) % 26) as char,
            1 => (b'a' + (i * 7) % 26) as char,
            _ => (b'0' + (i * 3) % 10) as char,
        })
        .collect();
    assert_eq!(secret.len(), 36);
    host.accounts
        .create(
            "OpaqueGateway",
            AccountProvider::Claude,
            Credential::Env(parse_env_block(&format!("ANTHROPIC_AUTH_TOKEN={secret}")).expect("env block")),
        )
        .await
        .expect("create account");

    // 1. Secret straddling the 200-char clip boundary (starts at offset 181).
    let boundary_msg = format!("{} {secret} trailing words", "a".repeat(180));
    host.note_waiting(Source::Acp, "s-sec", "q-boundary", &boundary_msg);
    // 2. Control: secret in the middle of the message.
    host.note_waiting(Source::Acp, "s-sec", "q-middle", &format!("middle {secret} end"));
    // 3. Long cross-session envelope (>200 chars header) must be stripped to body.
    let long_envelope = format!(
        "<cross-session-message from=\"acp/peer\" from-name=\"{}\" hop=\"1\">\n\nactual peer body\n</cross-session-message>",
        "very-long-session-name-".repeat(12)
    );
    host.note_waiting(Source::Acp, "s-env", "q-env", &long_envelope);
    // 4. Ordinary plain text and an unclosed envelope stay intact.
    host.note_waiting(Source::Acp, "s-env", "q-plain", "ordinary message text");
    host.note_waiting(
        Source::Acp,
        "s-env",
        "q-unclosed",
        "<cross-session-message from=\"peer\" from-name=\"unclosed\"",
    );

    // Check raw DB rows: no 8-char contiguous slice of the secret may appear anywhere.
    let db = droppen_instance::db::at(host.paths.instance_db());
    let raw_rows = db.kv_scope(scope::PENDING_MESSAGES);
    for (k, raw) in &raw_rows {
        for win in secret.as_bytes().windows(8) {
            let chunk = std::str::from_utf8(win).expect("ascii");
            assert!(!raw.contains(chunk), "raw DB row {k} leaked secret slice {chunk:?}: {raw}");
        }
    }

    recover(&host, &by_source).await;
    let notices = runs.notices();
    let sec_notice = notices.iter().find(|(s, _)| s == "s-sec").map(|(_, n)| n.as_str()).expect("sec notice");
    for win in secret.as_bytes().windows(8) {
        let chunk = std::str::from_utf8(win).expect("ascii");
        assert!(!sec_notice.contains(chunk), "recovery notice leaked secret slice {chunk:?}: {sec_notice}");
    }
    assert!(sec_notice.contains("[redacted]"), "{sec_notice}");

    let env_notice = notices.iter().find(|(s, _)| s == "s-env").map(|(_, n)| n.as_str()).expect("env notice");
    assert!(env_notice.contains("UTC: actual peer body"), "{env_notice}");
    assert!(env_notice.contains("UTC: ordinary message text"), "{env_notice}");
    assert!(
        env_notice.contains("UTC: <cross-session-message from=\"peer\" from-name=\"unclosed\""),
        "{env_notice}"
    );
    assert!(
        !env_notice.contains("very-long-session-name-"),
        "closed envelope header must be stripped: {env_notice}"
    );
}

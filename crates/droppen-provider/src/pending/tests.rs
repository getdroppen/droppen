use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use droppen_instance::db::scope;
use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::Source;
use futures_util::future::BoxFuture;

use crate::host::{DriverStatesBuilder, ProviderRuns, RunHost};
use crate::pending::{format_recovery_message, recover, PendingMessage};
use crate::receipts::{Claim, Kind};
use crate::testing::injection_registry;

struct RecordingRuns {
    source: Source,
    host: Arc<RunHost>,
    recorded: Mutex<Vec<(String, String)>>,
}

impl RecordingRuns {
    fn new(source: Source, host: Arc<RunHost>) -> Arc<Self> {
        Arc::new(Self {
            source,
            host,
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

    fn record_lost_messages<'a>(&'a self, session_id: &'a str, message: &'a str) -> BoxFuture<'a, ()> {
        let entry = (session_id.to_owned(), message.to_owned());
        self.recorded.lock().expect("recorded").push(entry);
        Box::pin(std::future::ready(()))
    }
}

fn claim_receipt(host: &RunHost, client_id: &str, source: Source, session: &str) -> String {
    let now = crate::receipts::now_ms();
    let qid = match host.receipts().claim(client_id, Kind::Message, source, Some(session), now).expect("claim") {
        Claim::Owned { qid } => qid,
        other => panic!("expected owned claim, got {other:?}"),
    };
    host.receipts().complete(client_id, r#"{"accepted":true,"queued":true}"#, Some(session), now);
    qid
}

#[test]
fn pending_store_records_clips_marks_taken_and_settles_via_note_receipt() {
    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let long = "汉".repeat(250);

    host.pending().record("q1", Source::Acp, "s1", &long);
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
    host.pending().record("q1", Source::Acp, "s1", "overwrite attempt");
    let updated = host.pending().all();
    assert_eq!(updated[0].1.received_ms, first_ts);
    assert!(updated[0].1.taken);
    assert!(updated[0].1.preview.starts_with('汉'));

    // Queued keeps the row; Sent and Failed both remove it via note_receipt.
    host.note_receipt(Source::Acp, "s1", "q1", ReceiptStatus::Queued);
    assert_eq!(host.pending().all().len(), 1);
    host.note_receipt(Source::Acp, "s1", "q1", ReceiptStatus::Sent);
    assert!(host.pending().all().is_empty());

    host.pending().record("q2", Source::Agy, "s2", "cross-session without receipt");
    host.note_receipt(Source::Agy, "s2", "q2", ReceiptStatus::Failed);
    assert!(host.pending().all().is_empty());
}

#[test]
fn recovery_message_caps_lists_at_five_and_separates_taken_from_waiting() {
    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let mut items = vec![(
        "q0".to_string(),
        PendingMessage {
            source: Source::Acp,
            session_id: "s1".into(),
            received_ms: 1,
            preview: "preparing\nwith newline".into(),
            taken: true,
        },
    )];
    for i in 1..=7 {
        items.push((
            format!("q{i}"),
            PendingMessage {
                source: Source::Acp,
                session_id: "s1".into(),
                received_ms: 1 + i as i64,
                preview: format!("waiting item {i}"),
                taken: false,
            },
        ));
    }
    let text = format_recovery_message(&host, &items);
    assert!(text.contains("preparing a message to send. It may have already started"), "{text}");
    assert!(text.contains("- preparing with newline"), "{text}");
    assert!(text.contains("before 7 waiting messages were sent"), "{text}");
    assert!(text.contains("- waiting item 5"), "{text}");
    assert!(!text.contains("waiting item 6"), "{text}");
    assert!(text.contains("...and 2 more messages"), "{text}");
}

#[tokio::test]
async fn recover_preserves_sent_receipts_skips_malformed_and_fails_receipt_and_no_receipt() {
    let home = tempfile::tempdir().expect("tempdir");
    let host = injection_registry(home.path()).host.clone();
    let runs = RecordingRuns::new(Source::Acp, host.clone());
    let mut by_source: BTreeMap<Source, Arc<dyn ProviderRuns>> = BTreeMap::new();
    by_source.insert(Source::Acp, runs.clone());

    let c_sent = "11111111-1111-4111-8111-111111111111";
    let q_sent = claim_receipt(&host, c_sent, Source::Acp, "s1");
    host.receipts().mark(&q_sent, ReceiptStatus::Sent, "s1", crate::receipts::now_ms());
    host.pending().record(&q_sent, Source::Acp, "s1", "already sent");

    let c_wait = "22222222-2222-4222-8222-222222222222";
    let q_wait = claim_receipt(&host, c_wait, Source::Acp, "s1");
    host.pending().record(&q_wait, Source::Acp, "s1", "queued from web");
    host.pending().record("q-cross", Source::Acp, "s1", "queued from peer");

    // Seed a malformed row directly into the kv scope to verify boot never fails.
    droppen_instance::db::at(host.paths.instance_db()).kv_set(scope::PENDING_MESSAGES, "bad-row", "{not valid json");

    recover(&host, &by_source).await;

    assert!(host.pending().all().is_empty(), "valid rows are cleared");
    let lookup = host
        .receipts()
        .lookup(Source::Acp, "s1", &[c_sent.into(), c_wait.into()], crate::receipts::now_ms())
        .expect("lookup");
    let by_id: BTreeMap<_, _> = lookup.receipts.into_iter().map(|r| (r.client_message_id, r.status)).collect();
    assert_eq!(by_id.get(c_sent), Some(&ReceiptStatus::Sent), "sent receipt must not become failed");
    assert_eq!(by_id.get(c_wait), Some(&ReceiptStatus::Failed), "waiting receipt must become failed");

    let notices = runs.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "s1");
    assert!(notices[0].1.contains("before 2 waiting messages were sent"), "{}", notices[0].1);
    assert!(notices[0].1.contains("queued from web"), "{}", notices[0].1);
    assert!(notices[0].1.contains("queued from peer"), "{}", notices[0].1);
    assert!(!notices[0].1.contains("already sent"), "{}", notices[0].1);
}

//! Steering a turn: a queued message sent into the turn in flight, on a
//! stand-in agy that answers in the order the real one was recorded to
//! (`steer/fake_agy.py`).

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
use droppen_provider::common::ResidentState;
use droppen_provider::receipts::StoredReceipt;
use droppen_provider::testing::TurnAlerts;
use droppen_provider::{AccountChoice, Phase, Provider, ProviderRegistry, QueueOutcome, SendOptions};
use droppen_sessions::Source;
use serde_json::Value;

use super::{agy_store, claim_receipt, setup_providers, wait_for};
use crate::driver::steer::takes_prompts_mid_turn;
use crate::Agy;

/// What the answer to a turn's first prompt, come early, must not set off.
mod early_answer;
/// The ways a turn with a steered message in it ends.
mod endings;
/// A steer that meets the end of the turn, a stop, or the end of agy.
mod races;
/// Messages that are not steered, and wait as they did.
mod refused;
/// A turn agy stops on an error with a steered message still to be read.
mod stalled;

/// A home with the stand-in agy on it.
struct Bench {
    providers: Arc<ProviderRegistry>,
    accounts: Arc<AccountsStore>,
    alerts: Arc<TurnAlerts>,
    _bin: crate::testing::AgyBinGuard,
    home: tempfile::TempDir,
}

/// One session on a [`Bench`], in a directory of its own.
struct Live<'a> {
    bench: &'a Bench,
    id: String,
    work: PathBuf,
}

impl Bench {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let bin = home.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::write(bin.join("limited"), "").expect("no login is out of quota");
        let agy = bin.join("agy");
        std::fs::write(&agy, include_str!("steer/fake_agy.py")).expect("write the stand-in agy");
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy);
        let (_paths, accounts, providers, alerts) = setup_providers(home.path(), Duration::from_secs(5));
        Self {
            providers,
            accounts,
            alerts,
            _bin: guard,
            home,
        }
    }

    fn agy(&self) -> &Agy {
        self.providers.provider::<Agy>().expect("agy")
    }

    /// `count` logins, all but the last of them out of quota.
    async fn logins(&self, count: usize) -> Vec<String> {
        let mut ids = Vec::new();
        for at in 0..count {
            let name = format!("Login {at}");
            let account = self.accounts.create(&name, AccountProvider::Agy, Credential::NativeLogin).await.expect("login");
            ids.push(account.id);
        }
        std::fs::write(self.home.path().join("bin/limited"), ids[..count - 1].join(" ")).expect("limited");
        ids
    }

    async fn start(&self, text: &str) -> Live<'_> {
        self.start_with(text, &[], &SendOptions::default()).await
    }

    /// Start a session on `text` with `marks` in its directory, and wait until
    /// agy reads it.
    async fn start_with(&self, text: &str, marks: &[(&str, &str)], options: &SendOptions) -> Live<'_> {
        let work = self.home.path().join(droppen_provider::common::new_uuid());
        std::fs::create_dir_all(&work).expect("work");
        for (name, content) in marks {
            std::fs::write(work.join(name), content).expect("mark");
        }
        let id = self
            .providers
            .start_new_session(Source::Agy, &work.to_string_lossy(), text, options)
            .await
            .expect("started");
        let live = Live { bench: self, id, work };
        let first = format!("({})", text.split_whitespace().next().unwrap_or_default());
        wait_for("agy at work on the first message", || live.said().contains(&first)).await;
        live
    }
}

/// `options` on `account`.
fn on_account(account: &str) -> SendOptions {
    SendOptions {
        account: AccountChoice::Account(account.to_owned()),
        ..SendOptions::default()
    }
}

impl Live<'_> {
    fn mark(&self, name: &str) {
        self.mark_with(name, "1");
    }

    fn mark_with(&self, name: &str, content: &str) {
        std::fs::write(self.work.join(name), content).expect("mark");
    }

    fn resident(&self) -> Option<ResidentState> {
        self.bench.agy().run().resident(&self.id)
    }

    /// Send `text` as a client's message: it waits behind the turn. Its id.
    async fn queue(&self, text: &str) -> String {
        self.queue_with(text, SendOptions::default()).await
    }

    async fn queue_with(&self, text: &str, options: SendOptions) -> String {
        let client = droppen_provider::common::new_uuid();
        let qid = claim_receipt(&self.bench.providers, &client, Some(&self.id));
        let options = SendOptions {
            message_id: Some(qid.clone()),
            ..options
        };
        let sent = self.bench.providers.send_to_session(Source::Agy, &self.id, None, text, &options).await;
        assert!(sent.expect("sent").queued, "{text}: waits behind the turn");
        qid
    }

    async fn steer(&self, qid: &str) -> QueueOutcome {
        self.bench.agy().run().steer_queued(&self.id, qid).await
    }

    /// Queue `text` and have agy take it into the turn. Its id.
    async fn steered(&self, text: &str) -> String {
        let qid = self.queue(text).await;
        assert_eq!(self.steer(&qid).await, QueueOutcome::Done, "{text}");
        qid
    }

    fn receipt(&self, qid: &str) -> Option<StoredReceipt> {
        self.bench.providers.injections().host.receipts().stored_status(qid)
    }

    /// The messages a restart would report, and whether as begun.
    fn pending(&self) -> Vec<(String, bool)> {
        let pending = self.bench.providers.injections().host.pending().all();
        pending
            .into_iter()
            .filter(|(_, row)| row.session_id == self.id)
            .map(|(_, row)| (row.preview, row.taken))
            .collect()
    }

    /// What this session's agy logged under `cmd`, oldest first.
    fn log(&self, cmd: &str) -> Vec<Value> {
        let log = std::fs::read_to_string(self.bench.home.path().join("bin/agy-log.jsonl")).unwrap_or_default();
        log.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["cmd"] == cmd && entry["session"].as_str() == self.work.file_name().and_then(|name| name.to_str()))
            .collect()
    }

    /// The prompts agy was sent, or the messages its model read.
    fn texts(&self, cmd: &str) -> Vec<String> {
        self.log(cmd).iter().filter_map(|entry| entry["text"].as_str().map(str::to_owned)).collect()
    }

    /// How often the model read `text`.
    fn reads(&self, text: &str) -> usize {
        self.texts("read").iter().filter(|read| *read == text).count()
    }

    /// The session's transcript: every record's type and what it says.
    fn rows(&self) -> Vec<(String, String)> {
        let paths = &self.bench.providers.injections().host.paths;
        let file = agy_store(paths).flat_file(&self.id).expect("transcript");
        let raw = std::fs::read_to_string(file).unwrap_or_default();
        raw.lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a whole record"))
            .map(|row| {
                let said = ["text", "message", "stopReason", "id"].iter().find_map(|key| row[*key].as_str()).unwrap_or_default();
                (row["type"].as_str().unwrap_or_default().to_owned(), said.to_owned())
            })
            .collect()
    }

    /// What the transcript has under `kind`.
    fn rows_of(&self, kind: &str) -> Vec<String> {
        self.rows().into_iter().filter(|(row, _)| row == kind).map(|(_, said)| said).collect()
    }

    /// Everything the agent said, run together.
    fn said(&self) -> String {
        self.rows_of("delta").concat()
    }

    /// How often `text` is in the conversation as the user's.
    fn user_rows(&self, text: &str) -> usize {
        self.rows_of("user").iter().filter(|said| *said == text).count()
    }

    /// How often this session's turn was told to be over.
    fn alerts(&self) -> usize {
        self.bench.alerts.seen().iter().filter(|(_, id, _)| *id == self.id).count()
    }

    fn phase(&self) -> Option<Phase> {
        self.resident().map(|state| state.phase)
    }

    fn at_rest(&self) -> bool {
        self.resident().is_none_or(|state| state.phase == Phase::Idle && state.queued == 0)
    }

    /// Wait until the session is at rest and its driver has nothing left to do
    /// about the turns before: it tells of a turn's end after it shows it.
    async fn until_at_rest(&self) {
        wait_for("the session at rest", || self.at_rest()).await;
        self.bench.agy().run().drop_queued(&self.id, "no such message").await;
    }

    /// `text` went into the turn: read once, in the conversation once, marked
    /// sent, and nothing left to report after a restart.
    fn assert_delivered_once(&self, qid: &str, text: &str) {
        assert_eq!(self.reads(text), 1, "{text}: read once: {:?}", self.texts("read"));
        assert_eq!(self.user_rows(text), 1, "{text}: in the conversation once: {:?}", self.rows());
        assert_eq!(self.receipt(qid), Some(StoredReceipt::Sent), "{text}");
        assert_eq!(self.pending(), [], "{text}: settled");
    }

    async fn close(self) {
        if let Some(handle) = self.bench.agy().agy_runs().handle_for_test(&self.id) {
            handle.shutdown().await;
        }
    }
}

#[test]
fn only_an_agy_known_to_take_a_prompt_mid_turn_is_sent_one() {
    for version in ["1.6.7", "1.6.8", "1.7.0", "1.10.0", "2.0.0"] {
        assert!(takes_prompts_mid_turn(Some(version)), "{version}");
    }
    for version in ["1.6.6", "1.6.7-rc.1", "1.5.30", "0.9.9", "", "1.6", "unknown"] {
        assert!(!takes_prompts_mid_turn(Some(version)), "{version}");
    }
    assert!(!takes_prompts_mid_turn(None));
}

/// A message steered while agy writes: agy ends the first prompt early, writes
/// on, then reads the message. One turn, with the message in it where it came.
#[tokio::test]
async fn a_message_steered_while_agy_writes_is_read_in_the_same_turn() {
    let bench = Bench::new();
    let live = bench.start("say:one wait:go say:two").await;
    let qid = live.steered("turn-left now").await;
    assert_eq!(live.phase(), Some(Phase::Working));
    assert_eq!(live.reads("turn-left now"), 0, "agy reads it after the step it is on");
    assert_eq!(live.receipt(&qid), Some(StoredReceipt::Sent), "taken is sent");
    let queue = live.resident().expect("resident");
    assert_eq!(queue.queued, 0, "out of the queue: {:?}", queue.queued_messages);

    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "turn-left now");
    assert_eq!(live.texts("read"), ["say:one wait:go say:two", "turn-left now"]);
    let rows: Vec<(String, String)> = live
        .rows()
        .into_iter()
        .filter(|(kind, _)| ["user", "assistant", "turn_end"].contains(&kind.as_str()))
        .collect();
    let row = |kind: &str, said: &str| (kind.to_owned(), said.to_owned());
    assert_eq!(
        rows,
        [
            row("user", "say:one wait:go say:two"),
            row("assistant", "(say:one)one"),
            row("user", "turn-left now"),
            row("assistant", "two(turn-left)"),
            row("turn_end", "end_turn"),
        ]
    );
    assert_eq!(live.alerts(), 1);
    live.close().await;
}

/// While a background command keeps the turn open, agy reads the message at
/// once; the command runs on, and its end is the same turn's.
#[tokio::test]
async fn a_message_steered_while_agy_waits_on_a_command_is_read_at_once() {
    let bench = Bench::new();
    let live = bench.start("cmd:build idle:built done:build say:finished").await;
    let qid = live.steered("say:status").await;
    wait_for("agy answers it", || live.said().contains("status")).await;
    assert_eq!(live.rows_of("tool_result"), Vec::<String>::new(), "the command runs on");
    assert_eq!(live.phase(), Some(Phase::Working));

    live.mark("built");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "say:status");
    assert_eq!(live.rows_of("tool_result"), ["build"], "it ended once");
    assert!(live.said().ends_with("finished"), "{}", live.said());
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (1, 1));
    live.close().await;
}

/// Messages steered together go to agy one at a time, in the order they were
/// asked for, each after agy has the one before.
#[tokio::test]
async fn messages_steered_together_are_each_read_once_in_order() {
    let bench = Bench::new();
    let live = bench.start("wait:go").await;
    let texts = ["first", "second", "third"];
    let mut qids = Vec::new();
    for text in texts {
        qids.push(live.queue(text).await);
    }
    let outcomes = tokio::join!(live.steer(&qids[0]), live.steer(&qids[1]), live.steer(&qids[2]));
    assert_eq!(outcomes, (QueueOutcome::Done, QueueOutcome::Done, QueueOutcome::Done));
    live.mark("go");
    live.until_at_rest().await;
    for (qid, text) in qids.iter().zip(texts) {
        live.assert_delivered_once(qid, text);
    }
    assert_eq!(live.texts("read"), ["wait:go", "first", "second", "third"]);
    assert_eq!(live.rows_of("user"), ["wait:go", "first", "second", "third"]);
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (1, 1));
    live.close().await;
}

/// Until agy gives a sign of it, the message is the queue's first, as one
/// that cannot be taken back: it is neither withdrawn nor steered again.
#[tokio::test]
async fn a_message_on_its_way_is_shown_steered_and_cannot_be_taken_back() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("slow_answer", "1500")], &SendOptions::default()).await;
    let behind = live.queue("stays queued").await;
    let qid = live.queue("on its way").await;
    let (outcome, ()) = tokio::join!(live.steer(&qid), async {
        wait_for("agy has the prompt", || live.texts("prompt").len() == 2).await;
        let queue = live.resident().expect("resident").queued_messages;
        let shown: Vec<(&str, bool)> = queue.iter().map(|m| (m.id.as_str(), m.steered)).collect();
        assert_eq!(shown, [(qid.as_str(), true), (behind.as_str(), false)]);
        assert_eq!(live.receipt(&qid), Some(StoredReceipt::Queued), "not sent before agy has it");
        assert_eq!(live.user_rows("on its way"), 0);
        assert_eq!(bench.agy().run().drop_queued(&live.id, &qid).await, QueueOutcome::AlreadySteered);
        assert_eq!(live.steer(&qid).await, QueueOutcome::AlreadySteered);
        let options = SendOptions::default();
        let last = bench.providers.send_to_session(Source::Agy, &live.id, None, "last", &options).await.expect("sent");
        let queue = live.resident().expect("resident").queued_messages;
        assert_eq!(queue.last().map(|m| m.text.as_str()), Some("last"));
        assert_eq!(last.position, Some(queue.len()), "its place among those: {queue:?}");
        assert!(live.pending().contains(&("on its way".to_owned(), true)), "a restart says it may have begun");
    });
    assert_eq!(outcome, QueueOutcome::Done);
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "on its way");
    live.assert_delivered_once(&behind, "stays queued");
    live.close().await;
}

/// A message two ask for at once is steered once, and both are told it was.
#[tokio::test]
async fn a_message_asked_for_twice_is_steered_once() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("slow_answer", "300")], &SendOptions::default()).await;
    let first = live.queue("first").await;
    let twice = live.queue("twice").await;
    let outcomes = tokio::join!(live.steer(&first), live.steer(&twice), live.steer(&twice));
    assert_eq!(outcomes, (QueueOutcome::Done, QueueOutcome::Done, QueueOutcome::AlreadySteered));
    assert_eq!(live.steer(&twice).await, QueueOutcome::AlreadySteered, "for as long as the turn runs");
    assert_eq!(bench.agy().run().drop_queued(&live.id, &twice).await, QueueOutcome::AlreadySteered);
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&first, "first");
    live.assert_delivered_once(&twice, "twice");
    live.close().await;
}

/// The prompt before the message ends in an error of its own while the
/// message's goes on: agy has the message, and the session steers on.
#[tokio::test]
async fn a_message_whose_turn_goes_on_after_an_error_is_taken_at_once() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("fail_earlier", "1")], &SendOptions::default()).await;
    let asked = std::time::Instant::now();
    let qid = live.steered("say:still").await;
    assert!(asked.elapsed() < Duration::from_secs(3), "no wait for another sign: {:?}", asked.elapsed());
    assert_eq!((live.phase(), live.alerts()), (Some(Phase::Working), 0));
    std::fs::remove_file(live.work.join("fail_earlier")).expect("no more errors");
    let next = live.steered("say:next").await;
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "say:still");
    live.assert_delivered_once(&next, "say:next");
    let rows = live.rows();
    let at = |kind: &str| rows.iter().position(|(row, said)| row == kind && said != "wait:go");
    assert!(at("error").is_some() && at("error") < at("user"), "{rows:?}");
    assert_eq!((live.rows_of("turn_end").len(), live.alerts()), (1, 1));
    live.close().await;
}

/// An agy that says it takes prompts mid-turn and gives no sign of one: the
/// message counts as sent all the same, for it may have it, and the session
/// steers no more.
#[tokio::test]
async fn a_message_agy_gives_no_sign_of_counts_as_sent_and_ends_steering() {
    let bench = Bench::new();
    let live = bench.start_with("wait:go", &[("queues_prompts", "1")], &SendOptions::default()).await;
    let qid = live.queue("no sign of it").await;
    let asked = std::time::Instant::now();
    assert_eq!(live.steer(&qid).await, QueueOutcome::Done);
    assert!(asked.elapsed() >= Duration::from_secs(5), "after waiting for a sign: {:?}", asked.elapsed());
    assert_eq!(live.receipt(&qid), Some(StoredReceipt::Sent));

    let next = live.queue("waits").await;
    assert!(matches!(live.steer(&next).await, QueueOutcome::Refused { .. }), "steering is off");
    assert_eq!(live.texts("prompt"), ["wait:go", "no sign of it"]);

    // This agy runs it after the turn: still one turn here, and read once.
    live.mark("go");
    live.until_at_rest().await;
    live.assert_delivered_once(&qid, "no sign of it");
    live.assert_delivered_once(&next, "waits");
    assert_eq!(live.rows_of("turn_end").len(), 2, "the turn with both prompts, then the next message's");
    assert_eq!(live.alerts(), 2);
    live.close().await;
}

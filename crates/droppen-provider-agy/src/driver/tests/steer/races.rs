//! A steer that meets the end of the turn, a stop, the end of agy, or the word
//! to go on after an error, over and over, a few milliseconds apart either way. Whichever comes first, the
//! message is read at most once and is accounted for.

use futures_util::future::join_all;

use super::*;

/// How many sessions meet each race, and how many at a time.
const TRIES: u64 = 60;
const AT_ONCE: u64 = 12;

/// Run `race` [`TRIES`] times, on a number of its own each.
async fn each<'a, F: std::future::Future<Output = ()> + 'a>(race: impl Fn(u64) -> F) {
    let tries: Vec<u64> = (0..TRIES).collect();
    for batch in tries.chunks(usize::try_from(AT_ONCE).expect("small")) {
        join_all(batch.iter().map(|at| race(*at))).await;
    }
}

/// Both sides of a race, the first from 10 ms before the second to 10 ms after.
async fn meet<A, B>(at: u64, first: impl std::future::Future<Output = A>, second: impl std::future::Future<Output = B>) -> (A, B) {
    let after = |ms: u64| tokio::time::sleep(Duration::from_millis(ms));
    let lead = at % 21;
    tokio::join!(
        async {
            after(lead).await;
            first.await
        },
        async {
            after(10).await;
            second.await
        }
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_that_meets_the_end_of_the_turn_is_read_once() {
    let bench = Bench::new();
    let steered = std::sync::atomic::AtomicU64::new(0);
    each(|at| {
        let (bench, steered) = (&bench, &steered);
        async move {
            let live = bench.start("wait:go").await;
            let qid = live.queue("at the end").await;
            let (outcome, ()) = meet(at, live.steer(&qid), async { live.mark("go") }).await;
            live.until_at_rest().await;
            live.assert_delivered_once(&qid, "at the end");
            let turns = match outcome {
                QueueOutcome::Done => 1,
                // The turn was over: the message had one of its own.
                QueueOutcome::Unknown | QueueOutcome::Refused { .. } => 2,
                other => panic!("{other:?}"),
            };
            steered.fetch_add(2 - turns, std::sync::atomic::Ordering::Relaxed);
            let ends = u64::try_from(live.rows_of("turn_end").len()).expect("few");
            assert_eq!(ends, turns, "{:?}", live.rows());
            assert_eq!(live.alerts(), live.rows_of("turn_end").len());
            live.close().await;
        }
    })
    .await;
    println!("{} of {TRIES} steered in time", steered.into_inner());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_that_meets_a_stop_is_read_once() {
    let bench = Bench::new();
    each(|at| {
        let bench = &bench;
        async move {
            let live = bench.start("wait:go").await;
            let qid = live.queue("by the stop").await;
            meet(at, live.steer(&qid), async { assert!(bench.agy().run().interrupt(&live.id)) }).await;
            live.until_at_rest().await;
            // What agy took before it stopped, it reads with the next message.
            let options = SendOptions::default();
            bench.providers.send_to_session(Source::Agy, &live.id, None, "go on", &options).await.expect("sent");
            wait_for("the next message read", || live.reads("go on") == 1).await;
            live.until_at_rest().await;
            live.assert_delivered_once(&qid, "by the stop");
            assert_eq!(live.alerts(), live.rows_of("turn_end").len());
            live.close().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_that_meets_the_end_of_agy_is_accounted_for() {
    let bench = Bench::new();
    each(|at| {
        let bench = &bench;
        async move {
            let live = bench.start("wait:go exit").await;
            let qid = live.queue("by the exit").await;
            meet(at, live.steer(&qid), async { live.mark("go") }).await;
            wait_for("the session's agy gone", || live.resident().is_none()).await;
            assert_eq!(live.reads("by the exit"), 0, "agy was gone before the model could");
            let not_sent = live.rows_of("error").iter().filter(|said| said.contains("were not sent")).count();
            match live.receipt(&qid) {
                Some(StoredReceipt::Sent) => assert_eq!((live.user_rows("by the exit"), not_sent), (1, 0), "{:?}", live.rows()),
                Some(StoredReceipt::Failed) => assert_eq!((live.user_rows("by the exit"), not_sent), (0, 1), "{:?}", live.rows()),
                other => panic!("unsettled: {other:?} {:?}", live.rows()),
            }
            assert_eq!((live.pending(), live.alerts()), (vec![], 1));
        }
    })
    .await;
}

/// Steered as agy is told to go on after an error: either gets it going, and
/// it reads the message once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_that_meets_the_word_to_go_on_is_read_once() {
    let bench = Bench::new();
    let told = std::sync::atomic::AtomicU64::new(0);
    each(|at| {
        let (bench, told) = (&bench, &told);
        async move {
            let live = bench.start("wait:go fail").await;
            let first = live.steered("left unread").await;
            live.mark("go");
            wait_for("agy says why it stopped", || live.said().contains('\u{26a0}')).await;
            // Told a second after that, give or take how late it was seen.
            tokio::time::sleep(Duration::from_millis(940 + 2 * at)).await;
            let options = SendOptions::default();
            let client = droppen_provider::common::new_uuid();
            let qid = claim_receipt(&bench.providers, &client, Some(&live.id));
            let options = SendOptions { message_id: Some(qid.clone()), ..options };
            bench.providers.send_to_session(Source::Agy, &live.id, None, "by the word", &options).await.expect("sent");
            live.steer(&qid).await;
            wait_for("both read", || live.reads("by the word") == 1).await;
            live.until_at_rest().await;
            live.assert_delivered_once(&first, "left unread");
            live.assert_delivered_once(&qid, "by the word");
            assert_eq!(live.alerts(), live.rows_of("turn_end").len());
            assert_eq!(live.rows_of("error"), Vec::<String>::new());
            told.fetch_add(u64::try_from(live.rows_of("notice").len()).expect("few"), std::sync::atomic::Ordering::Relaxed);
            live.close().await;
        }
    })
    .await;
    println!("told {} of {TRIES} times", told.into_inner());
}

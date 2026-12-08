use super::*;
use droppen_client::streams::{FeedCopy, IndexCopy};
use serde_json::json;

fn index_slot(rows: &[(&str, bool)], seq: u64, time_ms: u64) -> Slot {
    let mut copy = IndexCopy::default();
    for (id, asking) in rows {
        copy.rows
            .insert(format!("claude/{id}"), json!({"source": "claude", "id": id, "asking": asking}));
    }
    copy.as_of = Some(time_ms);
    Arc::new(Mutex::new(Published::new(Fold::Index(copy), seq, time_ms)))
}

fn drain(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        out.push(serde_json::from_str(&text).unwrap());
    }
    out
}

fn body(v: Value) -> (u16, Vec<u8>) {
    (droppen_proto::record::FMT_INDEX_V1, serde_json::to_vec(&v).unwrap())
}

#[tokio::test]
async fn a_subscriber_gets_the_copy_then_exactly_what_came_after() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let key = Key::new("m-2", Kind::Index, "");
    let (out, mut rx) = Outbox::new(64, 1 << 30);
    // Before anything is published: nothing yet.
    let early = live.subscribe(key.clone(), 1, &out, None, true).unwrap();
    assert!(drain(&mut rx).is_empty());
    let slot = index_slot(&[("a", false)], 3, 1000);
    assert!(live.publish(&key, 0, &slot));
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0]["t"].as_str(), got[0]["reset"].as_bool(), got[0]["headSeq"].as_u64()),
        (Some("copy"), Some(true), Some(3))
    );
    assert_eq!(got[0]["bodies"][0]["upserts"][0]["id"], "a");
    // A second subscriber after it, then a change: each gets it once.
    let late = live.subscribe(key.clone(), 2, &out, None, true).unwrap();
    {
        let mut held = slot.lock().unwrap();
        let change = body(json!({"upserts": [{"source": "claude", "id": "b", "asking": true}], "removed": []}));
        held.fold.apply(&change).unwrap();
        held.seq = 4;
        held.time_ms = 2000;
        live.deliver(&key, &slot, &held, false, &[change]);
    }
    let got = drain(&mut rx);
    assert_eq!(got.len(), 3, "the late one's snapshot, then the change to both: {got:?}");
    assert_eq!(
        (got[0]["s"].as_u64(), got[0]["reset"].as_bool(), got[0]["headSeq"].as_u64()),
        (Some(2), Some(true), Some(3))
    );
    for (frame, s) in got[1..].iter().zip([1, 2]) {
        assert_eq!(frame["s"], s);
        assert!(frame["reset"].is_null());
        assert_eq!(frame["bodies"][0]["upserts"][0]["asking"], true);
        assert_eq!((frame["headSeq"].as_u64(), frame["headTimeMs"].as_u64()), (Some(4), Some(2000)));
    }
    drop(late);
    assert_eq!(live.subscribers(&key), 1);
    // Holding the newest seq already: no snapshot again.
    let same = live.subscribe(key.clone(), 3, &out, Some((0, 4)), true).unwrap();
    let got = drain(&mut rx);
    assert_eq!((got[0]["bodies"].as_array().map(Vec::len), got[0]["reset"].is_null()), (Some(0), true));
    drop((early, same));
    assert_eq!(live.subscribers(&key), 0);
    // The directory says how current the index is.
    assert_eq!(live.dir().borrow()[0].copy_as_of_ms, Some(2000));
}

#[tokio::test]
async fn the_change_reaches_every_subscriber_in_order_with_its_snapshot() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let key = Key::new("m-2", Kind::Index, "");
    let slot = index_slot(&[], 1, 10);
    live.publish(&key, 0, &slot);
    let (out, mut rx) = Outbox::new(1024, 1 << 30);
    let subs: Vec<_> = (0..5).map(|s| live.subscribe(key.clone(), s, &out, None, true).unwrap()).collect();
    for n in 0..20u64 {
        let mut held = slot.lock().unwrap();
        let change = body(json!({"upserts": [{"source": "claude", "id": format!("r{n}")}], "removed": []}));
        held.fold.apply(&change).unwrap();
        held.seq += 1;
        live.deliver(&key, &slot, &held, false, &[change]);
    }
    let got = drain(&mut rx);
    for s in 0..5 {
        let mine: Vec<&Value> = got.iter().filter(|v| v["s"] == s).collect();
        assert_eq!(mine.len(), 21);
        assert_eq!(mine[0]["reset"], true);
        let seqs: Vec<u64> = mine.iter().map(|v| v["headSeq"].as_u64().unwrap()).collect();
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    }
    drop(subs);
}

#[test]
fn an_index_or_status_never_goes_back_to_an_older_epoch() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let key = Key::new("m-2", Kind::Index, "");
    assert!(live.publish(&key, 2, &index_slot(&[("new", false)], 1, 5)));
    assert!(!live.publish(&key, 1, &index_slot(&[("old", false)], 9, 9)), "an older epoch");
    assert!(live.publish(&key, 3, &index_slot(&[("newer", false)], 1, 6)));
    // A host not followed: nothing.
    assert!(!live.publish(&Key::new("m-9", Kind::Index, ""), 0, &index_slot(&[], 1, 1)));
    assert_eq!(live.held(), 1);
}

#[tokio::test]
async fn a_device_that_leaves_ends_its_subscriptions_and_its_copies() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into(), "m-3".into()]);
    let key = Key::new("m-2", Kind::Index, "");
    live.publish(&key, 0, &index_slot(&[("a", false)], 1, 1));
    live.publish(&Key::new("m-3", Kind::Index, ""), 0, &index_slot(&[("b", false)], 1, 1));
    let (out, mut rx) = Outbox::new(64, 1 << 30);
    let _sub = live.subscribe(key.clone(), 7, &out, None, true).unwrap();
    drain(&mut rx);
    live.set_hosts(&["m-3".into()]);
    let got = drain(&mut rx);
    assert_eq!(
        (got[0]["t"].as_str(), got[0]["code"].as_str(), got[0]["s"].as_u64()),
        (Some("copy_error"), Some("gone"), Some(7))
    );
    assert_eq!(live.held(), 1);
    assert_eq!(live.subscribe(key, 8, &out, None, true).err(), Some(Ended::Gone));
    assert_eq!(live.dir().borrow().iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), vec!["m-3"]);
    // Cleared: nothing left, the directory empty.
    let _b = live.subscribe(Key::new("m-3", Kind::Index, ""), 9, &out, None, true).unwrap();
    drain(&mut rx);
    live.clear();
    assert_eq!(drain(&mut rx)[0]["code"], "gone");
    assert_eq!(live.held(), 0);
    assert!(live.dir().borrow().is_empty());
}

/// `copy_error`, byte for byte: what a page is told of a subscription
/// that cannot be, or no longer is.
#[test]
fn a_copy_error_is_written_as_pinned() {
    assert_eq!(
        error_frame(7, Ended::Gone.code(), Ended::Gone.message()),
        r#"{"t":"copy_error","s":7,"code":"gone","message":"this device no longer shows that device's copies"}"#
    );
}

#[tokio::test]
async fn a_session_subscribed_to_is_interest_that_lingers_once_let_go() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let mut changed = live.interest();
    let (out, _rx) = Outbox::new(64, 1 << 30);
    let a = live.subscribe(Key::new("m-2", Kind::Session, "claude/a"), 1, &out, None, true).unwrap();
    let a2 = live.subscribe(Key::new("m-2", Kind::Session, "claude/a"), 2, &out, None, true).unwrap();
    let b = live.subscribe(Key::new("m-2", Kind::Session, "claude/b"), 3, &out, None, true).unwrap();
    assert!(changed.has_changed().unwrap());
    changed.borrow_and_update();
    assert_eq!(live.opened().len(), 2);
    drop(a);
    assert!(!changed.has_changed().unwrap(), "still subscribed once");
    drop(a2);
    assert!(changed.has_changed().unwrap());
    // Let go of, it lingers, after the ones still subscribed.
    assert_eq!(
        live.opened(),
        vec![("m-2".to_string(), "claude/b".to_string()), ("m-2".to_string(), "claude/a".to_string())]
    );
    drop(b);
    assert_eq!(live.opened().len(), 2);
    // The host leaves: its interest with it.
    live.set_hosts(&[]);
    assert!(live.opened().is_empty());
}

/// Once the copies task says a host's identity key is a
/// new one, a stream task still verifying under the old key — cancelled,
/// but a ready frame won its race with the cancel — shows nothing: it
/// publishes nothing, delivers nothing to a copy it published before, and
/// says nothing missing or too large. One under the new key does.
#[tokio::test]
async fn a_copy_verified_under_a_key_its_host_renewed_away_from_is_never_shown() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let (old, new) = ([7; 32], [9; 32]);
    let key = Key::new("m-2", Kind::Session, "claude/a");
    let (out, mut rx) = Outbox::new(64, 1 << 30);
    let _sub = live.subscribe(key.clone(), 1, &out, None, true).unwrap();
    drain(&mut rx);
    let feed = |text: &str| {
        let mut feed = FeedCopy::default();
        feed.apply(&json!({"fromIndex": 0, "items": [{"text": text}], "endIndex": 1, "fp": "f", "prefixFp": "p"}))
            .unwrap();
        Fold::Feed(feed, vec![10])
    };
    // Before the copies task said which key: nothing a task verified is shown.
    let early: Slot = Arc::new(Mutex::new(Published::new(feed("EARLY"), 1, 5).signed_by(old)));
    assert!(!live.publish(&key, 0, &early));
    // Under the key now: shown.
    live.set_signers(&[("m-2".into(), old)]);
    let mine: Slot = Arc::new(Mutex::new(Published::new(feed("OLD"), 1, 5).signed_by(old)));
    assert!(live.publish(&key, 0, &mine));
    assert!(drain(&mut rx).iter().any(|m| m.to_string().contains("OLD")));
    // The host renewed: the old task's frame that won the race shows nothing.
    live.set_signers(&[("m-2".into(), new)]);
    {
        let held = mine.lock().unwrap();
        live.deliver(
            &key,
            &mine,
            &held,
            false,
            &[(
                droppen_proto::record::FMT_FEED_V1,
                br#"{"fromIndex":1,"items":[{"text":"LATE"}],"endIndex":2}"#.to_vec(),
            )],
        );
    }
    assert!(!live.publish(&key, 0, &Arc::new(Mutex::new(Published::new(feed("STALE"), 2, 6).signed_by(old)))));
    live.missing_as(&key, Some(old));
    live.too_large_as(&key, Some(old));
    assert!(drain(&mut rx).is_empty(), "nothing from the old key's task");
    // The new key's task: shown.
    let theirs: Slot = Arc::new(Mutex::new(Published::new(feed("NEW"), 1, 7).signed_by(new)));
    assert!(live.publish(&key, 0, &theirs));
    assert!(drain(&mut rx).iter().any(|m| m.to_string().contains("NEW")));
    // A copy read back from the store (no task's) is as before.
    assert!(
        !live.preload(&key, 0, &Arc::new(Mutex::new(Published::new(feed("STORED"), 1, 1)))),
        "one is shown already"
    );
}

#[tokio::test]
async fn a_session_is_missing_or_too_large_and_a_slow_page_is_overrun() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let key = Key::new("m-2", Kind::Session, "claude/a");
    let (out, mut rx) = Outbox::new(2, 1 << 30);
    let _sub = live.subscribe(key.clone(), 1, &out, None, true).unwrap();
    live.missing_as(&key, None);
    assert_eq!(drain(&mut rx)[0]["t"], "missing");
    // A late subscriber hears it at once.
    let _late = live.subscribe(key.clone(), 2, &out, None, true).unwrap();
    assert_eq!(drain(&mut rx)[0]["t"], "missing");
    // Then it appears.
    let mut feed = FeedCopy::default();
    feed.apply(&json!({"fromIndex": 0, "items": [{"text": "hi"}], "endIndex": 1, "fp": "f", "prefixFp": "p"}))
        .unwrap();
    let slot: Slot = Arc::new(Mutex::new(Published::new(Fold::Feed(feed, vec![10]), 2, 5)));
    live.publish(&key, 0, &slot);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0]["bodies"][0]["items"][0]["text"], "hi");
    assert_eq!(got[0]["bodies"][0]["prefixFp"], "p");
    // A page that does not read: its queue fills, the subscription is dropped as overrun.
    for n in 0..3u64 {
        let held = slot.lock().unwrap();
        live.deliver(
            &key,
            &slot,
            &held,
            false,
            &[(droppen_proto::record::FMT_FEED_V1, br#"{"fromIndex":1,"items":[],"endIndex":1}"#.to_vec())],
        );
        let _ = n;
    }
    let overrun = out.take_overrun();
    assert_eq!(overrun, vec![1, 2]);
    assert_eq!(live.subscribers(&key), 0, "both dropped");
    drain(&mut rx);
    // Too large: refused from then on.
    live.too_large(&key);
    assert_eq!(live.subscribe(key, 3, &out, None, true).err(), Some(Ended::TooLarge));
}

/// Review of S1-7 (deadlock): a gateway reading the directory while it
/// lets go of a subscription, and the registry saying a new directory at
/// the same time, must not wait on each other.
#[test]
fn reading_the_directory_while_letting_go_never_waits_on_a_new_directory() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let (done, finished) = std::sync::mpsc::channel();
    let reader = {
        let (live, done) = (live.clone(), done.clone());
        std::thread::spawn(move || {
            let (out, _rx) = Outbox::new(16, 1 << 20);
            let dir = live.dir();
            for s in 0..20_000u32 {
                let sub = live.subscribe(Key::new("m-2", Kind::Status, ""), s, &out, None, true).unwrap();
                let held = dir.borrow();
                drop(sub);
                drop(held);
            }
            done.send("reader").unwrap();
        })
    };
    let writer = {
        let live = live.clone();
        std::thread::spawn(move || {
            for n in 0..20_000u32 {
                live.set_presence("m-2", Some(n % 2 == 0));
            }
            done.send("writer").unwrap();
        })
    };
    for _ in 0..2 {
        finished
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("both finish: neither waits on the other for ever");
    }
    reader.join().unwrap();
    writer.join().unwrap();
}

/// Review of S1-7, round 3: a directory made before a later one (under
/// the registry's lock) but sent after it does not go out: a device that
/// just left does not come back.
#[test]
fn an_older_directory_never_goes_out_over_a_newer_one() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into(), "m-3".into()]);
    // Made under the lock (a copy delivered, say), then held up before it is sent…
    let older = LiveCopies::dir_of(&mut live.lock());
    // …while m-2 leaves, and that goes out first.
    live.set_hosts(&["m-3".into()]);
    live.send_dir(older);
    let ids: Vec<String> = live.dir().borrow().iter().map(|h| h.id.clone()).collect();
    assert_eq!(ids, vec!["m-3".to_string()]);
    // A later change still goes out.
    live.set_presence("m-3", Some(true));
    assert_eq!(live.dir().borrow()[0].state, "online");
}

/// Review of S1-7, round 3: the byte budget is taken atomically — of
/// many senders at once, no more fit than the budget holds.
#[test]
fn many_senders_at_once_never_overfill_the_outbox() {
    let (out, rx) = Outbox::new(1 << 16, 1000);
    let threads: Vec<_> = (0..8u32)
        .map(|t| {
            let out = out.clone();
            std::thread::spawn(move || (0..50).filter(|_| out.send(t, "x".repeat(100))).count())
        })
        .collect();
    let sent: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
    assert!((1..=10).contains(&sent), "{sent} frames of 100 bytes in a budget of 1000");
    drop(rx);
}

/// Review of S1-7 (memory): what waits on one connection is bounded in
/// bytes, not only in frames; one frame over the budget still goes when
/// nothing else waits.
#[test]
fn an_outbox_holds_so_many_bytes_and_no_more() {
    let (out, mut rx) = Outbox::new(64, 100);
    assert!(out.send(1, "x".repeat(60)));
    assert!(!out.send(2, "y".repeat(60)), "60 + 60 > 100");
    assert_eq!(out.take_overrun(), vec![2]);
    let taken = rx.try_recv().unwrap();
    out.taken(taken.len());
    assert!(out.send(2, "y".repeat(60)));
    out.taken(rx.try_recv().unwrap().len());
    assert!(out.send(3, "z".repeat(500)), "alone, a frame over the budget goes");
    assert!(!out.send(4, "w".to_string()), "but nothing after it until it is taken");
}

/// The registry ending a subscription (its device left) tells the
/// connection to let go of it as well.
#[test]
fn a_subscription_the_registry_ends_is_let_go_of_by_its_connection() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let (out, _rx) = Outbox::new(16, 1 << 20);
    let _sub = live.subscribe(Key::new("m-2", Kind::Index, ""), 5, &out, None, true).unwrap();
    assert!(out.take_ended().is_empty());
    live.set_hosts(&[]);
    assert_eq!(out.take_ended(), vec![5]);
}

/// Review of S1-7 (memory): the sessions pages opened are at most
/// [`INTEREST_MAX`]; the one let go of longest ago makes room, and none
/// still subscribed to is pushed out.
#[test]
fn interest_is_bounded_and_the_oldest_let_go_of_makes_room() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into()]);
    let (out, _rx) = Outbox::new(16, 1 << 20);
    let key = |n: usize| Key::new("m-2", Kind::Session, &format!("claude/s{n}"));
    let held: Vec<_> = (0..INTEREST_MAX)
        .map(|n| live.subscribe(key(n), n as u32, &out, None, true).unwrap())
        .collect();
    assert_eq!(live.opened().len(), INTEREST_MAX);
    let over = live.subscribe(key(INTEREST_MAX), 999, &out, None, true).unwrap();
    assert_eq!(live.opened().len(), INTEREST_MAX, "no room: every one is still subscribed to");
    assert!(!live.opened().contains(&("m-2".into(), "claude/s64".into())));
    drop(over);
    // Let go of the first one, then ask for a new one: it takes its place.
    let mut held = held.into_iter();
    drop(held.next());
    let _new = live.subscribe(key(100), 100, &out, None, true).unwrap();
    let opened = live.opened();
    assert_eq!(opened.len(), INTEREST_MAX);
    assert!(opened.contains(&("m-2".into(), "claude/s100".into())));
    assert!(!opened.contains(&("m-2".into(), "claude/s0".into())));
    drop(held);
}

#[test]
fn the_directory_reads_a_devices_name_system_and_version_off_its_status() {
    let live = LiveCopies::new();
    live.set_hosts(&["m-2".into(), "m-3".into()]);
    let status = json!({"displayName": " studio ", "os": {"name": "macos", "version": "15.1", "arch": "arm64"}, "agentVersion": "0.2.122", "settings": {"platform": "darwin", "serverVersion": "0.2.120"}});
    live.publish(
        &Key::new("m-2", Kind::Status, ""),
        0,
        &Arc::new(Mutex::new(Published::new(Fold::Status(status), 1, 1))),
    );
    let old = json!({"settings": {"platform": "linux", "serverVersion": "0.2.110"}});
    live.publish(
        &Key::new("m-3", Kind::Status, ""),
        0,
        &Arc::new(Mutex::new(Published::new(Fold::Status(old), 1, 1))),
    );
    live.set_presence("m-2", Some(true));
    live.set_presence("m-3", Some(false));
    let dir = live.dir().borrow().clone();
    assert_eq!(dir[0].name.as_deref(), Some("studio"));
    assert_eq!(dir[0].os.as_deref(), Some("macOS 15.1 arm64"));
    assert_eq!(dir[0].agent_version.as_deref(), Some("0.2.122"));
    assert_eq!(dir[0].state, "online");
    assert_eq!(
        (dir[1].name.as_deref(), dir[1].os.as_deref(), dir[1].agent_version.as_deref()),
        (None, Some("linux"), Some("0.2.110"))
    );
    assert_eq!(dir[1].state, "offline");
    assert!(dir[1].since_ms.is_some());
    live.presence_unknown();
    assert!(live.dir().borrow().iter().all(|h| h.state == "unknown"));
    let wire = serde_json::to_value(&**live.dir().borrow()).unwrap();
    assert!(wire[0].get("copyAsOfMs").is_some() && wire[0].get("agentVersion").is_some());
}

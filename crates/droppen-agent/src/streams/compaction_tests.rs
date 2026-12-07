//! Compaction scheduling, archival compaction, failure back-off, and
//! head-of-line starvation tests.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use droppen_base::time::now_ms_u64;
use droppen_proto::frame::Frame;
use droppen_proto::record::{self, StreamId};
use zeroize::Zeroizing;

use super::quota_tests::{appends, checkpoints, Rig, Source, MK};
use super::source::StreamSource;
use super::store::{Kind, Pending};
use super::{
    compact_retry_wait, ms_iso, Budget, Event, BACKFILL_BYTES_PER_SEC, COMPACT_IDLE, COMPACT_MIN_BYTES, COMPACT_RETRY_INITIAL, COMPACT_RETRY_MAX,
    MAX_IN_FLIGHT,
};

/// Seed `count` missing-file session streams directly into `streams.db` with
/// uncovered idle tails so they sit ahead of later rows in SQLite `rowid` order.
fn seed_missing_head_streams(r: &Rig, count: usize, idle_ms: u64) -> Vec<StreamId> {
    let mut ids = Vec::with_capacity(count);
    for i in 0..count {
        let id = format!("missing-{i}");
        let stream = record::stream_id(&MK, "claude", &id).unwrap();
        r.sync
            .writer
            .store
            .create(&stream, Kind::Session, "claude", &id, 0, None, idle_ms);
        let mut lw = record::LogWriter::new(&MK, 0, stream, 0, [0; 32]);
        let rec = lw
            .append(record::FMT_FEED_V1, b"{}", record::Compression::None, &mut rand::rngs::OsRng)
            .unwrap();
        let pending = Pending {
            expect_seq: 0,
            bytes: rec.ct.len() as i64,
            next_seq: lw.next_seq(),
            link: lw.link(),
            records: vec![rec],
            cursor: String::new(),
            diff: None,
        };
        r.sync.writer.store.write_ahead(&stream, &pending).unwrap();
        r.sync.writer.store.commit_pending(&stream, idle_ms).unwrap();
        ids.push(stream);
    }
    ids
}

/// Append `count` padded items of ~`pad` bytes to session index `idx` in `source`.
fn grow_session(source: &Source, idx: usize, count: usize, pad: usize) {
    let mut sessions = source.sessions.lock().unwrap();
    let at = ms_iso(now_ms_u64());
    for i in 0..count {
        sessions[idx].1.push(serde_json::json!({
            "role": "assistant",
            "kind": "text",
            "text": format!("pad-{idx}-{i}-{}", "a".repeat(pad)),
            "detail": null,
            "toolName": null,
            "meta": null,
            "isError": false,
            "question": null,
            "timestamp": at,
            "truncated": false,
        }));
    }
}

/// Sync all sessions cleanly into their tails (suppressing routine compaction
/// during setup so tests start with known due tails).
async fn fill_big_tails(r: &mut Rig, sessions: usize, items_per_session: usize) {
    for _ in 0..=sessions {
        r.round().await;
    }
    for idx in 0..sessions {
        grow_session(&r.source, idx, items_per_session, 52_000);
    }
    for _ in 0..(sessions * 15) {
        r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
        for k in 1..=sessions {
            r.sync.writer.store.touch_checkpoint(&r.stream_of(k), now_ms_u64());
        }
        let sent = r.round().await;
        if sent.is_empty() {
            break;
        }
    }
}

/// 150 failing streams at the head of `streams.db` must never starve healthy
/// routine streams or `compact_now` streams behind them, and failures must not
/// overwrite `checkpoint_ms` in SQLite or delete the missing streams.
#[tokio::test]
async fn head_of_line_failures_never_starve_later_or_compact_now_streams() {
    let mut r = Rig::with(Source::many(2, 2)).await;
    let idle_ms = now_ms_u64().saturating_sub(COMPACT_IDLE.as_millis() as u64 + 60_000);
    // Insert 150 missing streams FIRST so they occupy the lowest SQLite rowids.
    let missing = seed_missing_head_streams(&r, 150, idle_ms);

    // Now sync the two healthy sessions (which get higher rowids).
    r.round().await;
    r.source.grow(1);
    r.round().await;

    let s1 = r.stream_of(1);
    let s2 = r.stream_of(2);
    grow_session(&r.source, 0, 12, 52_000);
    for _ in 0..15 {
        r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
        let sent = r.round().await;
        if !checkpoints(&sent, s1).is_empty() {
            break;
        }
        if r.sync.writer.store.get(&s1).unwrap().tail_bytes > COMPACT_MIN_BYTES {
            break;
        }
    }
    r.sync.compact_now.insert(s2);

    let mut s1_cp = r.sync.writer.store.get(&s1).unwrap().manifest_upto.is_some();
    let mut s2_cp_round_one = false;
    for round in 0..10 {
        r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
        let sent = r.round().await;
        if !checkpoints(&sent, s2).is_empty() && round == 0 {
            s2_cp_round_one = true;
        }
        if !checkpoints(&sent, s1).is_empty() {
            s1_cp = true;
        }
    }

    assert!(s2_cp_round_one, "compact_now stream behind 150 failing head rows must compact on round 1");
    assert!(s1_cp, "routine due stream behind 150 failing head rows must compact within a few rounds");
    assert!(
        missing.iter().all(|m| {
            let row = r.sync.writer.store.get(m);
            row.is_some_and(|row| row.checkpoint_ms.is_none())
        }),
        "failed compactions must neither write checkpoint_ms nor delete missing streams"
    );
    assert_eq!(r.sync.compact_retry.len(), 150, "all 150 missing streams entered in-memory back-off");
}

/// `compact_now` streams must be scheduled strictly ahead of routine due streams
/// even when the routine streams have lower SQLite `rowid`s, and one tick fills
/// up to `MAX_IN_FLIGHT` slots.
#[tokio::test]
async fn compact_now_preempts_routine_due_streams() {
    let mut r = Rig::with(Source::many(5, 2)).await;
    fill_big_tails(&mut r, 5, 11).await;
    for k in 1..=5 {
        let s = r.stream_of(k);
        r.sync.writer.store.touch_checkpoint(&s, 1);
        assert!(
            r.sync.writer.store.get(&s).unwrap().tail_bytes > COMPACT_MIN_BYTES,
            "s{k} should have a big tail"
        );
    }
    let s5 = r.stream_of(5);
    r.sync.compact_now.insert(s5);
    r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
    r.sync.compactions().await;
    let mut sent_streams = Vec::new();
    while let Ok(frame) = r.out.try_recv() {
        if let Frame::Checkpoint { stream, .. } = frame {
            sent_streams.push(stream);
        }
    }
    assert_eq!(
        sent_streams.first().copied(),
        Some(s5),
        "compact_now stream s5 must be checkpointed first ahead of routine due s1..s4"
    );
    assert_eq!(
        sent_streams.len(),
        MAX_IN_FLIGHT,
        "a single compactions() pass should fill MAX_IN_FLIGHT"
    );
}

/// Archived sessions (excluded from `sessions()`) still compact cleanly via
/// direct lookup, zero out their tails for hub trimming, and never reappear in
/// the active session list.
#[tokio::test]
async fn archived_session_with_tail_is_compacted_without_reappearing_in_list() {
    let mut r = Rig::with(Source::new(2)).await;
    let s = r.stream_of(1);
    r.round().await;
    r.source.grow(3);
    r.round().await;
    let before = r.sync.writer.store.get(&s).unwrap();
    assert!(before.tail_records > 0 && before.manifest_upto.is_none());

    // Archive immediately (like Claude: same file path, hidden from sessions()).
    r.source.archive("s1", PathBuf::from("/tmp/quota.jsonl"));
    assert!(r.source.sessions(true).await.is_empty(), "archived session is not listed");

    // Make the tail due (either via hub `compact` or routine big/idle; test both
    // by triggering `compact_now` on the archived row).
    r.sync.compact_now.insert(s);
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s), [before.next_seq], "archived session compacted at its head");
    let after = r.sync.writer.store.get(&s).unwrap();
    assert_eq!((after.tail_records, after.tail_bytes, after.manifest_upto), (0, 0, Some(before.next_seq)));
    r.hub.trim();
    assert_eq!(r.hub.tails[&s].records.len(), 0, "hub trimmed the covered tail");
    assert!(
        r.source.sessions(true).await.is_empty(),
        "compaction must not restore or re-list the archived session"
    );
}

/// When an archived transcript's path changed on archive (as ACP and Codex do,
/// changing the path-seeded fingerprint chain) or had a last-moment rewrite,
/// compaction rebases safely at `row.next_seq` with a fresh link instead of
/// spinning forever on `"the transcript moved on"` — both when idle and when a
/// refused append was held for `quota`.
#[tokio::test]
async fn archived_cursor_mismatch_rebases_without_spinning() {
    // Case 1: idle archived session (`pending == None`) whose file moved into `archived/`.
    let mut r = Rig::with(Source::new(2)).await;
    let s = r.stream_of(1);
    r.round().await;
    r.source.grow(2);
    r.round().await;
    let before = r.sync.writer.store.get(&s).unwrap();
    assert!(before.tail_records > 0 && before.pending.is_none());

    r.source.archive("s1", PathBuf::from("/tmp/archived/quota.jsonl"));
    r.sync.compact_now.insert(s);
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s), [before.next_seq], "moved archived transcript rebased at next_seq");
    let after = r.sync.writer.store.get(&s).unwrap();
    assert_eq!((after.tail_records, after.tail_bytes, after.manifest_upto), (0, 0, Some(before.next_seq)));
    assert_ne!(after.link, before.link, "fresh link on archived rebase");
    assert!(r.sync.compact_retry.is_empty());
    // Subsequent rounds do not spin.
    for _ in 0..3 {
        assert!(checkpoints(&r.round().await, s).is_empty());
    }

    // Case 2: archived moved session whose pending append was refused with `quota` (`held`).
    let mut r = Rig::with(Source::new(2)).await;
    let s = r.stream_of(1);
    r.round().await;
    r.source.grow(2);
    r.round().await;
    r.hub.cap = r.hub.held();
    r.source.grow(2);
    r.round().await;
    assert!(r.sync.held.contains_key(&s));
    let before = r.sync.writer.store.get(&s).unwrap();
    assert!(before.pending.is_some());

    r.source.archive("s1", PathBuf::from("/tmp/archived/quota.jsonl"));
    let sent = r.round().await;
    assert_eq!(checkpoints(&sent, s), [before.next_seq], "held moved archived transcript rebased");
    let after = r.sync.writer.store.get(&s).unwrap();
    assert_eq!((after.tail_records, after.tail_bytes, after.pending.is_none()), (0, 0, true));
    assert!(!r.sync.held.contains_key(&s), "superseded held append cleared on ACK");
    r.hub.trim();
    assert_eq!(r.hub.tails[&s].records.len(), 0);
}

/// Compaction failure back-off doubles from `COMPACT_RETRY_INITIAL` up to
/// `COMPACT_RETRY_MAX`; a missing-file stream climbs to the cap without writing
/// `checkpoint_ms`, stops retrying frequently once capped, and is never deleted.
#[tokio::test]
async fn compact_retry_backs_off_exponentially_to_cap_and_missing_stream_is_never_deleted() {
    assert_eq!(compact_retry_wait(0), COMPACT_RETRY_INITIAL);
    assert_eq!(compact_retry_wait(1), Duration::from_secs(60));
    assert_eq!(compact_retry_wait(2), Duration::from_secs(120));
    assert_eq!(compact_retry_wait(3), Duration::from_secs(240));
    assert_eq!(compact_retry_wait(9), Duration::from_secs(60 * 256));
    assert_eq!(compact_retry_wait(10), COMPACT_RETRY_MAX);
    assert_eq!(compact_retry_wait(u32::MAX), COMPACT_RETRY_MAX);

    let mut r = Rig::with(Source::many(0, 0)).await;
    let idle_ms = now_ms_u64().saturating_sub(COMPACT_IDLE.as_millis() as u64 + 60_000);
    let missing = seed_missing_head_streams(&r, 1, idle_ms)[0];

    // Walk failures 1..=10 by expiring `until` between rounds.
    for expected_failures in 1..=10u32 {
        r.round().await;
        let retry = r.sync.compact_retry.get(&missing).copied().expect("in backoff");
        assert_eq!(retry.failures, expected_failures);
        let expected_wait = compact_retry_wait(expected_failures);
        let remaining = retry.until.saturating_duration_since(Instant::now());
        assert!(
            remaining > expected_wait - Duration::from_secs(5) && remaining <= expected_wait,
            "failure {expected_failures}: remaining {remaining:?}, expected ~{expected_wait:?}"
        );
        if expected_failures < 10 {
            assert!(!retry.warned_capped);
            r.sync.compact_retry.get_mut(&missing).unwrap().until = Instant::now();
        } else {
            assert!(retry.warned_capped, "cap reached on failure 10");
        }
    }

    // While at the cap, further rounds must skip it completely (no retry, no SQLite write, no delete).
    for _ in 0..5 {
        r.round().await;
    }
    assert_eq!(r.sync.compact_retry[&missing].failures, 10, "skipped while at cap");
    assert_eq!(
        r.sync.writer.store.get(&missing).expect("never deleted").checkpoint_ms,
        None,
        "checkpoint_ms untouched in SQLite"
    );
    assert!(r._text.try_recv().is_err(), "no StreamDelete sent for missing stream");
}

/// Routine compactions rotate fairly by oldest `checkpoint_ms` (`None` first),
/// breaking ties by largest `tail_bytes`, and fill `MAX_IN_FLIGHT` slots.
#[tokio::test]
async fn compactions_fill_max_in_flight_and_rotate_fairly() {
    let mut r = Rig::with(Source::many(6, 2)).await;
    // Sync all 6 small sessions first.
    for _ in 0..7 {
        r.round().await;
    }
    // Give s1..s6 distinct tail sizes above COMPACT_MIN_BYTES (s6 biggest -> s1 smallest).
    for idx in 0..6 {
        grow_session(&r.source, idx, 11 + idx, 52_000);
    }
    for _ in 0..120 {
        r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
        for k in 1..=6 {
            r.sync.writer.store.touch_checkpoint(&r.stream_of(k), now_ms_u64());
        }
        let sent = r.round().await;
        if sent.is_empty() {
            break;
        }
    }
    // Set checkpoint_ms so s1 & s2 have older timestamps (100, 200), s3..s6 are
    // older still (50, 50, 50, 50) with distinct tail sizes (s6 > s5 > s4 > s3).
    r.sync.writer.store.touch_checkpoint(&r.stream_of(1), 100);
    r.sync.writer.store.touch_checkpoint(&r.stream_of(2), 200);
    for k in 3..=6 {
        r.sync.writer.store.touch_checkpoint(&r.stream_of(k), 50);
    }

    r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
    r.sync.compactions().await;
    let mut batch1 = Vec::new();
    while let Ok(frame) = r.out.try_recv() {
        if let Frame::Checkpoint { stream, .. } = frame {
            batch1.push(stream);
        }
    }
    assert_eq!(
        batch1,
        vec![r.stream_of(6), r.stream_of(5), r.stream_of(4), r.stream_of(3)],
        "oldest checkpoint_ms first, largest tail_bytes first on ties, filling MAX_IN_FLIGHT"
    );

    // After batch1 settles (updating their checkpoint_ms to now), s1 (100) then s2 (200) go next.
    r.sync.writer.disconnected();
    for s in &batch1 {
        r.sync.writer.store.touch_checkpoint(s, now_ms_u64());
    }
    r.sync.budget = Budget::new(BACKFILL_BYTES_PER_SEC);
    r.sync.compactions().await;
    let mut batch2 = Vec::new();
    while let Ok(frame) = r.out.try_recv() {
        if let Frame::Checkpoint { stream, .. } = frame {
            batch2.push(stream);
        }
    }
    assert_eq!(batch2, vec![r.stream_of(1), r.stream_of(2)], "remaining streams rotate in checkpoint_ms order");
}

/// Confirm that when the index stream's pending append is refused with `quota`
/// (blocking epoch migration and old-stream retirement), clearing tail space by
/// compacting an archived stream lets the index's pending append commit,
/// switch to the new epoch name, and retire old epoch streams automatically.
#[tokio::test]
async fn held_index_pending_recovers_and_retires_old_epoch_streams_after_tail_clears() {
    let mut r = Rig::with(Source::many(2, 2)).await;
    r.sync.on_event(Event::ReadsEpochNames).await;
    let s1_old = r.stream_of(1);
    let s2_old = r.stream_of(2);
    let index_old = record::stream_id(&MK, droppen_proto::stream::INDEX_SOURCE, "").unwrap();
    for _ in 0..4 {
        r.round().await;
    }
    r.source.grow(2);
    r.round().await;

    // Checkpoint index so its own `tail_records == 0`, matching the real incident.
    r.sync.compact_now.insert(index_old);
    r.round().await;
    assert_eq!(r.sync.writer.store.get(&index_old).unwrap().tail_records, 0);

    // Archive s2 while it still carries an uncovered tail, then saturate hub tail cap.
    r.source.archive("s2", PathBuf::from("/tmp/quota.jsonl"));
    assert!(r.sync.writer.store.get(&s2_old).unwrap().tail_records > 0);
    r.hub.cap = r.hub.held();

    // Index tries to append the removal of s2 -> refused with `quota`, held with pending.
    let sent = r.round().await;
    assert_eq!(appends(&sent, index_old).len(), 1);
    assert!(r.sync.held.contains_key(&index_old));
    assert!(r.sync.writer.store.get(&index_old).unwrap().pending.is_some());

    // Now rotate to epoch 1 (immediate migration). s1 migrates via PAGE+CHECKPOINT
    // (which succeeds even at tail cap), but old epoch-0 index & s1 cannot retire
    // while old index still has `pending.is_some()`.
    let mk1 = [0x99; 32];
    let index_new = record::stream_id(&mk1, droppen_proto::stream::INDEX_SOURCE, "").unwrap();
    let s1_new = record::stream_id(&mk1, "claude", "s1").unwrap();
    r.sync.writer.add_key(1, Zeroizing::new(mk1));
    r.sync.schedule_migration(true);
    r.round().await;
    assert!(r.sync.writer.store.get(&s1_new).is_some_and(|row| row.manifest_upto.is_some()), "s1 migrated to epoch 1");
    assert!(r.sync.writer.store.get(&index_new).is_none(), "index blocked by held pending");
    assert!(r.sync.writer.store.get(&s1_old).is_some(), "old s1 cannot retire until index updates se=1");

    // Compact the archived s2 stream -> hub trims -> tail space frees up!
    r.sync.compact_now.insert(s2_old);
    assert!(!checkpoints(&r.round().await, s2_old).is_empty());
    r.hub.trim();
    assert!(r.hub.held() < r.hub.cap, "tail space freed after archiving compaction + trim");

    // Once index's quota wait expires, it resends its pending append, commits,
    // creates epoch-1 index with se=1, and retires both old index and old s1.
    r.wait_over_of(index_old);
    for _ in 0..5 {
        r.round().await;
    }
    assert!(r.sync.writer.store.get(&index_new).is_some_and(|row| row.manifest_upto.is_some()), "epoch-1 index landed");
    assert!(r.sync.writer.store.get(&index_old).is_none(), "old epoch-0 index retired");
    assert!(r.sync.writer.store.get(&s1_old).is_none(), "old epoch-0 s1 retired automatically");
}

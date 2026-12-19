use super::test_transcripts::{encode_fp, TestItems, TestTranscript};
use super::*;

/// Host identity renewal (§5.4): the writer remembers which key it signs
/// with; started with another — a renewed key — every stream with a
/// manifest is to be signed again, and that list outlives a restart
/// until each is done.
#[test]
fn a_renewed_signing_key_marks_every_manifest_to_be_signed_again() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::at(&dir.path().join("streams.db"));
    let with = StreamId([1; 32]);
    let without = StreamId([2; 32]);
    store.create(
        &with,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "a",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    store.create(
        &without,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "b",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    store
        .commit_checkpoint(
            &with,
            Checkpoint {
                epoch: 0,
                next_seq: 2,
                link: &[0; 32],
                cursor: "c",
                pages: &[],
                state_bytes: 0,
                rows: None,
            },
            1,
        )
        .unwrap();
    let (old, new) = ([7; 32], [8; 32]);
    assert!(manifests_to_resign(&store, &old).is_empty(), "the first key it signs with");
    assert!(manifests_to_resign(&store, &old).is_empty(), "the same key again");
    let marked = manifests_to_resign(&store, &new);
    assert_eq!(marked, HashSet::from([with]), "only the stream with a manifest");
    assert_eq!(manifests_to_resign(&store, &new), marked, "kept across a restart");
    save_resign(&store, &HashSet::new());
    assert!(manifests_to_resign(&store, &new).is_empty(), "done");
}

fn row(tail_records: u64, updated_ms: u64, tail_since_ms: Option<u64>, checkpoint_ms: Option<u64>) -> Row {
    Row {
        stream: StreamId([1; 32]),
        kind: Kind::Session,
        source: "claude".into(),
        id: "s".into(),
        epoch: 0,
        name_epoch: None,
        next_seq: tail_records,
        link: [0; 32],
        cursor: String::new(),
        pending: None,
        manifest_upto: None,
        pages: Vec::new(),
        tail_records,
        tail_bytes: 100,
        state_bytes: 1000,
        checkpoint_ms,
        tail_since_ms,
        updated_ms,
    }
}

/// The writer seals only under the newest epoch in `machine-keys.json`
/// that the chain committed: whatever the file says, a key the chain has
/// not committed is not used.
#[test]
fn only_keys_the_chain_committed_reach_the_writer() {
    let keys: BTreeMap<u32, zeroize::Zeroizing<[u8; 32]>> = [(0, [1u8; 32]), (1, [2; 32]), (5, [9; 32])]
        .into_iter()
        .map(|(e, k)| (e, zeroize::Zeroizing::new(k)))
        .collect();
    let check: KeyCheck = Arc::new(|epoch, key: &[u8; 32]| (epoch == 0 && key == &[1; 32]) || (epoch == 1 && key == &[2; 32]));
    let kept = committed_only(keys, &check);
    assert_eq!(
        kept.keys().copied().collect::<Vec<_>>(),
        vec![0, 1],
        "epoch 5 (a leftover) is not sealed under"
    );
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(Store::at(&dir.path().join("streams.db")), ed25519_dalek::SigningKey::from_bytes(&[3; 32]));
    for (epoch, key) in kept {
        writer.add_key(epoch, key);
    }
    assert_eq!(writer.current().map(|(e, _)| e), Some(1));
}

const DAY: u64 = retention::DAY_MS;

/// `n` items of about 8 KB, the first `old` dated `old_ms`, the rest `new_ms`.
fn dated_items(n: usize, old: usize, old_ms: u64, new_ms: u64) -> TestItems {
    TestItems::of(
        (0..n)
            .map(|i| {
                let at = ms_iso(if i < old { old_ms } else { new_ms });
                serde_json::json!({
                    "role": "assistant", "kind": "text", "text": format!("{i}:{}", "x".repeat(8000)),
                    "detail": null, "toolName": null, "meta": null, "isError": false, "question": null,
                    "timestamp": at, "truncated": false,
                })
            })
            .collect(),
    )
}

/// The page refs a writer would keep for `plan` (a new page named
/// `p<from>-<to>`, a window page `w<from>`).
fn refs(plan: &Plan) -> Vec<PageRef> {
    plan.pages
        .iter()
        .map(|spec| match spec {
            PageSpec::Reuse(r) => r.clone(),
            PageSpec::New {
                body,
                from,
                to,
                fp,
                last_ms,
                window,
            } => PageRef {
                hash: if *window { format!("w{from}") } else { format!("p{from}-{to}") },
                from: *from,
                to: *to,
                fp: fp.clone(),
                epoch: 0,
                window: *window,
                last_ms: *last_ms,
                size: body.len() as u64,
            },
        })
        .collect()
}

fn kinds(plan: &Plan) -> Vec<String> {
    plan.pages
        .iter()
        .map(|p| match p {
            PageSpec::Reuse(r) => format!("reuse {}", r.hash),
            PageSpec::New { from, to, window: true, .. } => format!("window {from}..{to}"),
            PageSpec::New { from, to, .. } => format!("new {from}..{to}"),
        })
        .collect()
}

fn body_of(plan: &Plan, i: usize) -> Value {
    match &plan.pages[i] {
        PageSpec::New { body, .. } => serde_json::from_slice(body).unwrap(),
        PageSpec::Reuse(r) => panic!("page {i} is reused ({})", r.hash),
    }
}

/// Relay-and-plans §3.4.2: a long live session's checkpoint drops the
/// pages all of whose entries are older than the window, keeps the rest
/// as they were, and starts with a window-start page.
#[test]
fn a_long_live_session_drops_its_old_pages_and_starts_with_a_window_page() {
    let now = 100 * DAY;
    let old_ms = now - 20 * DAY;
    let path = std::path::Path::new("/tmp/long.jsonl");
    // 30 items, 0..20 three weeks old, 20..30 an hour old; 7 to a page.
    let transcript = TestTranscript::new(path, dated_items(30, 20, old_ms, now - 3_600_000));
    let chain = transcript.chain.0.clone();
    let mut r = row(0, 1, None, None);
    r.manifest_upto = Some(0);

    // Before any plan: the whole of it, no window page.
    let (plan, base) = session_plan(
        &r,
        &transcript,
        SessionPlanRequest {
            sig: "sig",
            start: 0,
            upto: 0,
            mode: SessionPlanMode::Rebase,
            cutoff: None,
            epoch: Some(0),
        },
    );
    assert_eq!(base, 0);
    assert_eq!(kinds(&plan), ["new 0..7", "new 7..14", "new 14..21", "new 21..28", "new 28..30"]);
    r.pages = refs(&plan);
    assert_eq!(r.pages[0].last_ms, Some(old_ms), "each page knows its newest entry");
    assert_eq!(r.pages[2].last_ms, Some(now - 3_600_000));
    assert!(retention::trim_due(&r, retention::trim_cutoff(Some(&plan_of(7)), now), 0, now));

    // A 7-day plan: the two pages wholly older go, the page holding item 20
    // stays whole (so the copy starts at 14), nothing kept is uploaded again.
    let cutoff = Some(now - 7 * DAY);
    let (plan, base) = session_plan(
        &r,
        &transcript,
        SessionPlanRequest {
            sig: "sig",
            start: 0,
            upto: 3,
            mode: SessionPlanMode::Compact,
            cutoff,
            epoch: Some(0),
        },
    );
    assert_eq!(base, 14);
    assert_eq!(
        kinds(&plan),
        ["window 14..14", "reuse p14-21", "reuse p21-28", "reuse p28-30", "new 30..30"]
    );
    let window = body_of(&plan, 0);
    assert_eq!(window["fromIndex"], 14);
    assert_eq!(window["endIndex"], 14);
    assert_eq!(window["items"], serde_json::json!([]));
    assert_eq!(window["base"], 14);
    assert_eq!(window["before"], ms_iso(old_ms), "the newest entry left out");
    assert_eq!(window["fp"], encode_fp(&chain[14]));
    assert_eq!(SessionCursor::parse(&plan.cursor).unwrap().start, 14);

    // The next checkpoint reuses the window page too; so does one without
    // a plan any more (the copy does not grow back by itself).
    r.pages = refs(&plan);
    for cutoff in [cutoff, None] {
        let (again, base) = session_plan(
            &r,
            &transcript,
            SessionPlanRequest {
                sig: "sig",
                start: 14,
                upto: 3,
                mode: SessionPlanMode::Compact,
                cutoff,
                epoch: Some(0),
            },
        );
        assert_eq!(base, 14);
        assert_eq!(kinds(&again)[..4], ["reuse w14", "reuse p14-21", "reuse p21-28", "reuse p28-30"]);
    }
    // A new epoch reuses nothing.
    let (other, _) = session_plan(
        &r,
        &transcript,
        SessionPlanRequest {
            sig: "sig",
            start: 14,
            upto: 3,
            mode: SessionPlanMode::Compact,
            cutoff,
            epoch: Some(1),
        },
    );
    assert!(other.pages.iter().all(|p| matches!(p, PageSpec::New { .. })));

    // A rebuild (or a first upload) trims to the item: the copy starts at 20.
    let (rebuilt, base) = session_plan(
        &r,
        &transcript,
        SessionPlanRequest {
            sig: "sig",
            start: 0,
            upto: 9,
            mode: SessionPlanMode::Rebase,
            cutoff,
            epoch: Some(0),
        },
    );
    assert_eq!(base, 20);
    assert_eq!(kinds(&rebuilt), ["window 20..20", "new 20..27", "new 27..30"]);
    assert_eq!(body_of(&rebuilt, 0)["base"], 20);
    assert_eq!(copy_start(&transcript.items, cutoff), (20, true));
    assert_eq!(copy_start(&transcript.items, None), (0, false));
    // A session all within the window is not touched.
    let young = TestTranscript::new(path, dated_items(10, 0, 0, now));
    let (plan, base) = session_plan(
        &r,
        &young,
        SessionPlanRequest {
            sig: "sig",
            start: 0,
            upto: 0,
            mode: SessionPlanMode::Rebase,
            cutoff,
            epoch: Some(0),
        },
    );
    assert_eq!(base, 0);
    assert!(!kinds(&plan).iter().any(|k| k.starts_with("window")));
}

fn plan_of(days: u64) -> HubPlan {
    HubPlan {
        plan: "free".into(),
        retention_days: days,
        storage_bytes: None,
        usage_bytes: 0,
        machine_usage_bytes: None,
        grace_until_ms: None,
        received_ms: 0,
    }
}

#[test]
fn tails_are_compacted_when_big_idle_old_or_asked_for() {
    let min = 60_000;
    let when = Compaction {
        records: 128,
        every: COMPACT_EVERY,
        idle: COMPACT_IDLE,
        oldest: COMPACT_OLDEST,
    };
    let now = 100 * min;
    // A small tail written to a minute ago: not yet.
    assert!(!when.due(&row(3, now - min, Some(now - 2 * min), None), now, false));
    // Idle five minutes.
    assert!(when.due(&row(3, now - 5 * min, Some(now - 6 * min), None), now, false));
    // Busy, but its oldest record is half an hour old.
    assert!(when.due(&row(3, now - 1000, Some(now - 30 * min), None), now, false));
    // Big.
    assert!(when.due(&row(128, now, Some(now), None), now, false));
    // Not twice within a minute (a failing checkpoint is not retried every tick)…
    assert!(!when.due(&row(3, now - 5 * min, Some(now - 6 * min), Some(now - 1000)), now, false));
    // …unless the hub refused an append for it.
    assert!(when.due(&row(3, now, Some(now), Some(now - 1000)), now, true));
    // Nothing to compact.
    assert!(!when.due(&row(0, now - 60 * min, None, None), now, false));
}

use super::*;
use droppen_sessions::loader::fingerprint_chain;
use droppen_sessions::util::{make_item, ItemKind, Role};

fn items(n: usize) -> Vec<TranscriptItem> {
    (0..n)
        .map(|i| make_item(Role::User, ItemKind::Text, &format!("item {i}"), None))
        .collect()
}

#[test]
fn a_page_is_the_last_two_hundred_items() {
    let all = items(250);
    let page = transcript_page(&all, all.len());
    assert_eq!(page.start_index, 50);
    assert_eq!(page.end_index, 250);
    assert_eq!(page.items.len(), SESSION_PAGE_SIZE);
    assert!(page.has_more_before);

    let earlier = transcript_page(&all, 50);
    assert_eq!((earlier.start_index, earlier.end_index), (0, 50));
    assert!(!earlier.has_more_before);
}

fn range_of(page: &TranscriptPage) -> (usize, usize, usize, bool) {
    (page.start_index, page.end_index, page.items.len(), page.has_more_before)
}

#[test]
fn a_range_is_every_item_from_where_it_reaches_back_to() {
    let all = items(3000);
    let page = transcript_range(&all, 1200, 2800);
    assert_eq!(range_of(&page), (1200, 2800, 1600, true));
    assert_eq!(page.items[0].text, "item 1200");
    assert_eq!(page.items[1599].text, "item 2799");
    assert_eq!(page.total_items, 3000);
    assert_eq!(range_of(&transcript_range(&all, 0, 1500)), (0, 1500, 1500, false), "back to the start");
}

#[test]
fn a_range_is_never_less_than_the_page() {
    let all = items(3000);
    let page = transcript_page(&all, 2800);
    for from in [2700, 2799, 2800, 5000] {
        let range = transcript_range(&all, from, 2800);
        assert_eq!(range_of(&range), range_of(&page), "from {from}");
    }
    // `before` past the end is clamped, as for a page.
    assert_eq!(range_of(&transcript_range(&all, 2500, 9000)), (2500, 3000, 500, true));
    assert_eq!(range_of(&transcript_range(&all, 0, 50)), range_of(&transcript_page(&all, 50)));
}

#[test]
fn a_range_past_the_item_cap_is_its_newest_part() {
    let all = items(6000);
    let page = transcript_range(&all, 100, 5000);
    assert_eq!(range_of(&page), (5000 - MAX_HISTORY_ITEMS, 5000, MAX_HISTORY_ITEMS, true));
    // The next request picks up where this one stopped.
    let next = transcript_range(&all, 100, page.start_index);
    assert_eq!(range_of(&next), (1000, 3000, MAX_HISTORY_ITEMS, true));
    assert_eq!(range_of(&transcript_range(&all, 100, next.start_index)), (100, 1000, 900, true));
}

#[test]
fn a_range_past_the_byte_cap_is_its_newest_part_but_never_less_than_the_page() {
    // 2 KiB of text an item: about four hundred and fifty items to the byte cap.
    let all = heavy(1500, 2048);
    let page = transcript_range(&all, 0, 1500);
    assert!(sent_len(&page.items) <= MAX_HISTORY_BYTES, "{}", sent_len(&page.items));
    assert!(page.items.len() > SESSION_PAGE_SIZE && page.items.len() < 1500, "{}", page.items.len());
    assert!(sent_len(&all[page.start_index - 1..1500]) > MAX_HISTORY_BYTES, "as many as fit");
    assert_eq!((page.end_index, page.has_more_before), (1500, true));
    assert!(page.items[0].text.starts_with(&format!("{:05}", page.start_index)));

    // A page heavier than the cap on its own is sent whole, as it always was, and nothing more.
    let all = heavy(400, 8 * 1024);
    assert!(sent_len(&all[200..]) > MAX_HISTORY_BYTES);
    assert_eq!(range_of(&transcript_range(&all, 0, 400)), range_of(&transcript_page(&all, 400)));
}

/// The byte cap is on the JSON array the items are sent as, to the byte:
/// its brackets, every item, and a comma between each two. A range whose
/// array would be exactly the cap is sent; one byte more and its oldest
/// item is left for the next request.
#[test]
fn the_byte_cap_counts_the_array_exactly() {
    // 4000 bytes of text an item: the cap falls about 250 items back,
    // past the 200 of the page.
    let (from, end) = (349, 600);
    for (over, start) in [(0, from), (1, from + 1)] {
        let mut all = heavy(end, 4000);
        let short = MAX_HISTORY_BYTES + over - sent_len(&all[from..]);
        all[from].text.push_str(&"y".repeat(short));
        assert_eq!(sent_len(&all[from..]), MAX_HISTORY_BYTES + over);
        let page = transcript_range(&all, 0, end);
        assert_eq!(page.start_index, start, "an array of the cap {over:+} bytes");
        assert!(sent_len(&page.items) <= MAX_HISTORY_BYTES);
    }
}

#[test]
fn a_range_stops_at_whichever_cap_it_meets_first() {
    // Light items: two thousand of them are well under the bytes, and the item cap stops it.
    let light = items(5000);
    assert!(sent_len(&light[3000..]) < MAX_HISTORY_BYTES);
    assert_eq!(range_of(&transcript_range(&light, 0, 5000)), (3000, 5000, MAX_HISTORY_ITEMS, true));

    // Light at the end and heavy further back, all within the item cap's
    // reach: the bytes stop it first, in the heavy part.
    let mut mixed = items(3000);
    for item in &mut mixed[..2000] {
        item.text = "x".repeat(4096);
    }
    let page = transcript_range(&mixed, 0, 3000);
    assert!(page.start_index > 1000 && page.start_index < 2000, "{}", page.start_index);
    assert!(page.items.len() < MAX_HISTORY_ITEMS);
    assert!(sent_len(&page.items) <= MAX_HISTORY_BYTES);
    assert!(sent_len(&mixed[page.start_index - 1..]) > MAX_HISTORY_BYTES, "as many as fit");

    // Both bind on the same request: heavy past the item cap's reach, so
    // whichever is nearer wins and neither is exceeded.
    for size in [64, 256, 512, 1024] {
        let all = heavy(5000, size);
        let page = transcript_range(&all, 0, 5000);
        assert!(page.items.len() <= MAX_HISTORY_ITEMS, "{size}");
        assert!(sent_len(&page.items) <= MAX_HISTORY_BYTES, "{size}");
        let at_item_cap = page.items.len() == MAX_HISTORY_ITEMS;
        assert!(
            at_item_cap || sent_len(&all[page.start_index - 1..]) > MAX_HISTORY_BYTES,
            "{size}: stopped by one of the two"
        );
    }
}

/// `n` items of `size` bytes of text, each led by its index.
fn heavy(n: usize, size: usize) -> Vec<TranscriptItem> {
    (0..n)
        .map(|i| make_item(Role::User, ItemKind::Text, &format!("{i:05} {}", "x".repeat(size)), None))
        .collect()
}

/// How many bytes `items` are sent as.
fn sent_len(items: &[TranscriptItem]) -> usize {
    serde_json::to_vec(items).expect("json").len()
}

#[test]
fn truncation_keeps_the_head_and_the_tail() {
    let (kept, omitted) = truncate_items(&items(HEAD_KEEP + TAIL_KEEP + 7));
    assert_eq!(kept.len(), HEAD_KEEP + TAIL_KEEP);
    assert_eq!(omitted, 7);
    assert_eq!(kept[0].text, "item 0");
    assert_eq!(kept[HEAD_KEEP].text, format!("item {}", 7 + HEAD_KEEP));

    let (kept, omitted) = truncate_items(&items(10));
    assert_eq!((kept.len(), omitted), (10, 0));
}

fn transcript_at(path: &str, items: Vec<TranscriptItem>) -> Transcript {
    Transcript::parsed(Path::new(path), items)
}

/// What a client holding everything through the end of `transcript` would
/// reconnect with.
fn marker_of(transcript: &Transcript) -> ResumeFrom {
    ResumeFrom {
        since: transcript.len(),
        fp: transcript.prefix_fp(),
    }
}

fn rewritten(mut all: Vec<TranscriptItem>, index: usize) -> Vec<TranscriptItem> {
    all[index].text = format!("{} (rewritten)", all[index].text);
    all
}

/// The resume decision, row by row.
#[test]
fn a_resume_is_a_delta_from_the_overlap_only_when_the_prefix_still_matches() {
    let held = transcript_at("/t/s.jsonl", items(100));
    let marker = marker_of(&held);

    // Same file, grown: a delta that re-sends the overlap.
    let grown = transcript_at("/t/s.jsonl", items(110));
    assert_eq!(resume_point(grown.chain(), &marker), Some(100 - RESUME_OVERLAP));
    // Same file, unchanged: still the overlap, so a tail item rewritten
    // while the client was away is delivered.
    let tail_rewritten = transcript_at("/t/s.jsonl", rewritten(items(100), 99));
    assert_eq!(resume_point(tail_rewritten.chain(), &marker), Some(100 - RESUME_OVERLAP));

    // An item the client holds outside the overlap was rewritten.
    let prefix_rewritten = transcript_at("/t/s.jsonl", rewritten(items(110), 50));
    assert_eq!(resume_point(prefix_rewritten.chain(), &marker), None, "fp mismatch");
    // Another file with the very same items: an adoption's copy.
    let elsewhere = transcript_at("/t/other.jsonl", items(110));
    assert_eq!(resume_point(elsewhere.chain(), &marker), None, "file replaced");
    // Shortened past the overlap: the fingerprinted prefix is gone.
    let shortened = transcript_at("/t/s.jsonl", items(90));
    assert_eq!(resume_point(shortened.chain(), &marker), None, "file shortened");
    // Shortened within it: still exactly placeable, and the delta ends
    // before the client's window did, which truncates it.
    let trimmed_tail = transcript_at("/t/s.jsonl", items(99));
    assert_eq!(resume_point(trimmed_tail.chain(), &marker), Some(100 - RESUME_OVERLAP));
    // Too far behind.
    let far = transcript_at("/t/s.jsonl", items(100 + MAX_RESUME_ITEMS));
    assert_eq!(resume_point(far.chain(), &marker), None, "too far behind");
    let just = transcript_at("/t/s.jsonl", items(100 - RESUME_OVERLAP + MAX_RESUME_ITEMS));
    assert_eq!(resume_point(just.chain(), &marker), Some(100 - RESUME_OVERLAP));
    // A garbled marker.
    let garbled = ResumeFrom {
        fp: "nope".into(),
        ..marker.clone()
    };
    assert_eq!(resume_point(grown.chain(), &garbled), None);
    // A window shorter than the overlap resumes from the very start.
    let tiny = transcript_at("/t/s.jsonl", items(2));
    assert_eq!(resume_point(grown.chain(), &marker_of(&tiny)), Some(0));
}

/// The marker parses leniently: bad input is no marker, never an error.
#[test]
fn a_malformed_resume_marker_is_no_marker() {
    assert_eq!(
        ResumeFrom::parse(Some("12"), Some("abc")),
        Some(ResumeFrom { since: 12, fp: "abc".into() })
    );
    assert_eq!(ResumeFrom::parse(Some("-1"), Some("abc")), None);
    assert_eq!(ResumeFrom::parse(Some("x"), Some("abc")), None);
    assert_eq!(ResumeFrom::parse(Some("12"), Some("")), None);
    assert_eq!(ResumeFrom::parse(Some("12"), None), None);
    assert_eq!(ResumeFrom::parse(None, Some("abc")), None);
    assert_eq!(ResumeFrom::parse(Some("12"), Some(&"a".repeat(65))), None);
}

/// A live delta starts at the first item that changed, not at the old end,
/// so an item the parser rewrote in place is re-sent instead of lost.
#[test]
fn a_live_delta_starts_at_the_first_changed_item() {
    let sent = transcript_at("/t/s.jsonl", items(50));
    let appended = transcript_at("/t/s.jsonl", items(53));
    assert_eq!(live_delta_from(sent.chain(), appended.chain()), Some(50), "a pure append");

    let mut modified = rewritten(items(50), 49);
    modified.extend(items(53).drain(50..));
    let modified = transcript_at("/t/s.jsonl", modified);
    assert_eq!(live_delta_from(sent.chain(), modified.chain()), Some(49), "the tail item comes again");

    let shrunk = transcript_at("/t/s.jsonl", items(40));
    assert_eq!(
        live_delta_from(sent.chain(), shrunk.chain()),
        Some(40),
        "a truncation is an empty delta from the new end"
    );

    let elsewhere = transcript_at("/t/other.jsonl", items(53));
    assert_eq!(live_delta_from(sent.chain(), elsewhere.chain()), None, "another file is a reset");

    let deep = transcript_at("/t/s.jsonl", rewritten(items(50 + MAX_DELTA_ITEMS), 2));
    assert_eq!(live_delta_from(sent.chain(), deep.chain()), None, "a change too far back is a reset");
}

#[test]
fn the_common_prefix_is_exact_at_every_split() {
    let base = items(37);
    for split in 0..=37 {
        let mut other = base.clone();
        if split < 37 {
            other[split].text.push('!');
        }
        let a = fingerprint_chain(Path::new("/t/s.jsonl"), &base);
        let b = fingerprint_chain(Path::new("/t/s.jsonl"), &other);
        assert_eq!(common_prefix(&a, &b), Some(split), "split at {split}");
        assert_eq!(common_prefix(&a, &b[..=split.min(20)]), Some(split.min(20)));
    }
}

/// The frame a live client is handed for a modified tail item: the item
/// again, then what was appended, with the new resume marker.
#[tokio::test]
async fn a_live_delta_with_a_modified_tail_item_carries_it_again() {
    let registry = FeedRegistry::new();
    let (tx, rx) = broadcast::channel(8);
    let held = transcript_at("/t/live.jsonl", items(10));
    let latest: Latest = Arc::new(Mutex::new(("sig-1".to_string(), Arc::new(transcript_at("/t/live.jsonl", items(10))))));
    let mut attachment = FeedAttachment {
        registry,
        key: "claude/live".to_string(),
        rx,
        latest,
        sent_sig: "sig-1".to_string(),
        sent: Arc::new(held),
        latest_draft: Arc::default(),
        owed: None,
    };

    let mut next = rewritten(items(10), 9);
    next.extend(items(12).drain(10..));
    let next = Arc::new(transcript_at("/t/live.jsonl", next));
    tx.send(Broadcast::Transcript {
        sig: "sig-2".to_string(),
        transcript: next.clone(),
    })
    .expect("send");

    let frame: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(frame["type"], "delta", "{frame}");
    assert_eq!(frame["fromIndex"], 9);
    assert_eq!(frame["items"][0]["text"], "item 9 (rewritten)");
    assert_eq!(frame["items"].as_array().map(Vec::len), Some(3));
    assert_eq!(frame["endIndex"], 12);
    assert_eq!(frame["totalItems"], 12);
    assert_eq!(frame["previousSig"], "sig-1");
    assert_eq!(frame["prefixFp"], next.prefix_fp());
    assert_eq!(attachment.sent.chain().len(), 13, "the client now holds the new version");
}

/// `n` messages of the agent's, the sixth naming `report`, read with the
/// files under `home` as they are now.
async fn mentioning(home: &Path, report: &Path, n: usize) -> Arc<Transcript> {
    let mut all: Vec<TranscriptItem> = (0..n)
        .map(|i| make_item(Role::Assistant, ItemKind::Text, &format!("item {i}"), None))
        .collect();
    all[5].text = format!("wrote `{}`", report.display());
    droppen_sessions::mentions::annotate_mentioned_files(home, &mut all, None, droppen_sessions::mentions::no_citations).await;
    Arc::new(transcript_at("/t/chips.jsonl", all))
}

/// A file written after the message that names it gives that message a
/// chip on the next parse, and the chain does not move: a watching client
/// is sent the item again all the same, and again when the file goes.
#[tokio::test]
async fn a_chip_that_comes_or_goes_reaches_a_live_client() {
    let home = tempfile::tempdir().expect("tempdir");
    let report = home.path().join("report.md");
    let held = mentioning(home.path(), &report, 10).await;
    let latest: Latest = Arc::new(Mutex::new(("sig-1".to_string(), held.clone())));
    let (tx, mut attachment) = lapped_attachment(&latest, &held);

    std::fs::write(&report, "# report").expect("write");
    let written = mentioning(home.path(), &report, 12).await;
    assert_eq!(written.fp_at(10), held.fp_at(10), "the chain did not move");
    tx.send(Broadcast::Transcript {
        sig: "sig-2".to_string(),
        transcript: written,
    })
    .expect("send");
    let frame: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(frame["type"], "delta", "{frame}");
    assert_eq!(frame["fromIndex"], 5, "from the item whose chip came");
    assert_eq!(frame["items"][0]["files"][0]["name"], "report.md");
    assert_eq!(frame["endIndex"], 12);

    std::fs::remove_file(&report).expect("remove");
    tx.send(Broadcast::Transcript {
        sig: "sig-3".to_string(),
        transcript: mentioning(home.path(), &report, 13).await,
    })
    .expect("send");
    let frame: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(frame["type"], "delta", "{frame}");
    assert_eq!(frame["fromIndex"], 5, "and from it again when it went");
    assert!(frame["items"][0].get("files").is_none(), "{frame}");
    assert_eq!(frame["endIndex"], 13);
}

/// Further back than a delta reaches, a chip is no reason for a reset: the
/// delta starts where the chain says, and the client keeps the chip it
/// was sent until it reads the item again.
#[tokio::test]
async fn a_chip_further_back_than_a_delta_reaches_is_no_reset() {
    let home = tempfile::tempdir().expect("tempdir");
    let report = home.path().join("report.md");
    let held = mentioning(home.path(), &report, MAX_DELTA_ITEMS + 10).await;
    std::fs::write(&report, "# report").expect("write");
    let written = mentioning(home.path(), &report, MAX_DELTA_ITEMS + 12).await;
    assert!(written.items[5].files.is_some());
    assert_eq!(live_delta(&held, &written), Some(MAX_DELTA_ITEMS + 10));
}

/// A client reconnecting across a chip change resumes: the marker it holds
/// is a fingerprint, and the chip is not in it.
#[tokio::test]
async fn a_chip_that_came_is_no_reason_to_reset_a_resuming_client() {
    let home = tempfile::tempdir().expect("tempdir");
    let report = home.path().join("report.md");
    let held = mentioning(home.path(), &report, 10).await;
    let marker = marker_of(&held);
    std::fs::write(&report, "# report").expect("write");
    let written = mentioning(home.path(), &report, 12).await;

    assert_eq!(resume_point(written.chain(), &marker), Some(10 - RESUME_OVERLAP));
    let frame: Value = serde_json::from_str(&resume_frame("sig-2", &written, &marker).expect("a resume")).expect("json");
    assert_eq!(frame["type"], "delta", "{frame}");
    assert_eq!(frame["fromIndex"], 10 - RESUME_OVERLAP);
    assert_eq!(frame["endIndex"], 12);
}

/// History paging checks the prefix it depends on and nothing else.
#[test]
fn history_tolerates_growth_but_not_a_changed_prefix() {
    let held = transcript_at("/t/h.jsonl", items(300));
    let start_fp = held.fp_at(100).expect("in range");
    let marker = marker_of(&held);

    let grown = transcript_at("/t/h.jsonl", items(350));
    assert!(history_anchor_holds(&grown, 100, &start_fp, None), "the session grew");
    let tail_rewritten = transcript_at("/t/h.jsonl", rewritten(items(350), 299));
    assert!(history_anchor_holds(&tail_rewritten, 100, &start_fp, None));
    let window_rewritten = transcript_at("/t/h.jsonl", rewritten(items(350), 150));
    assert!(
        history_anchor_holds(&window_rewritten, 100, &start_fp, None),
        "a change inside the client's window is the socket's business, not the page's"
    );
    let prefix_rewritten = transcript_at("/t/h.jsonl", rewritten(items(350), 50));
    assert!(
        !history_anchor_holds(&prefix_rewritten, 100, &start_fp, None),
        "the page's own prefix changed"
    );
    let shrunk = transcript_at("/t/h.jsonl", items(80));
    assert!(!history_anchor_holds(&shrunk, 100, &start_fp, None));

    // The resume marker as the anchor, for a window that trimmed its start.
    assert!(history_anchor_holds(&grown, 100, &marker.fp, Some(marker.since)));
    assert!(!history_anchor_holds(&prefix_rewritten, 100, &marker.fp, Some(marker.since)));
    assert!(
        !history_anchor_holds(&grown, marker.since, &marker.fp, Some(marker.since)),
        "a marker that does not reach `before` proves nothing about it"
    );
}

fn lapped_attachment(latest: &Latest, held: &Transcript) -> (broadcast::Sender<Broadcast>, FeedAttachment) {
    let (tx, rx) = broadcast::channel(2);
    let attachment = FeedAttachment {
        registry: FeedRegistry::new(),
        key: "claude/lapped".to_string(),
        rx,
        latest: latest.clone(),
        sent_sig: "sig-1".to_string(),
        sent: Arc::new(held.prefix(held.len())),
        latest_draft: Arc::default(),
        owed: None,
    };
    (tx, attachment)
}

/// A client the broadcast buffer lapped missed frames, and waiting for the
/// next transcript change to catch it up means waiting forever on a session
/// that has finished. What it holds is still known exactly, so that is a
/// delta when it fits and a reset when it does not.
#[tokio::test]
async fn a_lapped_client_is_caught_up_at_once_rather_than_on_the_next_change() {
    let held = transcript_at("/t/lapped.jsonl", items(3));
    let latest: Latest = Arc::new(Mutex::new(("sig-1".to_string(), Arc::new(transcript_at("/t/lapped.jsonl", items(3))))));
    let (tx, mut attachment) = lapped_attachment(&latest, &held);

    // Five frames through a two-frame buffer: the receiver is lapped.
    for n in 0..5 {
        let _ = tx.send(Broadcast::State(Arc::from(format!(r#"{{"type":"state","n":{n}}}"#).as_str())));
    }
    // Meanwhile the watcher has read a longer transcript.
    *latest.lock().expect("latest") = ("sig-2".to_string(), Arc::new(transcript_at("/t/lapped.jsonl", items(7))));

    let frame = attachment.next_frame().await.expect("a frame");
    let value: Value = serde_json::from_str(&frame).expect("json");
    assert_eq!(value["type"], "delta", "what it missed is known, got {frame}");
    assert_eq!(value["sig"], "sig-2");
    assert_eq!(value["fromIndex"], 3);
    assert_eq!(value["endIndex"], 7);
    assert_eq!(attachment.sent.chain().len(), 8, "the client is now up to date");

    // And when the file under it was replaced, nothing it holds is reusable.
    let (tx, mut attachment) = lapped_attachment(&latest, &held);
    for n in 0..5 {
        let _ = tx.send(Broadcast::State(Arc::from(format!(r#"{{"type":"state","n":{n}}}"#).as_str())));
    }
    *latest.lock().expect("latest") = ("sig-3".to_string(), Arc::new(transcript_at("/t/replaced.jsonl", items(7))));
    let value: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(value["type"], "reset", "{value}");
    assert_eq!(value["totalItems"], 7);
    assert!(value["startFp"].is_string() && value["prefixFp"].is_string(), "{value}");
}

/// A client handed a delta it could not place asks again over the socket;
/// the answer is a delta that fits when its marker holds, a reset otherwise.
#[tokio::test]
async fn a_resync_request_is_answered_with_a_fitting_delta_or_a_reset() {
    let client_holds = transcript_at("/t/resync.jsonl", items(20));
    let latest: Latest = Arc::new(Mutex::new(("sig-9".to_string(), Arc::new(transcript_at("/t/resync.jsonl", items(25))))));
    // What the server *thinks* the client holds is wrong — that is the
    // whole reason it asked — so it must not matter.
    let (_tx, mut attachment) = lapped_attachment(&latest, &transcript_at("/t/resync.jsonl", items(24)));

    let marker = marker_of(&client_holds);
    let request = serde_json::json!({"type": "resync", "since": marker.since, "fp": marker.fp}).to_string();
    let value: Value = serde_json::from_str(&attachment.client_frame(&request).expect("answered")).expect("json");
    assert_eq!(value["type"], "delta", "{value}");
    assert_eq!(value["fromIndex"], 20 - RESUME_OVERLAP);
    assert_eq!(value["endIndex"], 25);
    assert_eq!(attachment.sent_sig, "sig-9");
    assert_eq!(attachment.sent.chain().len(), 26, "re-based on the answer");

    let stale = serde_json::json!({"type": "resync", "since": 20, "fp": "stale"}).to_string();
    let value: Value = serde_json::from_str(&attachment.client_frame(&stale).expect("answered")).expect("json");
    assert_eq!(value["type"], "reset", "{value}");

    let bare = r#"{"type":"resync"}"#;
    let value: Value = serde_json::from_str(&attachment.client_frame(bare).expect("answered")).expect("json");
    assert_eq!(value["type"], "reset", "no marker asks for a fresh window");

    assert_eq!(attachment.client_frame(r#"{"type":"hello"}"#), None, "anything else is ignored");
    assert_eq!(attachment.client_frame("not json"), None);
}

/// A watcher that gives up must not leave its entry behind: the next attach
/// would subscribe to a sender nobody is holding any more.
#[tokio::test]
async fn a_stopped_watcher_forgets_its_registry_entry() {
    let registry = FeedRegistry::new();
    let (tx, _rx) = broadcast::channel(4);
    let key = "claude/gone".to_string();
    registry.feeds.lock().expect("registry").insert(
        key.clone(),
        Feed {
            tx: tx.clone(),
            cancel: CancellationToken::new(),
            clients: 1,
            latest: Arc::new(Mutex::new((String::new(), Arc::new(transcript_at("/t/gone.jsonl", vec![]))))),
            latest_draft: Arc::default(),
            poke: Arc::new(tokio::sync::Notify::new()),
        },
    );

    registry.stop(&key, &tx);
    assert!(registry.is_empty(), "the dead feed must be gone");

    // A feed that re-took the key in the meantime is left alone.
    let (fresh, _rx) = broadcast::channel(4);
    registry.feeds.lock().expect("registry").insert(
        key.clone(),
        Feed {
            tx: fresh.clone(),
            cancel: CancellationToken::new(),
            clients: 1,
            latest: Arc::new(Mutex::new((String::new(), Arc::new(transcript_at("/t/gone.jsonl", vec![]))))),
            latest_draft: Arc::default(),
            poke: Arc::new(tokio::sync::Notify::new()),
        },
    );
    registry.stop(&key, &tx);
    assert_eq!(registry.len(), 1, "a late teardown must not take the replacement with it");
}

#[test]
fn a_fingerprint_covers_exactly_its_prefix() {
    let all = items(5);
    let path = Path::new("/t/fp.jsonl");
    let chain = fingerprint_chain(path, &all);
    assert_eq!(chain.len(), 6, "one link per prefix, the empty one included");
    assert_eq!(chain[3], fingerprint_chain(path, &all[..3])[3]);
    assert_ne!(chain[3], chain[4]);
    assert_ne!(
        chain[3],
        fingerprint_chain(Path::new("/t/other.jsonl"), &all)[3],
        "the file is part of it"
    );
    assert_eq!(encode_fp(&chain[3]).len(), 22, "short enough for a query string");
}

/// The `thinking_tokens` line claude prints with each chunk of a think.
fn thinking(tokens: u64) -> Value {
    serde_json::json!({"type": "system", "subtype": "thinking_tokens", "estimated_tokens": tokens})
}

fn append(file: &Path, text: &str) {
    let mut handle = std::fs::OpenOptions::new().append(true).open(file).expect("open");
    std::io::Write::write_all(&mut handle, text.as_bytes()).expect("append");
}

/// A draft rides beside the transcript and is never part of it: the frame
/// carries none of the transcript's markers, and the window a client holds
/// — what its next delta is cut against — is exactly what it was.
#[tokio::test]
async fn a_draft_frame_never_moves_the_window_a_client_holds() {
    let held = transcript_at("/t/drafted.jsonl", items(10));
    let latest: Latest = Arc::new(Mutex::new(("sig-1".to_string(), Arc::new(transcript_at("/t/drafted.jsonl", items(10))))));
    let (tx, mut attachment) = lapped_attachment(&latest, &held);

    let mut draft = Draft::default();
    droppen_provider::drafts::apply(&mut draft, &thinking(42));
    let frame = draft_frame(&draft);
    tx.send(Broadcast::Draft(Arc::from(frame.as_str()))).expect("send");
    let got: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(got["type"], "draft");
    assert_eq!(got["blocks"], serde_json::json!([{"index": 0, "kind": "thinking", "thinkingTokens": 42}]));
    for marker in ["sig", "endIndex", "totalItems", "prefixFp", "startFp", "items", "fromIndex"] {
        assert!(got.get(marker).is_none(), "a draft must not carry `{marker}`: {got}");
    }
    assert_eq!(attachment.sent_sig, "sig-1");
    assert_eq!(attachment.sent.chain().len(), 11, "the window held is untouched");

    // The next transcript frame is the delta it would have been anyway.
    let next = Arc::new(transcript_at("/t/drafted.jsonl", items(12)));
    tx.send(Broadcast::Transcript {
        sig: "sig-2".to_string(),
        transcript: next.clone(),
    })
    .expect("send");
    let delta: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(delta["type"], "delta");
    assert_eq!(
        (delta["fromIndex"].clone(), delta["endIndex"].clone()),
        (Value::from(10), Value::from(12))
    );
    assert_eq!(delta["prefixFp"], next.prefix_fp());
    assert_eq!(delta["previousSig"], "sig-1");
}

/// A lapped client is owed the draft as well as the transcript, after it.
#[tokio::test]
async fn a_lapped_client_gets_the_latest_draft_after_its_catch_up() {
    let held = transcript_at("/t/lapped-draft.jsonl", items(3));
    let latest: Latest = Arc::new(Mutex::new((
        "sig-1".to_string(),
        Arc::new(transcript_at("/t/lapped-draft.jsonl", items(5))),
    )));
    let (tx, mut attachment) = lapped_attachment(&latest, &held);
    *attachment.latest_draft.lock().expect("latest draft") = Some(Arc::from(r#"{"type":"draft","turn":1,"v":7,"blocks":[]}"#));
    for n in 0..5 {
        let _ = tx.send(Broadcast::State(Arc::from(format!(r#"{{"type":"state","n":{n}}}"#).as_str())));
    }
    let first: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!(first["type"], "delta", "the transcript first: {first}");
    let second: Value = serde_json::from_str(&attachment.next_frame().await.expect("a frame")).expect("json");
    assert_eq!((second["type"].clone(), second["v"].clone()), (Value::from("draft"), Value::from(7)));
}

/// Transcript frames are the items and their markers, and nothing beside
/// them for a draft to be matched against: the count has no entry to wait
/// for.
#[tokio::test]
async fn transcript_frames_name_no_agent_entries() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "55555555-5555-4555-8555-555555555555";
    let (paths, drive) = crate::fake::drive(dir.path());
    let file = crate::fake::session(&paths, id, "write the module\n");
    append(&file, "said\n");
    let sig = file_signature(&file).await.expect("sig");
    let transcript = drive.transcripts.load(&drive.paths, crate::fake::SOURCE, &file, &sig).await;
    let delta: Value = serde_json::from_str(&delta_frame(&sig, None, &transcript, 0)).expect("json");
    let reset: Value = serde_json::from_str(&reset_frame(&sig, &transcript)).expect("json");
    for frame in [&delta, &reset] {
        assert!(frame.get("agentUuids").is_none(), "{frame}");
    }
    assert_eq!(delta["prefixFp"], transcript.prefix_fp());
}

/// A turn written while a session's state is read is not served beside
/// the state of the turn before: the detail and the feed's opening
/// snapshot each read one transcript's state and items.
#[tokio::test]
async fn the_state_and_the_items_are_of_one_transcript() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "66666666-6666-4666-8666-666666666666";
    let (paths, drive) = crate::fake::drive(dir.path());
    crate::fake::session(&paths, id, "the first turn\n");
    crate::fake::writes_next(&paths, id, "the second turn\n");
    let detail = load_session_detail(&drive, crate::fake::SOURCE, id).await.expect("detail");
    let model = detail.cli_choice.0.and_then(|choice| choice.model.0);
    assert_eq!((model.as_deref(), detail.items.len()), (Some("the second turn"), 2), "the detail");

    crate::fake::writes_next(&paths, id, "the third turn\n");
    let registry = FeedRegistry::new();
    let attached = attach_session_feed_with(&registry, &drive, crate::fake::SOURCE, id, None, SESSION_PAGE_SIZE)
        .await
        .expect("attached");
    let snapshot: Value = serde_json::from_str(&attached.opening[0]).expect("json");
    assert_eq!(
        (snapshot["cliChoice"]["model"].as_str(), snapshot["items"].as_array().map(Vec::len)),
        (Some("the third turn"), Some(3)),
        "the snapshot"
    );
}

/// Make `file` unreadable, or readable again. Its signature, a length and
/// an mtime, is the same either way.
#[cfg(unix)]
fn readable(file: &Path, readable: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if readable { 0o644 } else { 0o000 };
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

/// A session's watcher driven by hand: [`refresh_items`] over a fake
/// session's transcript, and what it sent.
#[cfg(unix)]
struct PolledFeed {
    drive: Arc<Drive>,
    file: PathBuf,
    tx: broadcast::Sender<Broadcast>,
    rx: broadcast::Receiver<Broadcast>,
    latest: Latest,
    seen: Seen,
}

#[cfg(unix)]
impl PolledFeed {
    /// Fake session `id` under `dir`, written with `lines`, its first
    /// version read and sent.
    async fn new(dir: &Path, id: &str, lines: &str) -> Self {
        let (paths, drive) = crate::fake::drive(dir);
        let file = crate::fake::session(&paths, id, lines);
        let (tx, rx) = broadcast::channel(8);
        let mut feed = Self {
            drive,
            file,
            tx,
            rx,
            latest: Arc::new(Mutex::new((String::new(), Arc::new(transcript_at("/t/none.jsonl", vec![]))))),
            seen: Seen::default(),
        };
        assert_eq!(feed.refresh().await, Some(true));
        feed.sent().expect("the first version is sent");
        feed
    }

    /// A poll, or a file event.
    async fn refresh(&mut self) -> Option<bool> {
        refresh_items(
            &self.drive.paths,
            &self.drive.transcripts,
            crate::fake::SOURCE,
            &self.file,
            &self.tx,
            &self.latest,
            &mut self.seen,
        )
        .await
    }

    /// The version sent since the last look, if one was, with its items' texts.
    fn sent(&mut self) -> Option<(String, Vec<String>)> {
        match self.rx.try_recv() {
            Ok(Broadcast::Transcript { sig, transcript }) => Some((sig, transcript.items.iter().map(|item| item.text.clone()).collect())),
            _ => None,
        }
    }

    /// The version it could not read, how long it waits to read it again,
    /// and until when.
    fn failed(&self) -> (&str, std::time::Duration, tokio::time::Instant) {
        let failed = self.seen.failed.as_ref().expect("a version it could not read");
        (failed.sig.as_str(), failed.delay, failed.retry_at)
    }
}

/// A read that fails answers the last good parse, which is not the
/// version on disk: the watcher sends nothing and does not take that
/// version as seen. It reads it again a poll later, then twice as long
/// after each failure, up to [`FAILED_READ_MAX_DELAY`], and not at all in
/// between, less half a poll of slack ([`FAILED_READ_SLACK`]). A
/// permission put back changes neither the length nor the mtime, so it is
/// the clock that brings the read back: the first one after the wait
/// sends the new items, though the file has not changed.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_read_that_keeps_failing_is_tried_again_less_and_less_often() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut feed = PolledFeed::new(dir.path(), "77777777-7777-4777-8777-777777777777", "the first turn\n").await;
    let older = feed.seen.sig.clone();
    append(&feed.file, "the second turn\n");
    let newer = file_signature(&feed.file).await.expect("sig");
    readable(&feed.file, false);
    assert_eq!(feed.refresh().await, Some(false), "answered as an unchanged file is");

    let mut waits = Vec::new();
    for _ in 0..6 {
        let (sig, delay, retry_at) = feed.failed();
        assert_eq!(sig, newer);
        waits.push(delay.as_secs());
        tokio::time::advance(delay - FAILED_READ_SLACK - std::time::Duration::from_millis(1)).await;
        assert_eq!(feed.refresh().await, Some(false));
        assert_eq!(feed.failed().2, retry_at, "not read again inside the wait");
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
        assert_eq!(feed.refresh().await, Some(false));
        assert!(feed.failed().2 > retry_at, "read again from half a poll before its end, and failed again");
        assert_eq!(feed.seen.sig, older, "the version on disk is never taken as seen");
        assert_eq!(feed.sent(), None, "and nothing is sent");
    }
    assert_eq!(waits, [2, 4, 8, 16, 30, 30]);

    readable(&feed.file, true);
    assert_eq!(file_signature(&feed.file).await.as_ref(), Some(&newer), "the file has not changed since");
    assert_eq!(feed.refresh().await, Some(false), "not read before the wait is over");
    tokio::time::advance(FAILED_READ_MAX_DELAY).await;
    assert_eq!(feed.refresh().await, Some(true));
    assert_eq!(
        feed.sent(),
        Some((newer.clone(), vec!["the first turn".into(), "the second turn".into()]))
    );
    assert!(feed.seen.sig == newer && feed.seen.failed.is_none());
}

/// A new version is read at once, however long the watcher was waiting
/// to read an older one, and a failed read of it waits a poll again.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_new_version_is_read_at_once_while_an_older_one_waits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut feed = PolledFeed::new(dir.path(), "99999999-9999-4999-8999-999999999999", "the first turn\n").await;
    append(&feed.file, "the second turn\n");
    readable(&feed.file, false);
    feed.refresh().await;
    tokio::time::advance(STATE_INTERVAL).await;
    feed.refresh().await;
    assert_eq!(feed.failed().1, 2 * STATE_INTERVAL, "waiting longer for the second version");

    readable(&feed.file, true);
    append(&feed.file, "the third turn\n");
    readable(&feed.file, false);
    let newest = file_signature(&feed.file).await.expect("sig");
    let now = tokio::time::Instant::now();
    assert_eq!(feed.refresh().await, Some(false));
    assert_eq!(
        feed.failed(),
        (newest.as_str(), STATE_INTERVAL, now + STATE_INTERVAL),
        "read at once, and waits a poll"
    );

    readable(&feed.file, true);
    tokio::time::advance(STATE_INTERVAL).await;
    assert_eq!(feed.refresh().await, Some(true));
    let (sig, texts) = feed.sent().expect("the newest version is sent");
    assert_eq!((sig, texts.len()), (newest, 3));
}

/// A version another reader has parsed since the watcher's read of it
/// failed (a REST detail, say) is taken from the cache at the next poll,
/// inside the wait, rather than once the wait is over.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_version_another_reader_has_read_ends_the_wait() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut feed = PolledFeed::new(dir.path(), "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", "the first turn\n").await;
    append(&feed.file, "the second turn\n");
    let newer = file_signature(&feed.file).await.expect("sig");
    readable(&feed.file, false);
    feed.refresh().await;
    tokio::time::advance(STATE_INTERVAL).await;
    feed.refresh().await;
    assert_eq!(feed.failed().1, 2 * STATE_INTERVAL, "waiting 4 s");

    readable(&feed.file, true);
    assert_eq!(feed.refresh().await, Some(false), "still waiting, and nobody has read it");
    let (_, current) = feed
        .drive
        .transcripts
        .load_checked(&feed.drive.paths, crate::fake::SOURCE, &feed.file, &newer)
        .await;
    assert!(current, "another reader reads it");
    assert_eq!(feed.refresh().await, Some(true), "taken inside the wait");
    assert_eq!(
        feed.sent(),
        Some((newer.clone(), vec!["the first turn".into(), "the second turn".into()]))
    );
    assert!(feed.seen.sig == newer && feed.seen.failed.is_none());
}

/// The same when the read that fails is the one a client attaches with:
/// it is opened with the last good parse under no signature, so neither
/// it nor the watcher takes that for the version on disk, and the
/// watcher's next read of that version catches it up. The REST detail
/// answers under no signature too, so a client polling it is not told the
/// version on disk is the one it holds.
#[cfg(unix)]
#[tokio::test]
async fn a_client_attached_on_a_failed_read_is_caught_up_once_it_reads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "88888888-8888-4888-8888-888888888888";
    let (paths, drive) = crate::fake::drive(dir.path());
    let file = crate::fake::session(&paths, id, "the first turn\n");
    let older = file_signature(&file).await.expect("sig");
    drive.transcripts.load(&drive.paths, crate::fake::SOURCE, &file, &older).await;
    append(&file, "the second turn\n");
    let newer = file_signature(&file).await.expect("sig");
    readable(&file, false);

    let detail = load_session_detail(&drive, crate::fake::SOURCE, id).await.expect("detail");
    assert_eq!((detail.sig.as_str(), detail.items.len()), ("", 1), "the detail");
    let registry = FeedRegistry::new();
    let mut attached = attach_session_feed_with(&registry, &drive, crate::fake::SOURCE, id, None, SESSION_PAGE_SIZE)
        .await
        .expect("attached");
    let snapshot: Value = serde_json::from_str(&attached.opening[0]).expect("json");
    assert_eq!(
        (snapshot["type"].as_str(), snapshot["sig"].as_str(), snapshot["totalItems"].as_u64()),
        (Some("snapshot"), Some(""), Some(1)),
        "the last good items, under no signature"
    );

    readable(&file, true);
    let frame = next_transcript_frame(&mut attached.attachment).await;
    assert_eq!(frame["type"], "delta", "{frame}");
    assert_eq!((frame["sig"].as_str(), frame["fromIndex"].as_u64()), (Some(newer.as_str()), Some(1)));
    assert_eq!(frame["items"][0]["text"], "the second turn");
    assert_eq!(frame["totalItems"], 2);
}

/// The next frame `attachment` is sent that is not a state frame, within
/// a few polls.
#[cfg(unix)]
async fn next_transcript_frame(attachment: &mut FeedAttachment) -> Value {
    loop {
        let frame = tokio::time::timeout(5 * STATE_INTERVAL, attachment.next_frame())
            .await
            .expect("a frame within a few polls")
            .expect("a frame");
        let frame: Value = serde_json::from_str(&frame).expect("json");
        if frame["type"] != "state" {
            return frame;
        }
    }
}

/// A client joining a feed whose own read fails opens with the version
/// the watcher holds, not with what the read answered: the watcher has
/// read that version already and would not send it again, though the
/// file reads once more. Here the parse has left the cache, so the
/// failed read answers no items at all.
#[cfg(unix)]
#[tokio::test]
async fn a_client_joining_a_feed_on_a_failed_read_opens_with_the_watchers_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let (paths, drive) = crate::fake::drive(dir.path());
    let file = crate::fake::session(&paths, id, "the first turn\n");
    let sig = file_signature(&file).await.expect("sig");
    let registry = FeedRegistry::new();
    let attach = || attach_session_feed_with(&registry, &drive, crate::fake::SOURCE, id, None, SESSION_PAGE_SIZE);

    let mut first = attach().await.expect("attached");
    droppen_sessions::loader::forget_transcript(&file);
    readable(&file, false);
    let mut second = attach().await.expect("attached");
    readable(&file, true);
    let snapshot: Value = serde_json::from_str(&second.opening[0]).expect("json");
    assert_eq!(
        (snapshot["sig"].as_str(), snapshot["totalItems"].as_u64()),
        (Some(sig.as_str()), Some(1)),
        "{snapshot}"
    );
    assert_eq!(snapshot["items"][0]["text"], "the first turn");

    // And it follows the feed from there, as the first client does.
    append(&file, "the second turn\n");
    for attached in [&mut first, &mut second] {
        let frame = next_transcript_frame(&mut attached.attachment).await;
        assert_eq!(
            (frame["type"].as_str(), frame["fromIndex"].as_u64(), frame["totalItems"].as_u64()),
            (Some("delta"), Some(1), Some(2)),
            "{frame}"
        );
    }
}

/// A client attaching at the version the watcher holds shares the
/// watcher's parse, even when its own was read again after the first left
/// the cache: an idle session is held once, however many are watching.
#[tokio::test]
async fn a_client_attaching_at_the_watchers_version_shares_its_parse() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "77777777-7777-4777-8777-777777777777";
    let (paths, drive) = crate::fake::drive(dir.path());
    let file = crate::fake::session(&paths, id, "the first turn\n");
    let registry = FeedRegistry::new();
    let attach = || attach_session_feed_with(&registry, &drive, crate::fake::SOURCE, id, None, SESSION_PAGE_SIZE);

    let first = attach().await.expect("attached");
    droppen_sessions::loader::forget_transcript(&file);
    let second = attach().await.expect("attached");
    let latest = second.attachment.latest.lock().expect("latest").1.clone();
    assert!(Arc::ptr_eq(&first.attachment.sent, &latest));
    assert!(Arc::ptr_eq(&second.attachment.sent, &latest), "one parse for both");
}

/// A watched session whose transcript is read on from its last parse
/// sends a client the very frames it sends when every version is read
/// whole: the same items, the same fingerprints, the same deltas.
#[cfg(unix)]
#[tokio::test]
async fn a_session_read_on_from_its_last_parse_sends_the_frames_one_read_whole_sends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "66666666-6666-4666-8666-666666666666";
    // One run, read on (from the first byte) or whole: what the frames a
    // client attached through it is sent say of the transcript (not its
    // signature, which names when the file was written, nor the state the
    // snapshot carries beside it); and how the versions were read.
    let run = |resume: bool| {
        let dir = dir.path().to_path_buf();
        async move {
            let (paths, drive) = crate::fake::drive_resumable(&dir);
            let file = crate::fake::session(&paths, id, &crate::fake::turns(0, 3));
            droppen_sessions::loader::forget_transcript(&file);
            droppen_sessions::loader::resume_from(&file, if resume { 0 } else { u64::MAX });
            let before = droppen_sessions::loader::reads_of(&file);
            let registry = FeedRegistry::new();
            let mut attached = attach_session_feed_with(&registry, &drive, crate::fake::SOURCE, id, None, SESSION_PAGE_SIZE)
                .await
                .expect("attached");
            let mut frames: Vec<Value> = vec![serde_json::from_str(&attached.opening[0]).expect("json")];
            for turn in 3..8 {
                append(&file, &crate::fake::turns(turn, 1));
                frames.push(next_transcript_frame(&mut attached.attachment).await);
            }
            let transcript = [
                "type",
                "items",
                "startIndex",
                "fromIndex",
                "endIndex",
                "totalItems",
                "hasMoreBefore",
                "startFp",
                "prefixFp",
            ];
            let frames: Vec<Value> = frames
                .iter()
                .map(|frame| transcript.iter().map(|key| (key.to_string(), frame[*key].clone())).collect())
                .collect();
            let after = droppen_sessions::loader::reads_of(&file);
            (frames, after.resumed - before.resumed)
        }
    };
    let (read_on, resumed) = run(true).await;
    assert_eq!(resumed, 5, "every append read on");
    let (read_whole, resumed) = run(false).await;
    assert_eq!(resumed, 0, "every version read whole");
    assert_eq!(read_on, read_whole);
    assert!(read_on[1..].iter().all(|frame| frame["type"] == "delta"), "{read_on:?}");
}

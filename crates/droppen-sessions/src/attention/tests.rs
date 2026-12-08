use super::*;
use crate::sources::test_reader::TestReader;
use crate::Source;

const OLD: &str = "2026-01-01T00:00:00.000Z";
const NEW: &str = "2026-01-02T00:00:00.000Z";

#[test]
fn unread_is_an_assistant_who_spoke_after_the_last_look() {
    assert!(is_unread(Some(NEW), Some(OLD), SessionStatus::Idle), "spoke since the last look");
    assert!(!is_unread(Some(OLD), Some(NEW), SessionStatus::Idle), "already looked");
    assert!(!is_unread(Some(OLD), Some(OLD), SessionStatus::Idle), "looked at that very moment");
}

#[test]
fn a_session_never_opened_is_unread_once_the_assistant_speaks() {
    assert!(is_unread(Some(NEW), None, SessionStatus::Idle));
    assert!(!is_unread(None, None, SessionStatus::Idle), "nothing has been said yet");
    assert!(!is_unread(None, Some(OLD), SessionStatus::Idle));
}

/// A session mid-turn is not waiting on anyone. Without this every session
/// would light up the moment it started working — its last sentence is
/// genuinely unread, and that is genuinely not the user's problem yet.
#[test]
fn a_running_session_is_never_unread() {
    assert!(!is_unread(Some(NEW), Some(OLD), SessionStatus::Running));
    assert!(!is_unread(Some(NEW), None, SessionStatus::Running));
}

/// `waiting` is the CLI sitting on a question or a finished answer, which is
/// the single most important case for the badge to catch.
#[test]
fn a_waiting_session_is_unread_like_an_idle_one() {
    assert!(is_unread(Some(NEW), Some(OLD), SessionStatus::Waiting));
    assert!(!is_unread(Some(OLD), Some(NEW), SessionStatus::Waiting));
}

fn cached(updated_at: &str) -> Cached {
    Cached {
        updated_at: updated_at.to_string(),
        size_bytes: 0,
        ledger: Ledger::default(),
    }
}

/// One entry is added per transcript ever listed; without a cap the memo
/// grows for the life of the install. Eviction keeps the hottest and drops
/// the coldest by `updated_at`.
#[test]
fn the_derivation_cache_is_bounded_and_keeps_the_hottest() {
    let mut cache: HashMap<String, Cached> = (0..MAX_CACHE_ENTRIES + 50)
        .map(|n| {
            (
                format!("/p/{n:05}.jsonl"),
                cached(&format!("2026-01-01T00:{:02}:{:02}.000Z", (n / 60) % 60, n % 60)),
            )
        })
        .collect();
    // Two unambiguously ancient entries that must be the first to go.
    cache.insert("/p/ancient-a.jsonl".into(), cached("1999-01-01T00:00:00.000Z"));
    cache.insert("/p/ancient-b.jsonl".into(), cached("1999-01-02T00:00:00.000Z"));
    let before = cache.len();

    evict(&mut cache);

    assert_eq!(cache.len(), MAX_CACHE_ENTRIES, "evicted down to the cap, not below it");
    assert!(before > MAX_CACHE_ENTRIES, "the fixture actually overflowed");
    assert!(!cache.contains_key("/p/ancient-a.jsonl"), "the coldest updatedAt goes first");
    assert!(!cache.contains_key("/p/ancient-b.jsonl"));
}

fn row(file_path: &Path, updated_at: &str, status: SessionStatus) -> SessionSummary {
    SessionSummary {
        pinned: false,
        id: "s".into(),
        source: Source::Claude,
        scope: crate::SessionScope::Owned,
        server: "default".into(),
        title: "t".into(),
        cwd: Nullable(None),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: updated_at.into(),
        created_at: updated_at.into(),
        size_bytes: std::fs::metadata(file_path).map(|m| m.len()).unwrap_or(0),
        file_path: file_path.to_string_lossy().into_owned(),
        status,
        activity: crate::SessionActivity::from_status(status),
        resident: Nullable(None),
        claude_root: None,
        acp_agent: None,
        agent_name: None,
        account_id: None,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    }
}

fn said(n: u32) -> String {
    format!(r#"{{"type":"assistant","timestamp":"2026-01-01T10:00:{n:02}.000Z","message":{{"content":[{{"type":"text","text":"m{n}"}}]}}}}"#)
}

fn stamp(n: u32) -> String {
    format!("2026-01-01T10:00:{n:02}.000Z")
}

/// The point of keeping ledgers in `index.db`: a restart (or a memo
/// eviction) whose row still matches the stored watermark reads the answer
/// back instead of the transcript. The file here holds no message at all, so
/// the only place three could come from is the index.
#[tokio::test]
async fn an_indexed_ledger_is_believed_without_reading_the_transcript() {
    let home = tempfile::tempdir().expect("tempdir");
    let index = crate::index::open(&Paths::new(home.path().to_path_buf()));
    let file = home.path().join("quiet.jsonl");
    std::fs::write(&file, "{\"type\":\"user\"}\n").expect("write");
    let summary = row(&file, "2026-01-01T10:00:09.000Z", SessionStatus::Idle);
    let stored = Ledger {
        stamps: vec![stamp(1), stamp(2), stamp(3)],
        floor: None,
        end: summary.size_bytes,
        head: unread::head_of_file(&file).await.expect("head"),
    };
    index.remember_unread_ledger(&summary.file_path, &summary.updated_at, summary.size_bytes, &stored);

    let ledger = ledger_for(Some(&index), &TestReader::sources(), &summary, None)
        .await
        .expect("a ledger");
    assert_eq!(ledger, stored, "same watermark: no re-parse");
    assert_eq!(ledger.count(None), Some(3));
}

/// A transcript that grew since its ledger was stored resumes from the
/// stored `end` — two messages from the index, one read off the new bytes —
/// rather than scanning from scratch (which would find only one).
#[tokio::test]
async fn a_grown_transcript_resumes_from_its_indexed_ledger() {
    let home = tempfile::tempdir().expect("tempdir");
    let index = crate::index::open(&Paths::new(home.path().to_path_buf()));
    let file = home.path().join("grown.jsonl");
    std::fs::write(&file, "{\"type\":\"user\"}\n").expect("write");
    let before = row(&file, "2026-01-01T10:00:05.000Z", SessionStatus::Idle);
    index.remember_unread_ledger(
        &before.file_path,
        &before.updated_at,
        before.size_bytes,
        &Ledger {
            stamps: vec![stamp(1), stamp(2)],
            floor: None,
            end: before.size_bytes,
            head: unread::head_of_file(&file).await.expect("head"),
        },
    );

    let mut body = std::fs::read_to_string(&file).expect("read");
    body.push_str(&said(7));
    body.push('\n');
    std::fs::write(&file, body).expect("append");
    let after = row(&file, "2026-01-01T10:00:07.000Z", SessionStatus::Idle);
    let ledger = ledger_for(Some(&index), &TestReader::sources(), &after, None)
        .await
        .expect("a ledger");
    assert_eq!(ledger.stamps, vec![stamp(1), stamp(2), stamp(7)]);

    // …and the up-to-date ledger went back into the index, against the new row.
    let (updated_at, size, stored) = index.unread_ledger::<Ledger>(&after.file_path).expect("stored");
    assert_eq!((updated_at.as_str(), size), (after.updated_at.as_str(), after.size_bytes));
    assert_eq!(stored, ledger);
}

#[tokio::test]
async fn a_row_carries_the_count_beside_the_flag() {
    let home = tempfile::tempdir().expect("tempdir");
    let file = home.path().join("t.jsonl");
    std::fs::write(&file, format!("{}\n{}\n{}\n", said(1), said(2), said(3))).expect("write");

    let mut idle = row(&file, "2026-01-01T10:00:03.000Z", SessionStatus::Idle);
    let ledger = ledger_for(None, &TestReader::sources(), &idle, Some(&stamp(1)))
        .await
        .expect("a ledger");
    fill(&mut idle, Some(&ledger), Some(&stamp(1)));
    assert_eq!((idle.unread, idle.unread_count), (true, 2), "two answers since the last look");
    assert_eq!(idle.attention_at.0.as_deref(), Some(stamp(3).as_str()));

    // Mid-turn the flag is suppressed as it always was; the count is not.
    let mut running = row(&file, "2026-01-01T10:00:03.000Z", SessionStatus::Running);
    fill(&mut running, Some(&ledger), Some(&stamp(1)));
    assert_eq!((running.unread, running.unread_count), (false, 2));

    // A read marker newer than everything: nothing unread.
    let mut read = row(&file, "2026-01-01T10:00:03.000Z", SessionStatus::Idle);
    fill(&mut read, Some(&ledger), Some("2026-01-01T11:00:00.000Z"));
    assert_eq!((read.unread, read.unread_count), (false, 0));

    // Never opened: every message counts.
    let mut never = row(&file, "2026-01-01T10:00:03.000Z", SessionStatus::Waiting);
    let full = ledger_for(None, &TestReader::sources(), &never, None).await.expect("a ledger");
    fill(&mut never, Some(&full), None);
    assert_eq!((never.unread, never.unread_count), (true, 3));
}

/// The count stops at 99; the walk to the first unread does not, because a
/// reader coming back to `99+` wants the first message they missed.
#[test]
fn the_first_unread_walks_past_the_cap() {
    use crate::util::make_item;
    let mut items = vec![make_item(Role::User, ItemKind::Text, "go", Some("2026-01-01T09:00:00.000Z"))];
    for n in 0..150 {
        let at = format!("2026-01-01T10:{:02}:{:02}.000Z", n / 60, n % 60);
        items.push(make_item(Role::Assistant, ItemKind::Text, &format!("m{n}"), Some(&at)));
    }
    assert_eq!(
        first_unread(&items, Some("2026-01-01T09:30:00.000Z"), "2026-01-01T11:00:00.000Z"),
        FirstUnread {
            index: Nullable(Some(1)),
            count: 150
        },
        "uncapped"
    );
}

/// The global feed and an HTTP list arrive together; the second must wait
/// for the first's cold scan and read its answer, not scan again.
#[tokio::test]
async fn concurrent_lists_share_one_cold_scan() {
    let home = tempfile::tempdir().expect("tempdir");
    let file = home.path().join("both.jsonl");
    std::fs::write(&file, format!("{}\n{}\n", said(1), said(2))).expect("write");
    let summary = row(&file, "2026-01-01T10:00:02.000Z", SessionStatus::Idle);
    let transcripts = TestReader::sources();
    let (a, b) = tokio::join!(
        ledger_for(None, &transcripts, &summary, None),
        ledger_for(None, &transcripts, &summary, None)
    );
    assert_eq!(a, b);
    assert_eq!(a.expect("a ledger").count(None), Some(2));
    let scans = unread::COLD_SCANS.lock().expect("scan counter").get(&file).copied();
    assert_eq!(scans, Some(1), "one scan between them");
    assert!(
        !IN_FLIGHT.lock().expect("in-flight").contains_key(&summary.file_path),
        "and the turn is tidied away once nobody holds it"
    );
}

/// A transcript Codex compressed where it lies is counted through [`apply`]
/// like any other. Its row keeps its identity through a change of form —
/// the plain path, the length of the text, Codex's mtime — so the ledger
/// stands when it is decompressed again, and resumes once it is appended
/// to: read whole once, and never scanned.
#[tokio::test]
async fn a_compressed_transcript_is_counted_once_through_its_changes_of_form() {
    let _guard = crate::index::exclusive().await;
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    crate::index::install(&paths);
    let file = home.path().join("flip.jsonl");
    let text = format!("{}\n{}\n{}\n", said(1), said(2), said(3));
    std::fs::write(&file, &text).expect("write");
    let mtime = std::fs::metadata(&file).and_then(|metadata| metadata.modified()).expect("mtime");
    let compressed = crate::compressed::compressed_path(&file);
    std::fs::write(&compressed, crate::compressed::compress(text.as_bytes())).expect("zst");
    std::fs::remove_file(&file).expect("rm");
    let compressed_row = |updated_at: &str, size: usize| SessionSummary {
        size_bytes: size as u64,
        ..row(&file, updated_at, SessionStatus::Idle)
    };

    let mut rows = [compressed_row(&stamp(3), text.len())];
    apply(&paths, &TestReader::sources(), &mut rows).await;
    assert_eq!((rows[0].unread_count, rows[0].attention_at.0.clone()), (3, Some(stamp(3))));

    // Decompressed, as Codex does before it appends: the same row.
    std::fs::write(&file, &text).expect("plain");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|plain| plain.set_modified(mtime))
        .expect("mtime");
    std::fs::remove_file(&compressed).expect("rm");
    let mut rows = [compressed_row(&stamp(3), text.len())];
    apply(&paths, &TestReader::sources(), &mut rows).await;
    assert_eq!(rows[0].unread_count, 3);

    let grown = format!("{text}{}\n", said(4));
    std::fs::write(&file, &grown).expect("append");
    let mut rows = [compressed_row(&stamp(4), grown.len())];
    apply(&paths, &TestReader::sources(), &mut rows).await;
    assert_eq!((rows[0].unread_count, rows[0].attention_at.0.clone()), (4, Some(stamp(4))));
    assert_eq!(
        unread::COLD_SCANS.lock().expect("scan counter").get(&file).copied(),
        None,
        "never scanned"
    );
}

/// The push gate and the badge read one ledger: a turn that ended on a
/// rate-limit notice is unread to both, at the same instant.
#[tokio::test]
async fn the_push_clock_is_the_badge_clock() {
    let home = tempfile::tempdir().expect("tempdir");
    let file = home.path().join("limited.jsonl");
    let notice = r#"{"type":"assistant","timestamp":"2026-01-01T10:00:09.000Z","message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your limit"}]}}"#;
    std::fs::write(&file, format!("{}\n{notice}\n", said(1))).expect("write");
    let mut summary = row(&file, "2026-01-01T10:00:09.000Z", SessionStatus::Waiting);
    let read_at = Some("2026-01-01T10:00:05.000Z");
    let clock = clock_of(&summary, read_at, &TestReader::sources()).await;
    assert_eq!(clock.as_deref(), Some("2026-01-01T10:00:09.000Z"));
    let echo = TestReader::sources().read_echo(Source::Claude, &file).await.expect("an echo");
    assert_eq!(echo.at, clock, "the notification's words come from the message the clock was read from");
    let ledger = ledger_for(None, &TestReader::sources(), &summary, read_at).await;
    fill(&mut summary, ledger.as_ref(), read_at);
    assert!(
        summary.unread && is_unread(clock.as_deref(), read_at, SessionStatus::Waiting),
        "badge and push agree"
    );
    assert_eq!(summary.unread_count, 1);
}

/// A map already at or under the cap is left exactly as it is.
#[test]
fn eviction_is_a_no_op_under_the_cap() {
    let mut cache: HashMap<String, Cached> = (0..10).map(|n| (format!("/p/{n}.jsonl"), cached("2026-01-01T00:00:00.000Z"))).collect();
    evict(&mut cache);
    assert_eq!(cache.len(), 10, "nothing is dropped while there is room");
}

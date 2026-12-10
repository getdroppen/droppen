use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use futures_util::future::BoxFuture;

use super::*;
use crate::sources::test_reader::{go_stale, hook_parse, lie, move_inputs, LinesReader, TestReader};
use crate::util::{make_item, ItemKind, Role};

/// How long a hooked parse takes unless told otherwise, on the tests'
/// paused clock: every caller a test starts at once arrives while it runs,
/// and a timeout shorter than it always fires first.
const PARSE_TIME: Duration = Duration::from_millis(50);

/// The parses of one hooked file ([`hooked`]).
struct Parses {
    count: AtomicUsize,
    failing: AtomicBool,
    /// How long each parse takes, the first first; [`PARSE_TIME`] past
    /// the end.
    times: Vec<Duration>,
}

impl Parses {
    fn count(&self) -> usize {
        self.count.load(SeqCst)
    }
}

/// Hook the stand-in reader's parse of `file`: each parse is counted,
/// takes its turn's time in `times`, fails while `failing` is set, and
/// otherwise gives one item naming which parse it was. Each test hooks a
/// file of its own.
fn hooked(file: &Path, times: &[Duration]) -> (Arc<Parses>, TranscriptSources) {
    forget_transcript(file);
    let parses = Arc::new(Parses {
        count: AtomicUsize::new(0),
        failing: AtomicBool::new(false),
        times: times.to_vec(),
    });
    let state = parses.clone();
    hook_parse(
        file,
        Arc::new(move || -> BoxFuture<'static, io::Result<Vec<TranscriptItem>>> {
            let state = state.clone();
            Box::pin(async move {
                let parse = state.count.fetch_add(1, SeqCst) + 1;
                tokio::time::sleep(state.times.get(parse - 1).copied().unwrap_or(PARSE_TIME)).await;
                if state.failing.load(SeqCst) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(vec![make_item(Role::User, ItemKind::Text, &format!("parse {parse}"), None)])
            })
        }),
    );
    (parses, TestReader::sources())
}

fn paths() -> Paths {
    Paths::new(PathBuf::from("/loader-test-home"))
}

/// The text of a transcript's one item: which parse it came from.
fn made_by(transcript: &Transcript) -> &str {
    transcript.items.first().map_or("", |item| item.text.as_str())
}

/// Whether a parse of `file_path` is still on the in-flight map, at any
/// signature.
fn in_flight(file_path: &Path) -> bool {
    IN_FLIGHT.lock().expect("in flight").keys().any(|(path, _)| path == file_path)
}

/// However many callers ask for one version while it is parsed, it is
/// parsed once and they all hold that one parse; once it is over, the map
/// of parses in flight has let go of it.
#[tokio::test(start_paused = true)]
async fn callers_at_one_signature_share_one_parse() {
    let file = Path::new("/loader-test/one-signature.jsonl");
    let (parses, sources) = hooked(file, &[]);
    let paths = paths();

    let loads = (0..8).map(|_| sources.load(&paths, Source::Claude, file, "100:1"));
    let loaded = futures_util::future::join_all(loads).await;
    assert_eq!(parses.count(), 1, "eight callers, one parse");
    assert!(
        loaded.iter().all(|transcript| Arc::ptr_eq(transcript, &loaded[0])),
        "the same parse for all"
    );
    assert_eq!(made_by(&loaded[0]), "parse 1");
    assert!(!in_flight(file));

    let again = sources.load(&paths, Source::Claude, file, "100:1").await;
    assert!(Arc::ptr_eq(&again, &loaded[0]), "and remembered, as before");
    assert_eq!(parses.count(), 1);
}

/// Two versions asked for at once are two parses, and each caller holds
/// the one made for the signature it asked at, never the other.
#[tokio::test(start_paused = true)]
async fn each_signature_has_its_own_parse() {
    let file = Path::new("/loader-test/two-signatures.jsonl");
    let (parses, sources) = hooked(file, &[]);
    let paths = paths();

    let sigs = ["100:1", "200:2", "100:1", "200:2", "200:2", "100:1"];
    let loads = sigs.map(|sig| sources.load(&paths, Source::Claude, file, sig));
    let loaded = futures_util::future::join_all(loads).await;
    assert_eq!(parses.count(), 2, "one parse per signature");
    let (older, newer) = (&loaded[0], &loaded[1]);
    assert!(!Arc::ptr_eq(older, newer));
    for (sig, transcript) in sigs.iter().zip(&loaded) {
        let own = if *sig == "100:1" { older } else { newer };
        assert!(Arc::ptr_eq(transcript, own), "a caller at {sig} holds its own signature's parse");
    }
    assert_eq!(made_by(older), "parse 1", "the first asked for is the first parsed");
    assert!(!in_flight(file));
}

/// An older version's parse that finishes after a newer one's is handed
/// to its own callers, but does not push the newer parse out: that stays
/// the last good parse, and the one a caller at its signature finds.
#[tokio::test(start_paused = true)]
async fn an_older_parse_finishing_last_does_not_replace_a_newer_one() {
    let file = Path::new("/loader-test/older-finishes-last.jsonl");
    let (parses, sources) = hooked(file, &[3 * PARSE_TIME, PARSE_TIME]);
    let paths = paths();

    let (older, newer) = tokio::join!(
        sources.load(&paths, Source::Claude, file, "100:1"),
        sources.load(&paths, Source::Claude, file, "200:2"),
    );
    assert_eq!((made_by(&older), made_by(&newer)), ("parse 1", "parse 2"));
    let kept = cached_transcript(file, None).expect("a parse is remembered");
    assert!(Arc::ptr_eq(&kept, &newer), "the newer parse is the last good one");
    let again = sources.load(&paths, Source::Claude, file, "200:2").await;
    assert!(Arc::ptr_eq(&again, &newer));
    assert_eq!(parses.count(), 2, "and is not parsed again");
}

/// The same when the older parse finishes last because it was started
/// again: a waiter re-running it, its first caller gone, takes the place
/// the first caller took, before the newer parse started.
#[tokio::test(start_paused = true)]
async fn an_older_parse_started_again_does_not_replace_a_newer_one() {
    let file = Path::new("/loader-test/older-started-again.jsonl");
    // The first parse is abandoned at a fifth of PARSE_TIME, the newer
    // one starts at a tenth and ends at 2.1, the re-run ends at 4.2.
    let (parses, sources) = hooked(file, &[PARSE_TIME, 2 * PARSE_TIME, 4 * PARSE_TIME]);
    let paths = paths();

    let (abandoned, older, newer) = tokio::join!(
        tokio::time::timeout(PARSE_TIME / 5, sources.load(&paths, Source::Claude, file, "100:1")),
        sources.load(&paths, Source::Claude, file, "100:1"),
        async {
            tokio::time::sleep(PARSE_TIME / 10).await;
            sources.load(&paths, Source::Claude, file, "200:2").await
        },
    );
    assert!(abandoned.is_err(), "the first caller gave up");
    assert_eq!((made_by(&older), made_by(&newer)), ("parse 3", "parse 2"));
    let kept = cached_transcript(file, None).expect("a parse is remembered");
    assert!(Arc::ptr_eq(&kept, &newer), "the newer parse is the last good one");
    sources.load(&paths, Source::Claude, file, "200:2").await;
    assert_eq!(parses.count(), 3, "and is not parsed again");
}

/// A parse that fails is shared too: it is tried once for everyone
/// waiting, and each of them gets the last good parse, as a lone caller
/// always has. The next caller at that signature tries again.
#[tokio::test(start_paused = true)]
async fn a_failed_parse_is_shared_and_falls_back_to_the_last_good_one() {
    let file = Path::new("/loader-test/failed.jsonl");
    let (parses, sources) = hooked(file, &[]);
    let paths = paths();
    let good = sources.load(&paths, Source::Claude, file, "100:1").await;

    parses.failing.store(true, SeqCst);
    let loads = (0..4).map(|_| sources.load(&paths, Source::Claude, file, "200:2"));
    let loaded = futures_util::future::join_all(loads).await;
    assert_eq!(parses.count(), 2, "the good parse, and one failed one for all four");
    assert!(
        loaded.iter().all(|transcript| Arc::ptr_eq(transcript, &good)),
        "the last good parse for all"
    );
    assert!(!in_flight(file));

    sources.load(&paths, Source::Claude, file, "200:2").await;
    assert_eq!(parses.count(), 3, "a failure is not remembered");

    forget_transcript(file);
    let nothing = sources.load(&paths, Source::Claude, file, "200:2").await;
    assert!(nothing.is_empty(), "with nothing good to fall back on, no items");
}

/// What a failed read answers says it is not the version asked for, so
/// a reader that remembers versions asks again; each ask is one read,
/// however long the file stays unreadable. The first that reads it is
/// the parse at that signature.
#[tokio::test(start_paused = true)]
async fn a_fallback_says_it_is_not_the_version_asked_for() {
    let file = Path::new("/loader-test/checked.jsonl");
    let (parses, sources) = hooked(file, &[]);
    let paths = paths();
    let (good, current) = sources.load_checked(&paths, Source::Claude, file, "100:1").await;
    assert!(current, "a parse at the signature asked for");

    parses.failing.store(true, SeqCst);
    for ask in 1..=3 {
        let (answer, current) = sources.load_checked(&paths, Source::Claude, file, "200:2").await;
        assert!(Arc::ptr_eq(&answer, &good), "ask {ask}: the last good parse");
        assert!(!current, "ask {ask}: said to be another version");
        assert_eq!(parses.count(), 1 + ask, "ask {ask}: one read each");
    }
    let (kept, current) = sources.load_checked(&paths, Source::Claude, file, "100:1").await;
    assert!(Arc::ptr_eq(&kept, &good) && current, "asked for by its own signature, it is that version");

    parses.failing.store(false, SeqCst);
    let (fresh, current) = sources.load_checked(&paths, Source::Claude, file, "200:2").await;
    assert!(current);
    assert_eq!(made_by(&fresh), "parse 5");

    forget_transcript(file);
    parses.failing.store(true, SeqCst);
    let (nothing, current) = sources.load_checked(&paths, Source::Claude, file, "300:3").await;
    assert!(nothing.is_empty() && !current, "and no items is no version either");
}

/// Counts the warnings logged on the thread it is set on.
struct Warnings(Arc<AtomicUsize>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// A read that keeps failing at one signature is warned about once, and
/// logged at debug level after that. Another signature is warned about
/// again, and so is an old one once a read worked in between.
#[tokio::test(start_paused = true)]
async fn a_read_that_keeps_failing_is_warned_about_once_per_version() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let _counting = tracing::subscriber::set_default(Warnings(warnings.clone()));
    let file = Path::new("/loader-test/warned.jsonl");
    let (parses, sources) = hooked(file, &[]);
    let paths = paths();

    parses.failing.store(true, SeqCst);
    for _ in 0..3 {
        sources.load_checked(&paths, Source::Claude, file, "100:1").await;
    }
    assert_eq!((parses.count(), warnings.load(SeqCst)), (3, 1), "three reads, one warning");
    sources.load_checked(&paths, Source::Claude, file, "200:2").await;
    assert_eq!(warnings.load(SeqCst), 2, "a new version is warned about");

    parses.failing.store(false, SeqCst);
    sources.load_checked(&paths, Source::Claude, file, "300:3").await;
    parses.failing.store(true, SeqCst);
    sources.load_checked(&paths, Source::Claude, file, "200:2").await;
    assert_eq!(
        (parses.count(), warnings.load(SeqCst)),
        (6, 3),
        "and an old one again, after a read that worked"
    );
}

/// The caller running the parse can go away mid-parse (a client that
/// disconnected, a request that timed out): one still waiting runs it
/// instead, rather than waiting for nothing — which would hang, so the
/// test gives up well past when it should be done.
#[tokio::test(start_paused = true)]
async fn a_parse_whose_caller_went_away_is_run_by_one_still_waiting() {
    let file = Path::new("/loader-test/abandoned.jsonl");
    let (parses, sources) = hooked(file, &[]);
    let paths = paths();

    let both = async {
        tokio::join!(
            tokio::time::timeout(PARSE_TIME / 5, sources.load(&paths, Source::Claude, file, "100:1")),
            sources.load(&paths, Source::Claude, file, "100:1"),
        )
    };
    let (abandoned, waiter) = tokio::time::timeout(10 * PARSE_TIME, both)
        .await
        .expect("the waiter was not left waiting");
    assert!(abandoned.is_err(), "the first caller gave up");
    assert_eq!(parses.count(), 2, "the parse it left was run again");
    assert_eq!(made_by(&waiter), "parse 2");
    assert!(!in_flight(file));
}

/// Five items as a reader returns them, the first a user's.
fn five_items() -> Vec<TranscriptItem> {
    (0..5)
        .map(|n| {
            let role = if n == 0 { Role::User } else { Role::Assistant };
            make_item(role, ItemKind::Text, &format!("item {n}"), Some("2026-11-20T00:00:00.000Z"))
        })
        .collect()
}

/// A prefix is made of the transcript's own items, not copies of them,
/// and of its chain once that is made: the chain a parse of those items
/// alone would have.
#[test]
fn a_prefix_shares_the_items_and_the_chain() {
    let file = Path::new("/loader-test/prefix.jsonl");
    let whole = Transcript::parsed(file, five_items());
    let fresh = fingerprint_chain(file, &whole.items[..3]);

    let early = whole.prefix(3);
    assert!(
        early.items.iter().zip(whole.items.iter()).all(|(mine, theirs)| Arc::ptr_eq(mine, theirs)),
        "the same items, not copies"
    );
    assert!(early.chain.get().is_none(), "no chain to share before one is made");
    assert_eq!(&early.chain()[..], fresh.as_slice());

    whole.chain();
    let late = whole.prefix(3);
    assert!(late.chain.get().is_some(), "the whole one's chain, cut");
    assert_eq!(&late.chain()[..], fresh.as_slice());
    assert_eq!(&whole.prefix(0).chain()[..], &fresh[..1], "an empty prefix is the seed alone");
}

/// The items of a parse hold one pointer each and no room for more: the
/// reader's own buffer, sized for the items themselves, is not kept.
#[test]
fn a_parse_keeps_no_room_it_does_not_use() {
    let transcript = Transcript::parsed(Path::new("/loader-test/room.jsonl"), five_items());
    assert_eq!(transcript.items.capacity(), transcript.len());
}

/// An item behind its own `Arc` is written as the item itself: the sharing
/// never reaches the wire.
#[test]
fn shared_items_are_written_as_the_items_themselves() {
    let items = five_items();
    let transcript = Transcript::parsed(Path::new("/loader-test/json.jsonl"), items.clone());
    assert_eq!(
        serde_json::to_string(&transcript.items[1..4]).expect("json"),
        serde_json::to_string(&items[1..4]).expect("json")
    );
}

/// A transcript on disk, read through a reader that goes on from the last
/// parse ([`LinesReader`]), every parse of it keeping its checkpoint.
struct Live {
    _dir: tempfile::TempDir,
    path: PathBuf,
    sources: TranscriptSources,
    paths: Paths,
}

impl Live {
    fn new(lines: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("live.jsonl");
        std::fs::write(&path, lines).expect("write");
        resume_from(&path, 0);
        Self {
            paths: Paths::new(dir.path().to_path_buf()),
            _dir: dir,
            path,
            sources: LinesReader::sources(),
        }
    }

    fn append(&self, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open");
        std::io::Write::write_all(&mut file, text.as_bytes()).expect("append");
    }

    async fn sig(&self) -> String {
        crate::file_signature(&self.path).await.expect("a signature")
    }

    async fn load(&self) -> Arc<Transcript> {
        self.load_checked().await.0
    }

    async fn load_checked(&self) -> (Arc<Transcript>, bool) {
        let sig = self.sig().await;
        self.sources.load_checked(&self.paths, Source::Claude, &self.path, &sig).await
    }

    fn reads(&self) -> Reads {
        reads_of(&self.path)
    }

    /// Wait, a few seconds at most, for the reads to come to `done`: a
    /// check runs in the background.
    async fn until(&self, done: impl Fn(&Reads) -> bool) {
        for _ in 0..500 {
            if done(&self.reads()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("still {:?}", self.reads());
    }

    /// A parse of the whole file as it is now, past the cache.
    async fn whole(&self) -> Transcript {
        self.sources
            .read_uncached(&self.paths, Source::Claude, &self.path)
            .await
            .expect("readable")
    }
}

fn texts(transcript: &Transcript) -> Vec<String> {
    transcript.items.iter().map(|item| item.text.clone()).collect()
}

/// The same items, as written, and the same fingerprints.
fn assert_same(ours: &Transcript, whole: &Transcript) {
    assert_eq!(texts(ours), texts(whole));
    assert_eq!(ours.chain(), whole.chain(), "the fingerprints");
}

/// A transcript that grew is read on from its last parse: only the
/// lines appended, and the fingerprint chain made on from the last one's.
/// An item it changes moves the chain from there, and no further back.
#[tokio::test]
async fn a_grown_transcript_is_read_on_from_its_last_parse() {
    let live = Live::new("a\nb\n");
    check_resumes(&live.path);
    let first = live.load().await;
    first.chain();
    live.append("c\nanswer 1\n");
    let grown = live.load().await;
    assert_eq!(texts(&grown), ["a", "b (answered)", "c", "answer 1"]);
    assert!(Arc::ptr_eq(&grown.items[0], &first.items[0]), "an item it did not change is the same one");
    assert_eq!(&grown.chain()[..2], &first.chain()[..2], "the chain stands up to the item it changed");
    assert_same(&grown, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed), (1, 1));
    live.until(|reads| reads.checked == 1).await;

    // And again, from a parse that went on itself.
    live.append("d\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!(live.reads().resumed, 2);
    live.until(|reads| reads.checked == 2).await;
    assert_eq!(live.reads().mismatched, 0, "each checked against the whole file, and agreeing");
}

/// However many callers ask for a grown version at once, it is read on
/// once, and they all hold that one parse.
#[tokio::test]
async fn callers_at_one_signature_share_one_read_on() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let sig = live.sig().await;
    let loads = (0..8).map(|_| live.sources.load(&live.paths, Source::Claude, &live.path, &sig));
    let loaded = futures_util::future::join_all(loads).await;
    assert!(loaded.iter().all(|transcript| Arc::ptr_eq(transcript, &loaded[0])));
    assert_eq!((live.reads().full, live.reads().resumed), (1, 1));
}

/// Two newer versions asked for at once: the one that comes second waits
/// for the one going on from the last parse, and goes on from what that
/// read, rather than read the file whole for want of a checkpoint. The
/// one that started later is the one remembered.
#[tokio::test]
async fn a_version_asked_for_while_another_goes_on_goes_on_from_it() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let middle = live.sig().await;
    live.append("c\n");
    let newer = live.sig().await;
    let gate = hold(&live.path, "reopen");
    let (one, two, ()) = tokio::join!(
        live.sources.load(&live.paths, Source::Claude, &live.path, &middle),
        live.sources.load(&live.paths, Source::Claude, &live.path, &newer),
        async {
            gate.reached().await;
            gate.open();
            gate.reached().await;
            gate.open();
        },
    );
    assert_eq!(
        (texts(&one), texts(&two)),
        (
            vec!["a".to_string(), "b".into(), "c".into()],
            vec!["a".to_string(), "b".into(), "c".into()]
        )
    );
    let (sig, kept) = live.sources.newest_cached(&live.path).expect("cached");
    assert_eq!(sig, newer, "the newer version, which started later");
    assert!(Arc::ptr_eq(&kept, &two));
    assert_eq!(
        (live.reads().full, live.reads().resumed, live.reads().fallback),
        (1, 2, 0),
        "neither read whole"
    );
}

/// A checkpoint taken by a parse whose read fails goes back on the parse
/// it was taken off, and on no other. Here a newer parse is remembered
/// while the read is held: put back on that one, the next parse would go
/// on from where the older one stopped, over the newer one's items, and
/// read what it holds again.
#[cfg(unix)]
#[tokio::test]
async fn a_checkpoint_goes_back_only_on_the_parse_it_was_taken_off() {
    use std::os::unix::fs::PermissionsExt;
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let sig = live.sig().await;
    let gate = hold(&live.path, "reopen");
    let ((_, current), ()) = tokio::join!(live.sources.load_checked(&live.paths, Source::Claude, &live.path, &sig), async {
        gate.reached().await;
        live.append("c\n");
        let newer = Transcript::parsed(
            &live.path,
            ["a", "b", "c"].map(|text| make_item(Role::User, ItemKind::Text, text, None)).into(),
        );
        let started = PARSES_STARTED.fetch_add(1, Ordering::Relaxed);
        remember_transcript(CachedTranscript {
            path: live.path.clone(),
            sig: live.sig().await,
            started,
            transcript: Arc::new(newer),
            checkpoint: None,
            prefix: None,
        });
        std::fs::set_permissions(&live.path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        gate.open();
    });
    assert!(!current, "the read failed");
    std::fs::set_permissions(&live.path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    // A parse that would go on (wrongly) is let through, to be caught.
    gate.open();
    live.append("d\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!(live.reads().resumed, 0, "nothing to go on from on the newer parse");
}

/// A parse that goes on and finishes after a newer parse was remembered
/// is its caller's, and the newer one stays the one remembered.
#[tokio::test]
async fn a_parse_going_on_that_ends_after_a_newer_one_leaves_the_newer_one() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let sig = live.sig().await;
    let gate = hold(&live.path, "reopen");
    let newer = Arc::new(Transcript::parsed(&live.path, vec![make_item(Role::User, ItemKind::Text, "newer", None)]));
    let ((read, current), ()) = tokio::join!(live.sources.load_checked(&live.paths, Source::Claude, &live.path, &sig), async {
        gate.reached().await;
        let started = PARSES_STARTED.fetch_add(1, Ordering::Relaxed);
        remember_transcript(CachedTranscript {
            path: live.path.clone(),
            sig: "999999:9".to_string(),
            started,
            transcript: newer.clone(),
            checkpoint: None,
            prefix: None,
        });
        gate.open();
    });
    assert!(current);
    assert_eq!(texts(&read), ["a", "b"]);
    let (sig, kept) = live.sources.newest_cached(&live.path).expect("cached");
    assert_eq!(sig, "999999:9");
    assert!(Arc::ptr_eq(&kept, &newer), "the newer one stays");
}

/// The caller of a parse going on can go away mid-read; one waiting at
/// the same signature runs it again, and goes on from the same parse,
/// whose checkpoint the first put back.
#[tokio::test]
async fn a_parse_going_on_whose_caller_went_away_is_run_again_from_the_same_checkpoint() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let sig = live.sig().await;
    let gate = hold(&live.path, "reopen");
    let (abandoned, waiter, ()) = tokio::join!(
        tokio::time::timeout(
            Duration::from_millis(100),
            live.sources.load(&live.paths, Source::Claude, &live.path, &sig)
        ),
        async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            live.sources.load(&live.paths, Source::Claude, &live.path, &sig).await
        },
        async {
            gate.reached().await;
            gate.reached().await;
            gate.open();
        },
    );
    assert!(abandoned.is_err(), "the first caller went away");
    assert_eq!(texts(&waiter), ["a", "b"]);
    assert_eq!((live.reads().full, live.reads().resumed), (1, 1), "gone on from the first parse");
}

/// A parse pushed out of the cache while another goes on from it is
/// still gone on from, and what that read is remembered and gone on from
/// next.
#[tokio::test]
async fn a_parse_pushed_out_while_another_goes_on_from_it_is_still_gone_on_from() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let gate = hold(&live.path, "reopen");
    let others: Vec<Live> = (0..TRANSCRIPT_CACHE_MAX).map(|_| Live::new("x\n")).collect();
    let (read, ()) = tokio::join!(live.load(), async {
        gate.reached().await;
        for other in &others {
            other.load().await;
        }
        assert!(live.sources.newest_cached(&live.path).is_none(), "pushed out");
        gate.open();
    });
    assert_eq!(texts(&read), ["a", "b"]);
    live.append("c\n");
    gate.open();
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed), (1, 2));
}

/// More appended than a parse reads on is read whole.
#[tokio::test]
async fn more_appended_than_a_parse_reads_on_is_read_whole() {
    let live = Live::new("a\n");
    read_on_at_most(&live.path, 4);
    live.load().await;
    live.append("bb\n");
    live.load().await;
    live.append("cccccc\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed, live.reads().fallback), (1, 1, 1));
}

/// Once the last whole read is [`WHOLE_READ_EVERY`] old, the next parse
/// reads the file whole, however few went on since. On the tests' paused
/// clock, so no busy machine can move the line.
#[tokio::test(start_paused = true)]
async fn a_file_last_read_whole_long_enough_ago_is_read_whole() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    live.load().await;
    tokio::time::advance(WHOLE_READ_EVERY - Duration::from_secs(1)).await;
    live.append("c\n");
    live.load().await;
    assert_eq!((live.reads().full, live.reads().resumed), (1, 2), "not old enough yet");
    tokio::time::advance(Duration::from_secs(1)).await;
    live.append("d\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed), (2, 2));
    live.append("e\n");
    live.load().await;
    assert_eq!(live.reads().resumed, 3, "and from there it goes on again");
}

/// A caller of a version older than the one remembered (one that waited
/// behind that one's parse) is answered with it while the file is that
/// version grown, and nothing is read; when the file is not, it is read
/// whole.
#[tokio::test]
async fn an_older_version_than_the_one_remembered_is_answered_with_it() {
    let live = Live::new("a\n");
    live.load().await;
    live.append("b\n");
    let older = live.sig().await;
    live.append("c\n");
    let newer = live.load().await;
    let (answer, current) = live.sources.load_checked(&live.paths, Source::Claude, &live.path, &older).await;
    assert!(current && Arc::ptr_eq(&answer, &newer), "the newer parse");
    let reads = live.reads();
    assert_eq!((reads.full, reads.resumed, reads.fallback, reads.newer), (1, 1, 0, 1));
    live.append("d\n");
    live.load().await;
    assert_eq!(live.reads().resumed, 2, "the newer one still goes on");

    let older = live.sig().await;
    live.append("e\n");
    live.load().await;
    std::fs::write(&live.path, "x\n").expect("rewritten, shorter");
    let (answer, current) = live.sources.load_checked(&live.paths, Source::Claude, &live.path, &older).await;
    assert!(current);
    assert_eq!(texts(&answer), ["x"], "not the newer one grown: read whole");
    assert_eq!(live.reads().fallback, 1);
}

/// A parse already going on when a check finds the last one wrong may
/// leave a checkpoint of its own, made on from the wrong one: the next
/// parse reads the file whole all the same.
#[tokio::test]
async fn a_parse_going_on_when_the_check_finds_wrong_is_not_gone_on_from() {
    let live = Live::new("a\n");
    check_resumes(&live.path);
    lie(&live.path);
    let check = hold(&live.path, "check");
    let reopen = hold(&live.path, "reopen");
    live.load().await;
    live.append("b\n");
    reopen.open();
    live.load().await;
    check.reached().await;
    live.append("c\n");
    let (going_on, ()) = tokio::join!(live.load(), async {
        reopen.reached().await;
        check.open();
        live.until(|reads| reads.mismatched == 1).await;
        reopen.open();
    });
    assert_eq!(
        texts(&going_on),
        ["a", "b (lied)", "c (lied)"],
        "it went on, and its checkpoint was remembered"
    );
    // Its own check is held, so only the first one's finding stands.
    live.append("d\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed), (2, 2), "read whole");
    check.open();
    live.until(|reads| reads.checked == 2).await;
}

/// The check of a parse that went on runs one at a time per transcript:
/// one that goes on while a check runs goes unchecked. And a check whose
/// reader's other inputs moved meanwhile says nothing, whatever it finds,
/// and the checkpoint stays.
#[tokio::test]
async fn checks_run_one_at_a_time_and_say_nothing_when_other_inputs_moved() {
    let live = Live::new("a\n");
    check_resumes(&live.path);
    lie(&live.path);
    let gate = hold(&live.path, "check");
    live.load().await;
    live.append("b\n");
    live.load().await;
    gate.reached().await;
    live.append("c\n");
    live.load().await;
    assert_eq!(live.reads().skipped, 1, "one check at a time");
    move_inputs(&live.path);
    gate.open();
    live.until(|reads| reads.inconclusive == 1).await;
    assert_eq!(
        (live.reads().checked, live.reads().mismatched),
        (0, 0),
        "a lie it cannot tell from a moved input"
    );
    live.append("d\n");
    live.load().await;
    assert_eq!(live.reads().resumed, 3, "the checkpoint stayed");
    gate.open();
    live.until(|reads| reads.checked == 1).await;
    assert_eq!(live.reads().mismatched, 1, "and with nothing moving, the lie is caught");
}

/// A parse pushed out of the cache takes its checkpoint with it: the next
/// version is read whole.
#[tokio::test]
async fn a_parse_pushed_out_of_the_cache_is_not_gone_on_from() {
    let live = Live::new("a\n");
    live.load().await;
    let others: Vec<Live> = (0..TRANSCRIPT_CACHE_MAX).map(|_| Live::new("x\n")).collect();
    for other in &others {
        other.load().await;
    }
    live.append("b\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed, live.reads().fallback), (2, 0, 0));
}

/// A version that cannot be read is a failed read, as ever, and the
/// parse it would have gone on from keeps its checkpoint: once the file
/// reads again, the next try goes on from it.
#[cfg(unix)]
#[tokio::test]
async fn a_read_that_fails_leaves_the_checkpoint_for_the_next_try() {
    use std::os::unix::fs::PermissionsExt;
    let live = Live::new("a\n");
    let first = live.load().await;
    live.append("b\n");
    std::fs::set_permissions(&live.path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let (fallback, current) = live.load_checked().await;
    assert!(
        !current && Arc::ptr_eq(&fallback, &first),
        "the last good parse, said not to be the version asked for"
    );
    std::fs::set_permissions(&live.path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let (read, current) = live.load_checked().await;
    assert!(current);
    assert_eq!(texts(&read), ["a", "b"]);
    assert_eq!(
        (live.reads().full, live.reads().resumed),
        (1, 1),
        "the retry went on from the first parse"
    );
}

/// After [`RESUMES_BEFORE_WHOLE`] parses in a row that went on, the next
/// one reads the file whole, and the ones after it go on again.
#[tokio::test]
async fn every_so_many_reads_on_the_file_is_read_whole() {
    let live = Live::new("start\n");
    live.load().await;
    for n in 0..RESUMES_BEFORE_WHOLE {
        live.append(&format!("{n}\n"));
        live.load().await;
    }
    assert_eq!((live.reads().full, live.reads().resumed), (1, RESUMES_BEFORE_WHOLE));
    live.append("whole\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed), (2, RESUMES_BEFORE_WHOLE));
    live.append("on\n");
    live.load().await;
    assert_eq!(live.reads().resumed, RESUMES_BEFORE_WHOLE + 1);
}

/// A reader that will not go on from a parse (a chat's delivery rows
/// moved) has the file read whole, and that is no failure.
#[tokio::test]
async fn a_reader_that_will_not_go_on_has_the_file_read_whole() {
    let live = Live::new("a\n");
    live.load().await;
    go_stale(&live.path);
    live.append("b\n");
    let (read, current) = live.load_checked().await;
    assert!(current);
    assert_same(&read, &live.whole().await);
    assert_eq!((live.reads().resumed, live.reads().fallback), (0, 1));
}

/// A transcript rewritten rather than grown is read whole: one whose
/// bytes before the stop changed; and one that kept both ends of what
/// was read and changed its middle, which only its signature can tell,
/// when it went back, as a copy put back with its old mtime does.
#[tokio::test]
async fn a_rewritten_transcript_is_read_whole() {
    let live = Live::new("a\nb\n");
    live.load().await;
    std::fs::write(&live.path, "a\nB\nc\n").expect("rewrite");
    assert_eq!(texts(&*live.load().await), ["a", "B", "c"]);
    assert_eq!((live.reads().resumed, live.reads().fallback), (0, 1), "the bytes before the stop moved");

    let live = Live::new("head\nm\nb\nc\n");
    live.load().await;
    let before = std::fs::metadata(&live.path).expect("stat").modified().expect("mtime");
    std::fs::write(&live.path, "head\nM\nb\nc\nd\n").expect("the middle rewritten, and grown");
    let file = std::fs::OpenOptions::new().write(true).open(&live.path).expect("open");
    file.set_modified(before - Duration::from_secs(60)).expect("an older mtime");
    assert_eq!(texts(&*live.load().await), ["head", "M", "b", "c", "d"]);
    assert_eq!(
        (live.reads().resumed, live.reads().fallback),
        (0, 1),
        "an older file is not the last one grown"
    );
    live.append("e\n");
    assert_same(&*live.load().await, &live.whole().await);
    assert_eq!(live.reads().resumed, 1, "on from the parse that read it whole");
}

/// A parse that went on and does not agree with the whole file's is
/// caught by the check, which drops its checkpoint: the next version is
/// read whole.
#[tokio::test]
async fn a_read_on_the_check_finds_wrong_is_not_gone_on_from() {
    let live = Live::new("a\n");
    check_resumes(&live.path);
    lie(&live.path);
    live.load().await;
    live.append("b\n");
    live.load().await;
    live.until(|reads| reads.checked == 1).await;
    assert_eq!(live.reads().mismatched, 1);
    live.append("c\n");
    assert_eq!(texts(&*live.load().await), ["a", "b", "c"], "read whole, the lie gone");
    assert_eq!((live.reads().full, live.reads().resumed), (2, 1));
}

/// A transcript read compressed goes on in the plain file written back
/// and grown, as Codex writes it back before it appends.
#[tokio::test]
async fn a_transcript_read_compressed_goes_on_in_the_plain_one_written_back() {
    let live = Live::new("");
    std::fs::remove_file(&live.path).expect("plain gone");
    let zst = crate::compressed::compressed_path(&live.path);
    std::fs::write(&zst, crate::compressed::compress(b"a\nb\n")).expect("compressed");
    assert_eq!(texts(&*live.load().await), ["a", "b"]);
    std::fs::write(&live.path, "a\nb\nc\n").expect("written back, grown");
    std::fs::remove_file(&zst).expect("compressed gone");
    let grown = live.load().await;
    assert_same(&grown, &live.whole().await);
    assert_eq!((live.reads().full, live.reads().resumed), (1, 1));
}

/// A short transcript keeps no checkpoint ([`RESUME_MIN_BYTES`]), and a
/// reader that cannot go on reads every version whole.
#[tokio::test]
async fn a_short_transcript_is_read_whole_every_time() {
    let live = Live::new("a\n");
    resume_from(&live.path, RESUME_MIN_BYTES);
    live.load().await;
    live.append("b\n");
    live.load().await;
    assert_eq!((live.reads().full, live.reads().resumed), (2, 0));
}

//! The last parses of the handful of transcripts in play, which every reader
//! shares ([`TRANSCRIPTS`]), with what a parse keeps for the next one to go
//! on from ([`Checkpoint`]) and where the next one starts ([`take_base`]);
//! and the parses of a file waiting their turn ([`LANES`]), in flight
//! ([`IN_FLIGHT`]), or failed ([`FAILED_READS`]).

use std::any::Any;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::transcript::Transcript;
use crate::resume::ReadPoint;

// Targets of the doc links here.
#[cfg(doc)]
use crate::resume::READ_ON_MAX;
#[cfg(doc)]
use crate::TranscriptSources;

/// How many transcripts are remembered; matches `MAX_SUBSCRIPTIONS` (32) so a
/// single client watching many sessions does not thrash the transcript LRU.
pub(super) const TRANSCRIPT_CACHE_MAX: usize = 32;

/// How long a transcript's text has to be before its parse keeps what the
/// next one needs to go on from it ([`Checkpoint`]).
pub const RESUME_MIN_BYTES: u64 = 128 * 1024;

/// How many parses in a row may go on from the one before before a parse
/// reads the file whole again, whatever it could go on from. A backstop for
/// what proving the file only grew cannot see ([`crate::resume`]): a rewrite
/// that keeps both ends of what was read, or a reader that went wrong.
pub const RESUMES_BEFORE_WHOLE: u32 = 64;

/// How long parses may go on from the one before before a parse reads the
/// file whole again: the same backstop as [`RESUMES_BEFORE_WHOLE`], for a
/// session written to slowly, which could otherwise go on from a rewrite the
/// proof cannot see for hours.
pub const WHOLE_READ_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What a parse keeps for the next one to go on from, next to it in the
/// cache: where it stopped, the reader's own state, how many parses in a row
/// went on from one before, and when the file was last read whole
/// ([`RESUMES_BEFORE_WHOLE`], [`WHOLE_READ_EVERY`]). The next parse takes it
/// rather than copying it.
pub(super) struct Checkpoint {
    pub(super) point: ReadPoint,
    pub(super) state: Box<dyn Any + Send>,
    pub(super) resumes: u32,
    pub(super) whole_at: tokio::time::Instant,
}

/// One remembered parse.
pub(super) struct CachedTranscript {
    pub(super) path: PathBuf,
    /// `len:mtime` at the time of the parse — [`crate::file_signature`]'s value, so a
    /// file that grew, shrank or was rewritten in place never matches.
    pub(super) sig: String,
    /// When the parse started, from [`PARSES_STARTED`].
    pub(super) started: u64,
    /// The items, and the fingerprint chain once anybody asked for it — kept
    /// with the parse so every client resuming against it shares one.
    pub(super) transcript: Arc<Transcript>,
    /// What the next parse goes on from, while nobody has taken it.
    pub(super) checkpoint: Option<Checkpoint>,
}

/// Every version's place in the order its parse started: taken when the first
/// caller at a signature starts the parse ([`Flight::started`]).
///
/// Parses of two versions of a file can overlap, and the older one can finish
/// last: it took longer, or its caller went away and a waiter started it again.
/// A parse is never remembered over one that started after it, so a parse of
/// what the file was never pushes out one of what it became: the newer parse
/// stays what the fallback answers and what a caller at the new signature
/// finds. The order parses started, not the signature's mtime: a file put back
/// with an older mtime is still a newer read of it.
pub(super) static PARSES_STARTED: AtomicU64 = AtomicU64::new(0);

/// The last parse of each of the handful of sessions in play.
///
/// Two jobs:
///
/// * Skip the work. Every attached client, the REST detail route and the
///   history route all parse the *same* file at the same signature, and a long
///   transcript is hundreds of megabytes read from byte zero. One parse per
///   change is what the TypeScript's `cachedTranscript` bought too; those who
///   ask while it is being made wait for it ([`IN_FLIGHT`]).
/// * Survive a bad read. A file that vanished under a rotation, a permission
///   change, a disk error must not be reported as *a transcript with no items*:
///   every attached client would repaint an empty session over a perfectly good
///   one. The last good parse is answered instead — at whatever signature it
///   was taken — and a reader that remembers versions is told it is not the
///   one it asked for ([`TranscriptSources::load_checked`]), so it asks again.
///
/// Most recently used last, like the `Map` insertion order the TypeScript's own
/// LRU leans on.
static TRANSCRIPTS: std::sync::LazyLock<Mutex<Vec<CachedTranscript>>> = std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

pub(super) fn lock_transcripts() -> std::sync::MutexGuard<'static, Vec<CachedTranscript>> {
    TRANSCRIPTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Remember a parsed entry unless the one remembered for its path started
/// later ([`PARSES_STARTED`]). A parse left out drops its checkpoint, and so
/// does one pushed out of the cache.
pub(super) fn remember_transcript(entry: CachedTranscript) {
    let mut cache = lock_transcripts();
    if cache
        .iter()
        .any(|existing| existing.path == entry.path && existing.started > entry.started)
    {
        return;
    }
    cache.retain(|existing| existing.path != entry.path);
    cache.push(entry);
    if cache.len() > TRANSCRIPT_CACHE_MAX {
        cache.remove(0);
    }
}

/// What a parse of `file_path` at `sig` starts from ([`take_base`]).
pub(super) enum Base {
    /// The newest parse remembered, its checkpoint taken, to go on from.
    Taken(Taken),
    /// Nothing to go on from: the file is read whole, as `Mode` says.
    Whole(Mode),
    /// A parse of a newer version than the one asked for, taken at `sig`:
    /// the answer, when the file now is that version grown.
    Newer { sig: String, transcript: Arc<Transcript> },
}

/// How a version of a transcript was read, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Whole: there was no parse to go on from, or it had gone on as long as
    /// it may ([`RESUMES_BEFORE_WHOLE`], [`WHOLE_READ_EVERY`]).
    Full,
    /// On from the last parse.
    Resume,
    /// Whole, though there was a parse to go on from: the file was not that
    /// parse's grown, more was appended than [`READ_ON_MAX`], or the reader
    /// would not go on from it.
    Fallback,
}

impl Mode {
    pub(super) fn name(self) -> &'static str {
        match self {
            Mode::Full => "full",
            Mode::Resume => "resume",
            Mode::Fallback => "fallback",
        }
    }
}

/// The parse a parse of `file_path` at `sig` can go on from: the newest one
/// remembered, its checkpoint taken off it; otherwise how the file is read.
///
/// Only when the file can be that parse's grown, as far as two signatures
/// can tell ([`crate::growth`]). A caller whose signature is the older of the
/// two, one that waited behind the parse of a newer version, may be answered
/// with that parse instead ([`Base::Newer`]). A file that can be neither was
/// rewritten (shorter, or with an older mtime, whatever its two ends say):
/// its checkpoint is dropped, and so is one past either backstop, and the
/// file read whole.
pub(super) fn take_base(file_path: &Path, sig: &str) -> Base {
    if DISTRUSTED.lock().expect("distrusted poisoned").remove(file_path) {
        drop_checkpoint(file_path);
        return Base::Whole(Mode::Full);
    }
    let mut cache = lock_transcripts();
    let Some(entry) = cache.iter_mut().find(|entry| entry.path == file_path) else {
        return Base::Whole(Mode::Full);
    };
    if crate::growth(&entry.sig, sig).is_none() {
        if crate::growth(sig, &entry.sig).is_some() {
            return Base::Newer {
                sig: entry.sig.clone(),
                transcript: entry.transcript.clone(),
            };
        }
        let mode = match entry.checkpoint.take() {
            Some(_) => Mode::Fallback,
            None => Mode::Full,
        };
        return Base::Whole(mode);
    }
    let Some(checkpoint) = entry.checkpoint.take() else {
        return Base::Whole(Mode::Full);
    };
    if checkpoint.resumes >= RESUMES_BEFORE_WHOLE || checkpoint.whole_at.elapsed() >= WHOLE_READ_EVERY {
        return Base::Whole(Mode::Full);
    }
    Base::Taken(Taken {
        file_path: file_path.to_path_buf(),
        base: entry.transcript.clone(),
        checkpoint: Some(checkpoint),
    })
}

/// A checkpoint taken off the parse it was kept with, `base`, until the
/// parse going on from it hands the reader its state. Dropped before then
/// (the file could not be read, or the caller went away mid-read), it goes
/// back on `base`, for the next parse to go on from.
pub(super) struct Taken {
    file_path: PathBuf,
    pub(super) base: Arc<Transcript>,
    pub(super) checkpoint: Option<Checkpoint>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        if let Some(checkpoint) = self.checkpoint.take() {
            put_back(&self.file_path, &self.base, checkpoint);
        }
    }
}

/// Put `checkpoint` back on the parse it was taken off, `base`, while that is
/// still the one remembered and has none: a parse that went on from it could
/// not read the file, or went away, and the next one can still go on from it.
/// On any other parse it would be read on from the wrong place.
fn put_back(file_path: &Path, base: &Arc<Transcript>, checkpoint: Checkpoint) {
    let mut cache = lock_transcripts();
    if let Some(entry) = cache
        .iter_mut()
        .find(|entry| entry.path == file_path && Arc::ptr_eq(&entry.transcript, base) && entry.checkpoint.is_none())
    {
        entry.checkpoint = Some(checkpoint);
    }
}

/// Drop the checkpoint of the parse of `file_path` remembered now, so the
/// next parse reads the file whole.
fn drop_checkpoint(file_path: &Path) {
    let mut cache = lock_transcripts();
    if let Some(entry) = cache.iter_mut().find(|entry| entry.path == file_path) {
        entry.checkpoint = None;
    }
}

/// The transcripts whose last parse that went on did not agree with a whole
/// one ([`TranscriptSources::check_against_whole`]): the next parse of each
/// reads the file whole, whatever checkpoint a parse that went on meanwhile
/// left.
static DISTRUSTED: std::sync::LazyLock<Mutex<std::collections::HashSet<PathBuf>>> = std::sync::LazyLock::new(Default::default);

/// Have the next parse of `file_path` read it whole.
pub(super) fn distrust(file_path: &Path) {
    DISTRUSTED.lock().expect("distrusted poisoned").insert(file_path.to_path_buf());
    drop_checkpoint(file_path);
}

/// One lock per transcript that a parse which can go on from another holds
/// from before it takes a checkpoint until it has remembered what it read
/// ([`Lane`]).
///
/// Without it, a parse of one version that comes while another goes on from
/// the checkpoint finds none, and reads the file whole: with two readers on a
/// live session, one in fifteen versions; with a dozen, one in four. With it,
/// that parse waits for the one going on, and goes on from what it read.
/// Only parses of the same file wait on each other, and only those whose
/// reader can go on ([`crate::resume::Resumable`]).
pub(super) static LANES: std::sync::LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// A parse's turn in its transcript's lane ([`LANES`]), which tidies the
/// lane away when nobody else is in it or waiting.
pub(super) struct Lane {
    path: PathBuf,
    turn: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Lane {
    /// Wait for `file_path`'s lane.
    pub(super) async fn enter(file_path: &Path) -> Self {
        let lane = LANES.lock().expect("lanes poisoned").entry(file_path.to_path_buf()).or_default().clone();
        Self {
            path: file_path.to_path_buf(),
            turn: Some(lane.lock_owned().await),
        }
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        drop(self.turn.take());
        let mut lanes = LANES.lock().expect("lanes poisoned");
        if lanes.get(&self.path).is_some_and(|lane| Arc::strong_count(lane) == 1) {
            lanes.remove(&self.path);
        }
    }
}

/// Forget the remembered parse of `file_path`, the way a restart does, for a
/// test of what a reader gets with nothing cached.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_transcript(file_path: &Path) {
    lock_transcripts().retain(|entry| entry.path != file_path);
}

/// The remembered parse for `file_path`, at `sig` when one is demanded.
pub(super) fn cached_transcript(file_path: &Path, sig: Option<&str>) -> Option<Arc<Transcript>> {
    let cache = lock_transcripts();
    cache
        .iter()
        .find(|entry| entry.path == file_path && sig.is_none_or(|sig| entry.sig == sig))
        .map(|entry| entry.transcript.clone())
}

/// The parse of one version in flight.
pub(super) struct Flight {
    /// Its place in [`PARSES_STARTED`], taken when the flight is made. A
    /// waiter that runs the parse again, its first caller gone, keeps it.
    pub(super) started: u64,
    /// What the parse comes to, for everyone waiting on it: the transcript, or
    /// `None` when the file could not be read.
    pub(super) parsed: tokio::sync::OnceCell<Option<Arc<Transcript>>>,
}

/// The parses in flight, by the file and the signature they were asked at.
///
/// One parse per version of a transcript, however many readers want it. A
/// change to a live session reaches the feed's watcher, every attached
/// client's refresh, the history and first-unread routes and the cloud agent's
/// stream at about the same moment, and each asks for the new signature before
/// any parse of it is remembered. Each used to read the file from byte zero:
/// on a 480 MiB transcript one parse took 0.9 s, and six at once about 3 s
/// each and 15 s of CPU between them. Now whoever asks while a parse is in
/// flight waits for it and shares what it gives — the transcript, or the
/// failure that sends each of them to the last good parse.
///
/// Keyed on the signature as well as the path, so a caller only ever gets a
/// parse made for the version it asked about: one still running for an older
/// signature is never handed to a caller of a newer one, nor the other way
/// round. Two versions can be parsed at once.
pub(super) static IN_FLIGHT: std::sync::LazyLock<Mutex<HashMap<(PathBuf, String), Arc<Flight>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// A caller's place on the parse of one version in flight, which tidies the
/// entry away when nobody else holds one — so the map holds only what is in
/// flight, not every version ever read. The same shape as the attention
/// ledger's `FlightGuard`.
pub(super) struct FlightTicket {
    key: (PathBuf, String),
    flight: Option<Arc<Flight>>,
}

impl FlightTicket {
    /// Join the parse of `file_path` at `sig`, making the entry if nobody is on it.
    pub(super) fn join(file_path: &Path, sig: &str) -> Self {
        let key = (file_path.to_path_buf(), sig.to_string());
        let flight = IN_FLIGHT
            .lock()
            .expect("transcript in-flight map poisoned")
            .entry(key.clone())
            .or_insert_with(|| {
                Arc::new(Flight {
                    started: PARSES_STARTED.fetch_add(1, Ordering::Relaxed),
                    parsed: tokio::sync::OnceCell::new(),
                })
            })
            .clone();
        Self { key, flight: Some(flight) }
    }

    pub(super) fn flight(&self) -> &Flight {
        self.flight.as_ref().expect("held until dropped")
    }
}

impl Drop for FlightTicket {
    fn drop(&mut self) {
        // Let go first, so the last of several callers leaving at once sees
        // only the map's own reference, whichever order they take the lock in.
        drop(self.flight.take());
        let mut flights = IN_FLIGHT.lock().expect("transcript in-flight map poisoned");
        if flights.get(&self.key).is_some_and(|flight| Arc::strong_count(flight) == 1) {
            flights.remove(&self.key);
        }
    }
}

/// The signature each transcript last failed to read at, until a read of it
/// works.
///
/// A reader that remembers versions tries one that failed again, later and
/// later (the feed's watcher), and a file that stays unreadable would
/// otherwise say so at every try. It is warned about once per version, and
/// logged at debug level after that.
pub(super) static FAILED_READS: std::sync::LazyLock<Mutex<HashMap<PathBuf, String>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Note that `file_path` could not be read at `sig`: whether it is the first
/// time for that version since the last read of the file that worked.
pub(super) fn first_failure(file_path: &Path, sig: &str) -> bool {
    let mut failed = FAILED_READS.lock().expect("failed reads poisoned");
    failed.insert(file_path.to_path_buf(), sig.to_string()).as_deref() != Some(sig)
}

//! One parse of a session's transcript, with the fingerprint of every prefix
//! of it, and the small cache of the last parses that every reader shares.
//!
//! It reads files and holds no live state, so it sits with the transcript
//! parsers: the live feed, the history routes and the cloud agent's streams
//! all read through it.
//!
//! # Reading on
//!
//! A live transcript is appended to every few seconds, and each version used
//! to be parsed from byte zero: half a second and more for one of 480 MiB, by
//! the feed and the cloud agent on every change. A parse whose reader can go
//! on from it ([`crate::resume::Resumable`]) keeps what the next one needs
//! next to it in the cache ([`Checkpoint`], for a text of at least
//! [`RESUME_MIN_BYTES`]), and the next version is read from there: only the
//! lines appended, with the fingerprint chain made on from the last one's
//! ([`Transcript::resumed`]). That is the same parse a read of the whole
//! file makes, which the readers' tests prove, `DROPPEN_PARSE_ORACLE=1`
//! checks as it runs, and a read of the whole file every
//! [`RESUMES_BEFORE_WHOLE`] parses, or every [`WHOLE_READ_EVERY`], backs up.
//! Whatever cannot be shown to be the last version grown (by the signatures,
//! [`crate::growth`], and the bytes,
//! [`crate::resume::ResumableLines::reopen`]) is read whole, which is no
//! failure; a file that cannot be read fails as it always did, and keeps the
//! checkpoint for the next try, as does a parse whose caller went away.
//!
//! The parses of one file that take a checkpoint go one at a time
//! ([`LANES`]): one that comes while another goes on waits for it, and goes
//! on from what it read.

mod cache;
mod fingerprint;
#[cfg(any(test, feature = "test-support"))]
mod hooks;
mod transcript;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg(any(test, feature = "test-support"))]
pub use cache::forget_transcript;
use cache::{
    cached_transcript, distrust, first_failure, lock_transcripts, remember_transcript, take_base, Base, CachedTranscript, Checkpoint, FlightTicket,
    Lane, Mode, FAILED_READS,
};
pub use cache::{RESUMES_BEFORE_WHOLE, RESUME_MIN_BYTES, WHOLE_READ_EVERY};
pub use fingerprint::{encode_fp, fingerprint_chain, Fp};
#[cfg(any(test, feature = "test-support"))]
pub use hooks::{check_resumes, hold, read_on_at_most, reads_of, resume_from, Gate, Reads};
pub use transcript::{Transcript, RESUME_OVERLAP};

use super::resume::{ResumableLines, Resumed, READ_ON_MAX};
use super::util::TranscriptItem;
use super::{Source, TranscriptSources};
use droppen_instance::paths::Paths;

// Targets of the doc links here, and what `tests` reaches through `use super::*`.
#[cfg(any(doc, test))]
use cache::PARSES_STARTED;
#[cfg(doc)]
use cache::{Taken, LANES};
#[cfg(test)]
use cache::{IN_FLIGHT, TRANSCRIPT_CACHE_MAX};
#[cfg(test)]
use std::sync::atomic::Ordering;

impl TranscriptSources {
    /// Normalize a transcript for the feed and for the history route.
    ///
    /// `sig` is the caller's [`super::file_signature`] for `file_path`, which is what makes
    /// the cache above safe: an unchanged file is never re-read.
    ///
    /// Shared as an `Arc` because the same parse is fanned out to every attached
    /// client and is the only thing a failed read can fall back on; a `Vec` would be
    /// deep-cloned on both paths.
    pub async fn load_items(&self, paths: &Paths, source: Source, file_path: &Path, sig: &str) -> Arc<Vec<Arc<TranscriptItem>>> {
        self.load(paths, source, file_path, sig).await.items.clone()
    }

    /// [`TranscriptSources::load_items`], with the fingerprint chain the feed and
    /// the history route resume against.
    ///
    /// Callers asking at the same `sig` while it is being parsed wait for that
    /// one parse rather than making their own.
    pub async fn load(&self, paths: &Paths, source: Source, file_path: &Path, sig: &str) -> Arc<Transcript> {
        self.load_checked(paths, source, file_path, sig).await.0
    }

    /// [`TranscriptSources::load`], and whether what it answers is the parse
    /// at `sig`: `false` when the read failed and the answer is the last good
    /// parse, of another version, or no items.
    ///
    /// For a reader that remembers which version it was last handed. What a
    /// failed read answers is not the version at `sig`, and taken for it,
    /// `sig` would not be read again until the file changed once more: for a
    /// session gone quiet, never.
    pub async fn load_checked(&self, paths: &Paths, source: Source, file_path: &Path, sig: &str) -> (Arc<Transcript>, bool) {
        if let Some(transcript) = cached_transcript(file_path, Some(sig)) {
            return (transcript, true);
        }
        let ticket = FlightTicket::join(file_path, sig);
        // Whoever runs this is the one parse; everyone else on the ticket
        // waits for it. Should that caller go away mid-parse, the next one
        // waiting runs it instead.
        let flight = ticket.flight();
        let parsed = flight
            .parsed
            .get_or_init(|| async {
                // A parse that finished, and left the map, between the look
                // above and the join.
                if let Some(transcript) = cached_transcript(file_path, Some(sig)) {
                    return Some(transcript);
                }
                // A parse that can go on from another waits its turn in the
                // file's lane, and keeps it until what it read is remembered.
                let resumable = self.get(source).is_some_and(|reader| reader.resumable().is_some());
                let mut lane = match resumable {
                    true => Some(Lane::enter(file_path).await),
                    false => None,
                };
                if let Some(transcript) = cached_transcript(file_path, Some(sig)) {
                    return Some(transcript);
                }
                let began = std::time::Instant::now();
                match self.read_version(paths, source, file_path, sig, &mut lane).await {
                    Ok(Version::Newer(transcript)) => {
                        tracing::debug!(path = %file_path.display(), "a version older than the one remembered, answered with that one");
                        #[cfg(any(test, feature = "test-support"))]
                        hooks::count(file_path, |reads| reads.newer += 1);
                        Some(transcript)
                    }
                    Ok(Version::Read(read)) => {
                        tracing::debug!(
                            path = %file_path.display(),
                            mode = read.mode.name(),
                            bytes = read.bytes,
                            low_water = read.low_water,
                            ms = began.elapsed().as_secs_f64() * 1e3,
                            "read a transcript"
                        );
                        #[cfg(any(test, feature = "test-support"))]
                        hooks::count(file_path, |reads| match read.mode {
                            Mode::Full => reads.full += 1,
                            Mode::Resume => reads.resumed += 1,
                            Mode::Fallback => reads.fallback += 1,
                        });
                        let transcript = Arc::new(read.transcript);
                        remember_transcript(CachedTranscript {
                            path: file_path.to_path_buf(),
                            sig: sig.to_string(),
                            started: flight.started,
                            transcript: transcript.clone(),
                            checkpoint: read.checkpoint,
                        });
                        FAILED_READS.lock().expect("failed reads poisoned").remove(file_path);
                        if let Some(check) = read.check {
                            self.check_against_whole(paths, source, file_path, sig, &transcript, check);
                        }
                        Some(transcript)
                    }
                    Err(error) if first_failure(file_path, sig) => {
                        tracing::warn!(path = %file_path.display(), %error, "cannot read transcript; keeping the last good items");
                        None
                    }
                    Err(error) => {
                        tracing::debug!(path = %file_path.display(), %error, "still cannot read transcript; keeping the last good items");
                        None
                    }
                }
            })
            .await
            .clone();
        drop(ticket);
        // The fallback is looked up by each caller once the parse is over,
        // so it is the last good parse as of now.
        match parsed {
            Some(transcript) => (transcript, true),
            None => {
                let fallback = cached_transcript(file_path, None).unwrap_or_else(|| Arc::new(Transcript::new(file_path, Arc::default())));
                (fallback, false)
            }
        }
    }

    /// The parse of `file_path` at `sig`, when one is remembered. Never a
    /// read: for a reader waiting to try a version again that it could not
    /// read, which another reader may have read since.
    pub fn cached(&self, file_path: &Path, sig: &str) -> Option<Arc<Transcript>> {
        cached_transcript(file_path, Some(sig))
    }

    /// A transcript read now, past the cache and without filling it: for a
    /// reader that walks many sessions once (the cloud agent's first copy of a
    /// machine's history), which would otherwise push out the few parses the
    /// live feeds are sharing. `None` when it cannot be read.
    pub async fn read_uncached(&self, paths: &Paths, source: Source, file_path: &Path) -> Option<Transcript> {
        let parsed = self
            .parse(paths, source, file_path)
            .await
            .map(|items| Transcript::parsed(file_path, items));
        match parsed {
            Ok(transcript) => Some(transcript),
            Err(error) => {
                tracing::warn!(path = %file_path.display(), %error, "cannot read transcript");
                None
            }
        }
    }

    /// The parse of `file_path` the cache holds — it keeps one per path, and
    /// never one that started before the one it replaces ([`PARSES_STARTED`])
    /// — whatever signature it was taken at, and that signature; `None` with
    /// none. Never a read.
    ///
    /// For a reader that proves for itself how much of an older parse still
    /// stands — the history route does, against its client's fingerprint — so
    /// that a transcript appended to every few seconds does not cost it a parse
    /// of the whole file on every request.
    pub fn newest_cached(&self, file_path: &Path) -> Option<(String, Arc<Transcript>)> {
        let cache = lock_transcripts();
        cache
            .iter()
            .find(|entry| entry.path == file_path)
            .map(|entry| (entry.sig.clone(), entry.transcript.clone()))
    }

    /// Read the version of `file_path` at `sig`: on from the newest parse
    /// remembered when its reader can ([`crate::resume::Resumable`]) and the
    /// file is that parse's grown, otherwise whole.
    ///
    /// A file that cannot be read is an error, as a whole read's is, and the
    /// parse it would have gone on from keeps its checkpoint ([`Taken`]):
    /// what was appended is read in full before the reader's state is touched
    /// ([`ResumableLines::reopen`]), so the next read can still go on from
    /// it, and so can one whose caller went away meanwhile. Anything else that
    /// keeps it from going on (a file rewritten, more appended than
    /// [`READ_ON_MAX`], a reader whose other inputs moved) is a read of the
    /// whole file instead.
    ///
    /// A caller asking for an older version than the one remembered (it
    /// waited behind that one's parse in the file's `lane`) is answered with
    /// the newer parse, when the file now is that version grown: the parse of
    /// what the file is now, which a whole read would answer too, without
    /// the whole read. When it is not, the file is read whole outside the
    /// lane, so the versions waiting in it do not wait on that.
    async fn read_version(&self, paths: &Paths, source: Source, file_path: &Path, sig: &str, lane: &mut Option<Lane>) -> std::io::Result<Version> {
        let Some(resumable) = self.get(source).and_then(|reader| reader.resumable()) else {
            let items = self.parse(paths, source, file_path).await?;
            return Ok(Version::Read(Read {
                transcript: Transcript::parsed(file_path, items),
                checkpoint: None,
                mode: Mode::Full,
                bytes: sig.split_once(':').and_then(|(len, _)| len.parse().ok()).unwrap_or(0),
                low_water: 0,
                check: None,
            }));
        };
        let mode = match take_base(file_path, sig) {
            Base::Whole(mode) => mode,
            Base::Newer { sig: newer, transcript } => {
                let now = crate::file_signature(file_path).await;
                if now.is_some_and(|now| crate::growth(&newer, &now).is_some()) {
                    return Ok(Version::Newer(transcript));
                }
                drop(lane.take());
                Mode::Fallback
            }
            Base::Taken(mut taken) => {
                // A check against the whole file has to know the reader's
                // other inputs held still: they are looked at before it reads
                // them.
                let inputs = match oracle_checks(file_path) {
                    true => Some(resumable.inputs(paths, file_path).await),
                    false => None,
                };
                let point = taken.checkpoint.as_ref().expect("taken").point.clone();
                #[cfg(any(test, feature = "test-support"))]
                hooks::pass(file_path, "reopen").await;
                // An error leaves the checkpoint with `taken`, which puts it back.
                match ResumableLines::reopen(file_path, &point, read_on_max(file_path)).await? {
                    None => {
                        taken.checkpoint = None;
                        Mode::Fallback
                    }
                    Some(lines) => {
                        let checkpoint = taken.checkpoint.take().expect("taken");
                        let (resumes, whole_at) = (checkpoint.resumes + 1, checkpoint.whole_at);
                        match resumable
                            .resume(paths, file_path, lines, taken.base.items.to_vec(), checkpoint.state)
                            .await?
                        {
                            Some(resumed) => {
                                let (end, low_water) = (resumed.point.end(), resumed.changed_from);
                                let mut read = Read::of(file_path, Mode::Resume, resumed, Some(&*taken.base), resumes, whole_at, point.end());
                                read.check = inputs.map(|inputs| Check {
                                    end,
                                    low_water,
                                    resumes,
                                    inputs,
                                });
                                return Ok(Version::Read(read));
                            }
                            None => Mode::Fallback,
                        }
                    }
                }
            }
        };
        let read = resumable.read(paths, file_path, ResumableLines::open(file_path).await?).await?;
        Ok(Version::Read(Read::of(file_path, mode, read, None, 0, tokio::time::Instant::now(), 0)))
    }

    /// Check a parse that went on from the last one against one of the whole
    /// file up to where it stopped (`DROPPEN_PARSE_ORACLE`). They have to agree
    /// on every item as written, and so on the fingerprint chain, the one made
    /// on from the parse before included; the chips are left out, since a
    /// file a message names can come or go between the two. When they do not
    /// agree, it is logged and the checkpoint dropped: the next parse reads
    /// the file whole.
    ///
    /// A whole parse costs what going on saved, and a live session goes on
    /// every few seconds. So one check per transcript runs at a time, and a
    /// parse that goes on while one runs is not checked; and it runs on a
    /// blocking thread, not on one serving requests. Nor is a check whose
    /// reader's other inputs moved meanwhile ([`crate::resume::Resumable::inputs`]: a
    /// subagent's meta written, a chat's delivery recorded) taken to say
    /// anything: the two parses read different things.
    fn check_against_whole(&self, paths: &Paths, source: Source, file_path: &Path, sig: &str, resumed: &Arc<Transcript>, check: Check) {
        static CHECKING: std::sync::LazyLock<Mutex<std::collections::HashSet<PathBuf>>> = std::sync::LazyLock::new(Default::default);
        /// A transcript's place in [`CHECKING`], given up however the check ends.
        struct Checking(PathBuf);
        impl Drop for Checking {
            fn drop(&mut self) {
                CHECKING.lock().expect("checking poisoned").remove(&self.0);
            }
        }

        if !CHECKING.lock().expect("checking poisoned").insert(file_path.to_path_buf()) {
            tracing::debug!(path = %file_path.display(), "a check of a parse that went on is still running; this one goes unchecked");
            #[cfg(any(test, feature = "test-support"))]
            hooks::count(file_path, |reads| reads.skipped += 1);
            return;
        }
        let checking = Checking(file_path.to_path_buf());
        let (sources, paths, sig, resumed) = (self.clone(), paths.clone(), sig.to_string(), resumed.clone());
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let file_path = checking.0.clone();
            #[cfg(any(test, feature = "test-support"))]
            hooks::pass_blocking(&file_path, "check");
            handle.block_on(async move {
                let Some(resumable) = sources.get(source).and_then(|reader| reader.resumable()) else {
                    return;
                };
                let before = resumable.inputs(&paths, &file_path).await;
                let whole = match ResumableLines::open_upto(&file_path, check.end).await {
                    Ok(lines) => resumable.read(&paths, &file_path, lines).await,
                    Err(error) => Err(error),
                };
                let after = resumable.inputs(&paths, &file_path).await;
                // Nothing to compare with a file that cannot be read now.
                let Ok(whole) = whole else { return };
                if check.inputs != before || before != after {
                    // Said once per transcript where it shows: a session
                    // whose subagents keep writing may go unchecked for long.
                    static SAID: std::sync::LazyLock<Mutex<std::collections::HashSet<PathBuf>>> = std::sync::LazyLock::new(Default::default);
                    if SAID.lock().expect("said poisoned").insert(file_path.clone()) {
                        tracing::info!(path = %file_path.display(), "what the reader reads besides the transcript moved; the check says nothing, here or next time it does");
                    } else {
                        tracing::debug!(path = %file_path.display(), "what the reader reads besides the transcript moved; the check says nothing");
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    hooks::count(&file_path, |reads| reads.inconclusive += 1);
                    return;
                }
                let whole = Transcript::new(&file_path, Arc::new(whole.items));
                let (ours, theirs) = (resumed.chain(), whole.chain());
                let differs = (ours != theirs).then(|| ours.iter().zip(theirs.iter()).position(|(a, b)| a != b).unwrap_or(ours.len().min(theirs.len())));
                if let Some(link) = differs {
                    tracing::error!(
                        path = %file_path.display(),
                        %sig,
                        item = link.saturating_sub(1),
                        end = check.end,
                        low_water = check.low_water,
                        resumes = check.resumes,
                        items = resumed.len(),
                        whole = whole.len(),
                        "a parse that went on from the last one is not the whole file's; the next one reads it whole"
                    );
                    distrust(&file_path);
                }
                #[cfg(any(test, feature = "test-support"))]
                hooks::count(&file_path, |reads| {
                    reads.checked += 1;
                    reads.mismatched += u32::from(differs.is_some());
                });
            });
            drop(checking);
        });
    }
}

/// What a check of a parse that went on needs ([`TranscriptSources::check_against_whole`]).
struct Check {
    /// Where the parse stopped reading.
    end: u64,
    low_water: usize,
    resumes: u32,
    /// The reader's other inputs before the parse read them.
    inputs: u64,
}

/// What a parse of a version comes to ([`TranscriptSources::read_version`]).
enum Version {
    /// The version, read.
    Read(Read),
    /// The parse of a newer version, remembered already, which answers a
    /// caller of an older one.
    Newer(Arc<Transcript>),
}

/// A version of a transcript, read.
struct Read {
    transcript: Transcript,
    checkpoint: Option<Checkpoint>,
    mode: Mode,
    /// How many bytes of the text were read.
    bytes: u64,
    /// The lowest index whose item may differ from the parse this one went
    /// on from; 0 for a read of the whole file.
    low_water: usize,
    /// Its check against the whole file, when one is to be made.
    check: Option<Check>,
}

impl Read {
    /// `resumed`, read in `mode` from byte `from` on, going on from `base` if
    /// it did; its checkpoint kept when the text is long enough
    /// ([`RESUME_MIN_BYTES`]), counting `resumes` parses in a row that went
    /// on since the file was read whole at `whole_at`.
    fn of(
        file_path: &Path,
        mode: Mode,
        resumed: Resumed,
        base: Option<&Transcript>,
        resumes: u32,
        whole_at: tokio::time::Instant,
        from: u64,
    ) -> Self {
        let end = resumed.point.end();
        let low_water = resumed.changed_from;
        let transcript = match base {
            Some(base) => Transcript::resumed(file_path, resumed.items, base, low_water),
            None => {
                let mut items = resumed.items;
                items.shrink_to_fit();
                Transcript::new(file_path, Arc::new(items))
            }
        };
        let checkpoint = (end >= resume_min_bytes(file_path)).then(|| Checkpoint {
            point: resumed.point,
            state: resumed.state,
            resumes,
            whole_at,
        });
        Self {
            transcript,
            checkpoint,
            mode,
            bytes: end.saturating_sub(from),
            low_water,
            check: None,
        }
    }
}

/// Whether a parse that went on from the last one is checked against a
/// parse of the whole file: with `DROPPEN_PARSE_ORACLE=1` in the server's
/// environment. Off by default, since a check costs the very parse going on
/// saves; a way to watch the readers on real transcripts.
static ORACLE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("DROPPEN_PARSE_ORACLE").is_ok_and(|value| value == "1"));

/// Whether parses of `file_path` that go on are checked ([`ORACLE`]).
fn oracle_checks(file_path: &Path) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if hooks::checked(file_path) {
        return true;
    }
    let _ = file_path;
    *ORACLE
}

/// How long `file_path`'s text has to be for its parse to keep a checkpoint.
fn resume_min_bytes(file_path: &Path) -> u64 {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(bytes) = hooks::knob(file_path, "threshold") {
        return bytes;
    }
    let _ = file_path;
    RESUME_MIN_BYTES
}

/// The most a parse of `file_path` reads on from the last one.
fn read_on_max(file_path: &Path) -> u64 {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(bytes) = hooks::knob(file_path, "read on") {
        return bytes;
    }
    let _ = file_path;
    READ_ON_MAX
}

#[cfg(test)]
mod tests;

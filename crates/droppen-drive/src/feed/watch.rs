//! The one task per session that watches its transcript, state and draft.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::Drive;
use droppen_base::watch;
use droppen_instance::paths::Paths;
use droppen_provider::drafts::Draft;
use droppen_sessions::{file_signature, Source, TranscriptSources};

use super::frames::{draft_frame, state_frame};
use super::registry::{Broadcast, FeedRegistry, Latest, LatestDraft};
use super::state::load_session_state;
use super::{DRAFT_THROTTLE, STATE_INTERVAL, WATCH_DEBOUNCE};

/// Everything the watcher task needs to identify and serve one session.
pub(super) struct WatchTarget {
    pub(super) drive: Arc<Drive>,
    /// Weak so a watcher never keeps the registry (and therefore the whole
    /// application state) alive past shutdown.
    pub(super) registry: std::sync::Weak<FeedRegistry>,
    pub(super) key: String,
    pub(super) source: Source,
    pub(super) id: String,
    pub(super) file_path: PathBuf,
    pub(super) latest: Latest,
    pub(super) latest_draft: LatestDraft,
    /// The session's draft, or `None` for a session that cannot have one.
    pub(super) drafts: Option<tokio::sync::watch::Receiver<Draft>>,
    /// The `draft` frame the watcher starts out believing it has sent.
    pub(super) sent_draft: String,
    /// See [`FeedRegistry::poke`].
    pub(super) poke: Arc<tokio::sync::Notify>,
}

/// The one task per session that watches the file and pushes frames.
pub(super) async fn watch_session(target: WatchTarget, last_sig: String, tx: broadcast::Sender<Broadcast>, cancel: CancellationToken) {
    let WatchTarget {
        drive,
        registry,
        key,
        source,
        id,
        file_path,
        latest,
        latest_draft,
        mut drafts,
        mut sent_draft,
        poke,
    } = target;
    let mut events = watch::watch_file(&file_path, WATCH_DEBOUNCE);
    let mut poll = tokio::time::interval(STATE_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll.tick().await; // the first tick is immediate
    let mut last_state = Value::Null;
    let mut seen = Seen { sig: last_sig, failed: None };
    // The session's draft, for a claude session. A change arms a send at most
    // [`DRAFT_THROTTLE`] after the last one, and the send reads whatever the
    // draft is by then: the `watch` keeps only the latest value, so a burst of
    // changes is one frame without anything here having to merge them.
    let mut draft_due: Option<tokio::time::Instant> = None;
    let mut draft_sent_at: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = poll.tick() => {
                if !push_state(&drive, source, &id, &tx, &mut last_state).await {
                    break;
                }
            }
            _ = poke.notified() => {
                if !push_state(&drive, source, &id, &tx, &mut last_state).await {
                    break;
                }
                continue;
            }
            changed = draft_changed(&mut drafts), if draft_due.is_none() => {
                if !changed {
                    // The store let the channel go, which it does not while a
                    // receiver is held; stop listening rather than spin on it.
                    drafts = None;
                    continue;
                }
                let now = tokio::time::Instant::now();
                draft_due = Some(draft_sent_at.map_or(now, |at| (at + DRAFT_THROTTLE).max(now)));
                continue;
            }
            () = until(draft_due) => {
                draft_due = None;
                draft_sent_at = Some(tokio::time::Instant::now());
                let draft = drafts.as_mut().map(|rx| rx.borrow_and_update().clone()).unwrap_or_default();
                push_draft(&draft, &tx, &latest_draft, &mut sent_draft);
                continue;
            }
            event = events.recv() => {
                if event.is_none() {
                    // The watcher died; the poll backstop still refreshes.
                    events = watch::never();
                    continue;
                }
            }
        }

        match refresh_items(&drive.paths, &drive.transcripts, source, &file_path, &tx, &latest, &mut seen).await {
            None => break,
            Some(true) => {
                // What landed may be a steered message claude folded into its
                // running turn. Its resident takes it off the queue and pokes
                // this feed, so the state frame saying so follows the transcript
                // frame that shows it rather than a poll later.
                drive.providers.transcript_grew(source, &id);
            }
            Some(false) => {}
        }
    }

    // Whatever ended the loop, this feed can no longer produce a frame. Drop it
    // from the registry before the sockets are told, so an attach racing the
    // teardown starts a fresh watcher instead of joining this dead one.
    if let Some(registry) = registry.upgrade() {
        registry.stop(&key, &tx);
    }
    let _ = tx.send(Broadcast::Closed);
    tracing::debug!(%source, %id, "session feed watcher stopped");
}

/// Returns `false` once the session is gone and the feed should close.
///
/// The state is polled every [`STATE_INTERVAL`] and sent only when it changed.
/// It is compared as JSON values, which ignore the order of an object's keys,
/// so a map whose order varies from read to read cannot resend an unchanged
/// state every poll.
async fn push_state(drive: &Arc<Drive>, source: Source, id: &str, tx: &broadcast::Sender<Broadcast>, last_state: &mut Value) -> bool {
    let Some(state) = load_session_state(drive, source, id).await else {
        return false;
    };
    let frame = state_frame(&state);
    if frame == *last_state {
        return true;
    }
    let json = frame.to_string();
    *last_state = frame;
    let _ = tx.send(Broadcast::State(Arc::from(json.as_str())));
    true
}

/// Wait for the session's draft to change: `false` once its channel is gone,
/// never for a session that has none.
async fn draft_changed(drafts: &mut Option<tokio::sync::watch::Receiver<Draft>>) -> bool {
    match drafts {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

/// Sleep until `at`, or for ever when there is nothing to wait for.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Send `draft`, unless it is exactly what was sent last.
///
/// The version is part of what is compared, so a frame is only ever
/// suppressed when it is the very same draft — and never when a socket that
/// attached in between was handed something else.
fn push_draft(draft: &Draft, tx: &broadcast::Sender<Broadcast>, latest_draft: &LatestDraft, sent: &mut String) {
    let next = draft_frame(draft);
    if next == *sent {
        return;
    }
    *sent = next;
    let frame: Arc<str> = Arc::from(sent.as_str());
    *latest_draft.lock().expect("feed latest draft poisoned") = Some(frame.clone());
    let _ = tx.send(Broadcast::Draft(frame));
}

/// The longest the watcher waits before reading again a version of the
/// transcript it could not read ([`FailedRead`]).
pub(super) const FAILED_READ_MAX_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

/// How early a poll may come and still end the wait of a [`FailedRead`]:
/// half a poll.
pub(super) const FAILED_READ_SLACK: std::time::Duration = std::time::Duration::from_millis(STATE_INTERVAL.as_millis() as u64 / 2);

/// What the watcher has made of the transcript.
#[derive(Debug, Default)]
pub(super) struct Seen {
    /// The signature of the version it last sent.
    pub(super) sig: String,
    /// A newer version it could not read, while it waits to read it again.
    pub(super) failed: Option<FailedRead>,
}

/// A version of the transcript the watcher could not read, and when it reads
/// it again.
///
/// The first retry waits a poll ([`STATE_INTERVAL`]), and each one after that
/// waits twice as long, up to [`FAILED_READ_MAX_DELAY`]. A transcript that
/// stays unreadable is not worth a parse every poll: a 500 MiB one damaged at
/// its end costs over a second of CPU per try, and the watcher sends no state
/// or draft frame meanwhile. The retry is on a clock, not on a file event: a
/// disk error that cleared or a permission put back changes neither the
/// length nor the mtime. A new version is read at once.
///
/// The wait is counted from the end of the failed read, and a poll within
/// [`FAILED_READ_SLACK`] of its end counts as at it: the poll that falls
/// there is otherwise lost to the time the read took, and the retry waits a
/// poll more. A version some other reader has parsed meanwhile (a REST
/// detail, say) ends the wait at once: it is taken from the cache, no read.
#[derive(Debug)]
pub(super) struct FailedRead {
    pub(super) sig: String,
    pub(super) delay: std::time::Duration,
    pub(super) retry_at: tokio::time::Instant,
}

/// Read the transcript again if it changed: `Some(true)` when it did and
/// everyone has been told, `Some(false)` when it had not or could not be read,
/// and `None` once it is gone and the feed should close.
pub(super) async fn refresh_items(
    paths: &Paths,
    transcripts: &TranscriptSources,
    source: Source,
    file_path: &Path,
    tx: &broadcast::Sender<Broadcast>,
    latest: &Latest,
    seen: &mut Seen,
) -> Option<bool> {
    let sig = file_signature(file_path).await?;
    if sig == seen.sig {
        return Some(false);
    }
    let waiting = |failed: &FailedRead| failed.sig == sig && tokio::time::Instant::now() + FAILED_READ_SLACK < failed.retry_at;
    let (transcript, current) = if seen.failed.as_ref().is_some_and(waiting) {
        let Some(transcript) = transcripts.cached(file_path, &sig) else {
            return Some(false);
        };
        (transcript, true)
    } else {
        transcripts.load_checked(paths, source, file_path, &sig).await
    };
    if !current {
        // The read failed, and what came back is the last good parse (or no
        // items), not the version at `sig`. Nothing is sent and `sig` is not
        // taken as seen, so it is read again once the wait is over, rather
        // than leave every client on the old items until the file next
        // changes.
        let delay = match seen.failed.take() {
            Some(failed) if failed.sig == sig => (failed.delay * 2).min(FAILED_READ_MAX_DELAY),
            _ => STATE_INTERVAL,
        };
        let retry_at = tokio::time::Instant::now() + delay;
        seen.failed = Some(FailedRead { sig, delay, retry_at });
        return Some(false);
    }
    // Fingerprinted here, once, rather than by whichever client gets to it
    // first while the others wait on the lock. Each client then cuts its own
    // delta against the version it holds (`FeedAttachment::catch_up`): a file
    // that shrank or was rewritten shows up there as an early first
    // difference, and a different file as no common prefix at all.
    transcript.chain();
    seen.sig = sig.clone();
    seen.failed = None;
    *latest.lock().expect("feed latest poisoned") = (sig.clone(), transcript.clone());
    let _ = tx.send(Broadcast::Transcript { sig, transcript });
    Some(true)
}

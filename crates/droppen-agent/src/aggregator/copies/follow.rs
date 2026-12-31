//! Each stream's task: it reads one stream from its cursor (or the start),
//! folds what a signed head releases into a slot of its own, and tells the
//! copies task.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use droppen_client::follow::{check_page, Floor, FollowError, Follower, Step};
use droppen_client::link::Link;
use droppen_proto::frame::Frame;
use droppen_proto::record::SignedHead;
use droppen_proto::stream::Manifest;
use droppen_proto::wire::client::DeviceToHub;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{copied, Fold, FoldError, Keys, PageSource, Report, Update, FRESH_EVERY, MAX_SESSION_BYTES, SESSION_WRITE_EVERY};
use crate::aggregator::access::Want;
use crate::aggregator::live::{Key, LiveCopies, Published, Slot};
use crate::aggregator::store::Kind;

#[cfg(doc)]
use super::resume_key;

/// How a stream's task starts: from the start (never below the copy's
/// floor, when it had one), or from a stored cursor.
pub(super) enum Start {
    Fresh {
        floor: Option<Floor>,
    },
    /// `head_key`: the host's key the cursor was verified under when it was
    /// stored ([`resume_key`]: for a row older than renewals, the key the
    /// host joined with).
    Resume {
        head: SignedHead,
        state: String,
        head_key: [u8; 32],
    },
}

/// One stream to follow, and where to.
pub(super) struct Task {
    pub(super) want: Want,
    /// The host's Ed25519 key.
    pub(super) machine_key: [u8; 32],
    /// The keys it renewed away from: a stored cursor may carry one.
    pub(super) retired: Vec<[u8; 32]>,
    pub(super) keys: Keys,
    pub(super) start: Start,
    pub(super) link: Arc<Link>,
    pub(super) pages: PageSource,
    pub(super) tx: mpsc::UnboundedSender<Report>,
    /// Where the copy is published for the local gateway once caught up.
    pub(super) live: Arc<LiveCopies>,
}

/// Where a stream's task starts reading, and the copy it folds into.
///
/// A stored cursor was verified, when it was stored, under the key recorded
/// with it — one the host held (`keys_at`): it may have renewed its identity
/// key since — and is checked under exactly that key again, never under
/// whichever retired key happens to verify. One that is not is read again
/// from the start.
pub(super) fn started(want: &Want, machine_key: [u8; 32], retired: &[[u8; 32]], keys: &Keys, start: Start) -> (Follower, Fold) {
    let fresh = |floor| (Follower::new(want.stream, machine_key, &keys.0).with_floor(floor), Fold::empty(want.kind));
    match start {
        Start::Fresh { floor } => fresh(floor),
        Start::Resume { head, state, head_key } => {
            let signed_by = head_key;
            let held = (signed_by == machine_key || retired.contains(&signed_by)) && head.verify(&signed_by);
            let floor = held.then(|| Floor::of(&head));
            match (
                Follower::resume_stored(want.stream, machine_key, &signed_by, retired, &keys.0, head),
                Fold::restore(want.kind, &state),
            ) {
                (Ok(f), Some(fold)) => (f, fold),
                _ => fresh(floor),
            }
        }
    }
}

/// Why fetching a checkpoint's pages stopped before completing the manifest.
enum FetchError {
    /// Cancelled by `stop` while waiting on a page.
    Stopped,
    /// A session's fetched pages passed [`MAX_SESSION_BYTES`].
    TooLarge,
    /// Fetching or verifying a page failed with an error message.
    Failed(String),
}

/// Per-stream state held while [`follow_stream`] drives one subscription.
struct StreamFollower {
    want: Want,
    machine_key: [u8; 32],
    key: Key,
    follower: Follower,
    pages: PageSource,
    tx: mpsc::UnboundedSender<Report>,
    live: Arc<LiveCopies>,
    slot: Slot,
    /// Whether the slot is the one the gateway shows (once caught up).
    published: bool,
    /// When the last copy was emitted to the copies task: session copies go out
    /// at most once every [`SESSION_WRITE_EVERY`].
    last_emit: Option<tokio::time::Instant>,
    /// Whether folded session changes are waiting for the next emit window.
    /// The gateway is never held back.
    dirty: bool,
    /// When the last [`Update::Fresh`] heartbeat was sent to the copies task.
    last_fresh: Option<tokio::time::Instant>,
}

impl StreamFollower {
    /// Build a stream's follower and unpublished [`Slot`] from `task`,
    /// returning the link separately so [`follow_stream`] owns the channel
    /// lifecycle.
    fn new(task: Task) -> (Arc<Link>, Self) {
        let Task {
            want,
            machine_key,
            retired,
            keys,
            start,
            link,
            pages,
            tx,
            live,
        } = task;
        let key = Key::new(&want.host, want.kind, &want.name);
        let (follower, fold) = started(&want, machine_key, &retired, &keys, start);
        let slot: Slot = Arc::new(Mutex::new(Published::new(fold, follower.from_seq(), 0).signed_by(machine_key)));
        (
            link,
            Self {
                want,
                machine_key,
                key,
                follower,
                pages,
                tx,
                live,
                slot,
                published: false,
                last_emit: None,
                dirty: false,
                last_fresh: None,
            },
        )
    }

    /// Everything this task tells, and every copy it shows, carries the host
    /// key it verifies under: once the host renewed it, a task cancelled for
    /// that — but still running a frame that won the race with the cancel —
    /// has nothing taken from it, by the copies task (`Live::admits`) or the
    /// gateway ([`LiveCopies::set_signers`]).
    fn send(&self, update: Update) {
        let _ = self.tx.send((self.machine_key, update));
    }

    /// Mark the stream too large for the gateway and report it to the copies task.
    fn too_large(&self) {
        self.live.too_large_as(&self.key, Some(self.machine_key));
        self.send(Update::TooLarge { want: self.want.clone() });
    }

    /// Report a terminal stream failure to the copies task.
    fn failed(&self, error: String, unauthorized: bool) {
        self.send(Update::Failed {
            want: self.want.clone(),
            error,
            unauthorized,
        });
    }

    /// Where the follower stands, on the slot.
    fn stand(&self, held: &mut Published) {
        held.seq = self.follower.from_seq();
        held.time_ms = self.follower.freshest_ms().unwrap_or(held.time_ms);
    }

    /// Serialise the folded slot and send [`Update::State`], or mark a session
    /// too large and break when its JSON passes [`MAX_SESSION_BYTES`].
    fn emit(&self) -> ControlFlow<()> {
        let (state, index) = {
            // Lock only to read the fold; drop before `too_large` or `send`.
            let held = self.slot.lock().expect("slot");
            let index = match &held.fold {
                Fold::Index(copy) => Some(copy.clone()),
                _ => None,
            };
            (held.fold.to_json(), index)
        };
        if self.want.kind == Kind::Session && state.len() > MAX_SESSION_BYTES {
            self.too_large();
            return ControlFlow::Break(());
        }
        self.send(Update::State(Box::new(copied(&self.want, &self.follower, state, index))));
        ControlFlow::Continue(())
    }

    /// When a deferred session copy is next due to emit.
    fn next_emit_due(&self) -> tokio::time::Instant {
        self.last_emit.map_or_else(tokio::time::Instant::now, |at| at + SESSION_WRITE_EVERY)
    }

    /// Whether deferred session changes have a cursor to flush under.
    ///
    /// `GONE` clears the follower's cursor while `synced` stays true; flushing
    /// before a replacement head arrives would drop the stored cursor and floor.
    fn can_flush_dirty(&self) -> bool {
        self.dirty && self.follower.head().is_some()
    }

    /// Emit the copy now, changed or not, and start a new write window.
    fn emit_now(&mut self) -> ControlFlow<()> {
        self.dirty = false;
        self.last_emit = Some(tokio::time::Instant::now());
        self.emit()
    }

    /// Decode one incoming frame, reporting refusals or broken-stream errors.
    fn on_frame(&mut self, frame: Frame) -> ControlFlow<(), Step> {
        match self.follower.on_frame(frame) {
            Ok(step) => ControlFlow::Continue(step),
            Err(FollowError::Refused(code)) => {
                self.failed(format!("refused: {code}"), false);
                ControlFlow::Break(())
            }
            Err(FollowError::Broken(why)) => {
                self.failed(why, false);
                ControlFlow::Break(())
            }
        }
    }

    /// Fetch the pages of a machine-signed manifest up to 8 concurrently in
    /// manifest order, verifying each page as it arrives and enforcing `stop`
    /// and (for sessions) [`MAX_SESSION_BYTES`] after each page.
    async fn fetch_pages(&self, manifest: &Manifest, stop: &CancellationToken) -> Result<Vec<Vec<u8>>, FetchError> {
        use futures_util::stream::{self, StreamExt as _};
        const PAGE_FETCH_CONCURRENCY: usize = 8;
        let mut data: Vec<Vec<u8>> = Vec::with_capacity(manifest.pages.len());
        let mut fetched = 0usize;
        let mut page_stream = stream::iter(manifest.pages.iter().copied().enumerate())
            .map(|(i, hash)| {
                let pages = &self.pages;
                let stream_id = &self.want.stream;
                async move { (i, pages.fetch(stream_id, &hash).await) }
            })
            .buffered(PAGE_FETCH_CONCURRENCY);
        loop {
            let next = tokio::select! {
                next = page_stream.next() => next,
                () = stop.cancelled() => return Err(FetchError::Stopped),
            };
            let Some((i, page)) = next else {
                return Ok(data);
            };
            let page = page.map_err(FetchError::Failed)?;
            check_page(manifest, i, &page).map_err(|e| FetchError::Failed(e.to_string()))?;
            fetched += page.len();
            data.push(page);
            if self.want.kind == Kind::Session && fetched > MAX_SESSION_BYTES {
                return Err(FetchError::TooLarge);
            }
        }
    }

    /// Fetch a checkpoint manifest's pages and apply it to the follower.
    async fn fetch_checkpoint(&mut self, manifest: &Manifest, stop: &CancellationToken) -> ControlFlow<(), Step> {
        let data = match self.fetch_pages(manifest, stop).await {
            Ok(data) => data,
            Err(FetchError::Stopped) => return ControlFlow::Break(()),
            Err(FetchError::TooLarge) => {
                self.too_large();
                return ControlFlow::Break(());
            }
            Err(FetchError::Failed(error)) => {
                let unauthorized = error.contains(" 401");
                self.failed(error, unauthorized);
                return ControlFlow::Break(());
            }
        };
        match self.follower.checkpoint(manifest, &data) {
            Ok(step) => ControlFlow::Continue(step),
            Err(error) => {
                self.failed(error.to_string(), false);
                ControlFlow::Break(())
            }
        }
    }

    /// Process one incoming frame, fetching checkpoint pages if needed.
    async fn step(&mut self, frame: Frame, stop: &CancellationToken) -> ControlFlow<()> {
        let step = match self.on_frame(frame)? {
            Step::Checkpoint(manifest) => self.fetch_checkpoint(&manifest, stop).await?,
            other => other,
        };
        self.handle_step(step)
    }

    /// Dispatch one resolved [`Step`] to the slot, gateway, and copies task.
    fn handle_step(&mut self, step: Step) -> ControlFlow<()> {
        match step {
            Step::Nothing | Step::Checkpoint(_) => ControlFlow::Continue(()),
            Step::Missing => {
                self.live.missing_as(&self.key, Some(self.machine_key));
                self.send(Update::Missing { want: self.want.clone() });
                ControlFlow::Continue(())
            }
            Step::Synced => self.handle_synced(),
            Step::Released { reset, bodies } if bodies.is_empty() && !reset => {
                self.handle_heartbeat();
                ControlFlow::Continue(())
            }
            Step::Released { reset, bodies } => self.handle_batch(reset, &bodies),
        }
    }

    /// Finish catch-up and publish the slot to the local gateway.
    fn handle_synced(&mut self) -> ControlFlow<()> {
        self.emit_now()?;
        // Caught up: this is what the page sees from now on.
        // Drop the slot lock before `live.publish`, which acquires it itself.
        self.stand(&mut self.slot.lock().expect("slot"));
        self.published = self.live.publish(&self.key, self.want.epoch, &self.slot);
        ControlFlow::Continue(())
    }

    /// A heartbeat (a head over nothing new): the copy is unchanged and
    /// current as of it — said now and then via [`Update::Fresh`] (when synced,
    /// not `dirty`, and at least [`FRESH_EVERY`] since the last), never
    /// rewritten; the page hears of it at once once caught up.
    fn handle_heartbeat(&mut self) {
        if !self.follower.synced() {
            return;
        }
        {
            // Keep the slot locked across `stand` and `live.deliver` so
            // subscribers see the new position atomically; drop it before
            // `live.publish` (which locks the slot) and before `send`.
            let mut held = self.slot.lock().expect("slot");
            self.stand(&mut held);
            if self.published {
                self.live.deliver(&self.key, &self.slot, &held, false, &[]);
            } else {
                drop(held);
                // Missing at first and there since: shown from now on.
                self.published = self.live.publish(&self.key, self.want.epoch, &self.slot);
            }
        }
        let quiet = self.last_fresh.is_none_or(|at| at.elapsed() >= FRESH_EVERY);
        if !self.dirty && quiet {
            if let Some(head) = self.follower.head().cloned() {
                self.last_fresh = Some(tokio::time::Instant::now());
                self.send(Update::Fresh {
                    want: self.want.clone(),
                    head,
                    at_ms: self.follower.freshest_ms(),
                });
            }
        }
    }

    /// Fold a released batch into the slot under its lock.
    fn fold_into_slot(&self, reset: bool, bodies: &[(u16, Vec<u8>)]) -> Result<(), FoldError> {
        // Released on return before `live.publish`, `too_large`, `failed`, or `emit`.
        let mut held = self.slot.lock().expect("slot");
        if reset {
            held.fold = Fold::empty(self.want.kind);
        }
        let folded = bodies.iter().try_for_each(|b| held.fold.apply(b));
        match &folded {
            Ok(()) => {
                self.stand(&mut held);
                if self.published && self.follower.synced() {
                    self.live.deliver(&self.key, &self.slot, &held, reset, bodies);
                }
            }
            // Half applied: not one to show — taken back while the
            // slot is still held, so no page subscribes to it meanwhile.
            Err(FoldError::Bad(_)) if self.published => self.live.retract(&self.key, &self.slot),
            Err(_) => {}
        }
        folded
    }

    /// Fold a released batch or reset and update the gateway and copies task.
    fn handle_batch(&mut self, reset: bool, bodies: &[(u16, Vec<u8>)]) -> ControlFlow<()> {
        match self.fold_into_slot(reset, bodies) {
            // Missing at first and created since (no `Synced` on the
            // way): caught up, it is shown from now on.
            Ok(()) if !self.published && self.follower.synced() => {
                self.published = self.live.publish(&self.key, self.want.epoch, &self.slot);
            }
            Ok(()) => {}
            Err(FoldError::TooLarge) => {
                self.too_large();
                return ControlFlow::Break(());
            }
            Err(FoldError::Bad(error)) => {
                // (Retracted in `fold_into_slot`, under the slot's lock; the next read publishes again.)
                self.failed(error, false);
                return ControlFlow::Break(());
            }
        }
        if !self.follower.synced() {
            return ControlFlow::Continue(());
        }
        let now = tokio::time::Instant::now();
        let held_back = self.want.kind == Kind::Session && self.last_emit.is_some_and(|at| now < at + SESSION_WRITE_EVERY);
        if held_back {
            self.dirty = true;
            return ControlFlow::Continue(());
        }
        self.last_emit = Some(now);
        self.emit()
    }
}

/// Follow one stream until the link closes, `stop`, or an error.
///
/// The copy is folded into a [`Slot`] of its own, published for the local
/// gateway once the catch-up is over; from then on each released batch is
/// folded and handed to the page under the slot's lock ([`super::super::live`]).
pub(super) async fn follow_stream(task: Task, stop: CancellationToken) {
    let (link, mut stream) = StreamFollower::new(task);
    let (ch, mut rx) = link.reserve();
    if link
        .send(Frame::Sub {
            ch,
            stream: stream.want.stream,
            from_seq: stream.follower.from_seq(),
        })
        .is_err()
    {
        link.release(ch);
        return;
    }
    loop {
        let due = stream.next_emit_due();
        let frame = tokio::select! {
            frame = rx.recv() => match frame {
                Some(frame) => frame,
                None => {
                    // Only a link drop flushes deferred state; errors and `too_large`
                    // leave the loop without emitting half-folded state or a second report.
                    if stream.can_flush_dirty() && !stop.is_cancelled() {
                        let _ = stream.emit();
                    }
                    break;
                }
            },
            () = tokio::time::sleep_until(due), if stream.can_flush_dirty() => {
                if stream.emit_now().is_break() {
                    break;
                }
                continue;
            }
            () = stop.cancelled() => break,
        };
        if stream.step(frame, &stop).await.is_break() {
            break;
        }
    }
    let _ = link.send_control(&DeviceToHub::StreamUnsub { ch });
    link.release(ch);
}

#[cfg(test)]
mod tests;

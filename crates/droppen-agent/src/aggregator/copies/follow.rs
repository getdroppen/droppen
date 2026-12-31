//! Each stream's task: it reads one stream from its cursor (or the start),
//! folds what a signed head releases into a slot of its own, and tells the
//! copies task.

use std::sync::{Arc, Mutex};

use droppen_client::follow::{check_page, Floor, FollowError, Follower, Step};
use droppen_client::link::Link;
use droppen_proto::frame::Frame;
use droppen_proto::record::SignedHead;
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

/// Follow one stream until the link closes, `stop`, or an error.
///
/// The copy is folded into a [`Slot`] of its own, published for the local
/// gateway once the catch-up is over; from then on each released batch is
/// folded and handed to the page under the slot's lock ([`super::super::live`]).
pub(super) async fn follow_stream(task: Task, stop: CancellationToken) {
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
    let (mut follower, fold) = started(&want, machine_key, &retired, &keys, start);
    // Everything this task tells, and every copy it shows, carries the host
    // key it verifies under: once the host renewed it, a
    // task cancelled for that — but still running a frame that won the race
    // with the cancel — has nothing taken from it, by the copies task
    // ([`Live::admits`]) or the gateway ([`LiveCopies::set_signers`]).
    let send = |update: Update| {
        let _ = tx.send((machine_key, update));
    };
    let slot: Slot = Arc::new(Mutex::new(Published::new(fold, follower.from_seq(), 0).signed_by(machine_key)));
    // Whether the slot is the one the gateway shows (once caught up).
    let mut published = false;
    let (ch, mut rx) = link.reserve();
    if link
        .send(Frame::Sub {
            ch,
            stream: want.stream,
            from_seq: follower.from_seq(),
        })
        .is_err()
    {
        link.release(ch);
        return;
    }
    let too_large = || {
        live.too_large_as(&key, Some(machine_key));
        send(Update::TooLarge { want: want.clone() });
    };
    let emit = |follower: &Follower| -> Result<(), ()> {
        let (state, index) = {
            let held = slot.lock().expect("slot");
            let index = match &held.fold {
                Fold::Index(copy) => Some(copy.clone()),
                _ => None,
            };
            (held.fold.to_json(), index)
        };
        if want.kind == Kind::Session && state.len() > MAX_SESSION_BYTES {
            too_large();
            return Err(());
        }
        send(Update::State(Box::new(copied(&want, follower, state, index))));
        Ok(())
    };
    let failed = |error: String, unauthorized: bool| {
        send(Update::Failed {
            want: want.clone(),
            error,
            unauthorized,
        });
    };
    // Where the follower stands, on the slot.
    let stand = |held: &mut Published, follower: &Follower| {
        held.seq = follower.from_seq();
        held.time_ms = follower.freshest_ms().unwrap_or(held.time_ms);
    };
    // A session's copy is serialised and sent at most every
    // SESSION_WRITE_EVERY (the end of the catch-up at once): `dirty` holds
    // what is folded and not sent yet. The gateway is never held back.
    let mut last_emit: Option<tokio::time::Instant> = None;
    let mut dirty = false;
    let mut last_fresh: Option<tokio::time::Instant> = None;
    loop {
        let due = last_emit.map_or_else(tokio::time::Instant::now, |at| at + SESSION_WRITE_EVERY);
        let frame = tokio::select! {
            frame = rx.recv() => match frame {
                Some(frame) => frame,
                None => break,
            },
            () = tokio::time::sleep_until(due), if dirty => {
                dirty = false;
                last_emit = Some(tokio::time::Instant::now());
                if emit(&follower).is_err() {
                    break;
                }
                continue;
            }
            () = stop.cancelled() => break,
        };
        let mut step = match follower.on_frame(frame) {
            Ok(step) => step,
            Err(FollowError::Refused(code)) => {
                failed(format!("refused: {code}"), false);
                break;
            }
            Err(FollowError::Broken(why)) => {
                failed(why, false);
                break;
            }
        };
        if let Step::Checkpoint(manifest) = step {
            // The manifest is the machine's (the follower checked its
            // signature); fetch up to 8 pages concurrently in manifest order,
            // verifying each page as it arrives and respecting `stop` and
            // `MAX_SESSION_BYTES`.
            use futures_util::stream::{self, StreamExt as _};
            const PAGE_FETCH_CONCURRENCY: usize = 8;
            let mut data: Vec<Vec<u8>> = Vec::with_capacity(manifest.pages.len());
            let mut fetched = 0usize;
            let mut outcome = Ok(());
            let mut page_stream = stream::iter(manifest.pages.iter().copied().enumerate())
                .map(|(i, hash)| {
                    let pages = &pages;
                    let stream_id = &want.stream;
                    async move { (i, pages.fetch(stream_id, &hash).await) }
                })
                .buffered(PAGE_FETCH_CONCURRENCY);
            while let Some((i, page)) = tokio::select! {
                next = page_stream.next() => next,
                () = stop.cancelled() => {
                    outcome = Err(None);
                    None
                }
            } {
                match page
                    .map_err(Some)
                    .and_then(|page| check_page(&manifest, i, &page).map(|()| page).map_err(|e| Some(e.to_string())))
                {
                    Ok(page) => {
                        fetched += page.len();
                        data.push(page);
                    }
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
                if want.kind == Kind::Session && fetched > MAX_SESSION_BYTES {
                    outcome = Err(Some(String::new()));
                    break;
                }
            }
            match outcome {
                Ok(()) => {}
                // Stopped.
                Err(None) => break,
                Err(Some(error)) if error.is_empty() => {
                    too_large();
                    break;
                }
                Err(Some(error)) => {
                    let unauthorized = error.contains(" 401");
                    failed(error, unauthorized);
                    break;
                }
            }
            step = match follower.checkpoint(&manifest, &data) {
                Ok(step) => step,
                Err(error) => {
                    failed(error.to_string(), false);
                    break;
                }
            };
        }
        match step {
            Step::Nothing | Step::Checkpoint(_) => {}
            Step::Missing => {
                live.missing_as(&key, Some(machine_key));
                send(Update::Missing { want: want.clone() });
            }
            Step::Synced => {
                dirty = false;
                last_emit = Some(tokio::time::Instant::now());
                if emit(&follower).is_err() {
                    break;
                }
                // Caught up: this is what the page sees from now on.
                stand(&mut slot.lock().expect("slot"), &follower);
                published = live.publish(&key, want.epoch, &slot);
            }
            Step::Released { reset, bodies } => {
                // A heartbeat (a head over nothing new): the copy is unchanged
                // and current as of it — said now and then, never rewritten;
                // the page hears of it at once.
                if bodies.is_empty() && !reset {
                    if follower.synced() {
                        let mut held = slot.lock().expect("slot");
                        stand(&mut held, &follower);
                        if published {
                            live.deliver(&key, &slot, &held, false, &[]);
                        } else {
                            drop(held);
                            // Missing at first and there since: shown from now on.
                            published = live.publish(&key, want.epoch, &slot);
                        }
                    }
                    let quiet = last_fresh.is_none_or(|at| at.elapsed() >= FRESH_EVERY);
                    if follower.synced() && !dirty && quiet {
                        if let Some(head) = follower.head().cloned() {
                            last_fresh = Some(tokio::time::Instant::now());
                            send(Update::Fresh {
                                want: want.clone(),
                                head,
                                at_ms: follower.freshest_ms(),
                            });
                        }
                    }
                    continue;
                }
                let folded = {
                    let mut held = slot.lock().expect("slot");
                    if reset {
                        held.fold = Fold::empty(want.kind);
                    }
                    let folded = bodies.iter().try_for_each(|b| held.fold.apply(b));
                    match &folded {
                        Ok(()) => {
                            stand(&mut held, &follower);
                            if published && follower.synced() {
                                live.deliver(&key, &slot, &held, reset, &bodies);
                            }
                        }
                        // Half applied: not one to show — taken back while the
                        // slot is still held, so no page subscribes to it meanwhile.
                        Err(FoldError::Bad(_)) if published => live.retract(&key, &slot),
                        Err(_) => {}
                    }
                    folded
                };
                match folded {
                    // Missing at first and created since (no `Synced` on the
                    // way): caught up, it is shown from now on.
                    Ok(()) if !published && follower.synced() => published = live.publish(&key, want.epoch, &slot),
                    Ok(()) => {}
                    Err(FoldError::TooLarge) => {
                        too_large();
                        break;
                    }
                    Err(FoldError::Bad(error)) => {
                        // (Retracted above, under the slot's lock; the next read publishes again.)
                        failed(error, false);
                        break;
                    }
                }
                if !follower.synced() {
                    continue;
                }
                let now = tokio::time::Instant::now();
                let held_back = want.kind == Kind::Session && last_emit.is_some_and(|at| now < at + SESSION_WRITE_EVERY);
                if held_back {
                    dirty = true;
                    continue;
                }
                last_emit = Some(now);
                if emit(&follower).is_err() {
                    break;
                }
            }
        }
    }
    // Stopped by the link or the copies task: what was folded and not sent goes now.
    if dirty && !stop.is_cancelled() {
        let _ = emit(&follower);
    }
    let _ = link.send_control(&DeviceToHub::StreamUnsub { ch });
    link.release(ch);
}

#[cfg(test)]
mod tests;

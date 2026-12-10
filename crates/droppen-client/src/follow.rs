//! Following one stream for good, as the local install keeps its copies
//! (`docs/local-aggregator.md`, S1-5): the reader of [`crate::streams`], but
//! resumable and sans-IO.
//!
//! A [`Follower`] takes the frames of one subscription (`SUB {ch, stream,
//! from_seq}` on a [`crate::link::Link`]) and says what they mean
//! ([`Step`]). It releases nothing a machine-signed head does not cover, and
//! its cursor ([`Follower::head`]) is the last such head: kept with what was
//! folded from the bodies, it lets a later follower carry on where this one
//! stopped ([`Follower::resume`], subscribing from [`Follower::from_seq`])
//! instead of reading the stream again.
//!
//! - `GONE` (the hub compacted the tail under the reader): everything starts
//!   again; the next bodies released replace what was folded (`reset`).
//! - `CHECKPOINT`: the caller fetches the manifest's pages and hands them to
//!   [`Follower::checkpoint`], which checks each against the signed list.
//! - A record that does not open or link, a head the records do not match,
//!   a refused subscription: an error. The caller drops the follower (and
//!   keeps what it folded so far) and reads the stream again from the start,
//!   later.
//!
//! **A hostile hub** can withhold, but it cannot forge or roll back:
//!
//! - a checkpoint's manifest is checked against the machine's signature the
//!   moment it arrives, before a single page is fetched, and each page
//!   against the manifest as it comes ([`check_page`]);
//! - a [`Floor`] — the newest head the copy was seen at, kept with it and
//!   handed to the follower that reads the stream again — is checked where
//!   results become visible: at the end of the catch-up (`stream_synced`)
//!   and on every head after it. A head there that is older in time and not
//!   past the floor in sequence means the hub replays the machine's own
//!   older, genuine signatures, or withholds what came after: refused, and
//!   the copy the caller holds stays. During the catch-up anything genuine
//!   is taken — an honest hub's newest checkpoint is usually older than its
//!   newest records. `GONE` is taken only for records past where the reader
//!   stands. A stream the machine deleted and wrote again from 0 has newer
//!   heads, so it is still read.

use droppen_proto::frame::Frame;
use droppen_proto::record::{LogReader, SignedHead, StreamHead, StreamId};
use droppen_proto::stream::{open_page, page_hash, reader_from_manifest, Manifest, SealedPage};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::link::CONTROL_FRAME;

/// What a frame meant.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing for the caller.
    Nothing,
    /// The hub has no such stream (yet): the subscription stays and follows.
    Missing,
    /// The catch-up ended: what was released so far is the stream as the
    /// hub holds it.
    Synced,
    /// Start from this manifest: fetch its pages (in order), then
    /// [`Follower::checkpoint`].
    Checkpoint(Box<Manifest>),
    /// Bodies a machine-signed head released, in order, with their format;
    /// `reset`: they replace everything released before (a checkpoint's
    /// pages, or the stream read again after `GONE`). Empty when a head only
    /// said the stream is still current.
    Released { reset: bool, bodies: Vec<(u16, Vec<u8>)> },
}

/// Why following stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowError {
    /// The hub refused the subscription (`stream_refused`): its code.
    Refused(String),
    /// What arrived does not verify, open or link: read the stream again.
    Broken(String),
}

impl std::fmt::Display for FollowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FollowError::Refused(code) => write!(f, "the hub refused the subscription: {code}"),
            FollowError::Broken(why) => f.write_str(why),
        }
    }
}

fn broken(e: impl std::fmt::Display) -> FollowError {
    FollowError::Broken(e.to_string())
}

/// The newest a copy is known to have been: its last released head's place
/// in the stream and the machine's time on it. Whatever is older on both
/// counts is a rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floor {
    pub next_seq: u64,
    pub time_ms: u64,
}

/// A head signed further ahead of this device's clock than this does not
/// raise a floor's time past that clock.
const AHEAD_MAX_MS: u64 = 24 * 60 * 60 * 1000;

impl Floor {
    /// The floor a released head sets, by this device's clock now.
    pub fn of(head: &SignedHead) -> Self {
        Self::at(head, crate::now_ms())
    }

    /// The floor a released head sets at `now_ms`. A machine whose clock ran
    /// more than [`AHEAD_MAX_MS`] ahead (say, by a year) would otherwise set
    /// a floor no honest head reaches until then — a stream it rewrites from
    /// 0 after its clock is put right would be refused for that long. Such a
    /// head's time counts as `now_ms`.
    pub fn at(head: &SignedHead, now_ms: u64) -> Self {
        let time_ms = head.head.time_ms;
        Self {
            next_seq: head.head.next_seq,
            time_ms: if time_ms > now_ms.saturating_add(AHEAD_MAX_MS) {
                now_ms
            } else {
                time_ms
            },
        }
    }

    /// Whether `head` would move the copy back: signed earlier and not past
    /// this floor in the stream.
    pub fn undercut_by(&self, head: &StreamHead) -> bool {
        head.time_ms < self.time_ms && head.next_seq <= self.next_seq
    }

    /// The newer of the two on each count.
    fn raise(self, other: Floor) -> Floor {
        Floor {
            next_seq: self.next_seq.max(other.next_seq),
            time_ms: self.time_ms.max(other.time_ms),
        }
    }
}

/// Check page `i` of `manifest` as it arrives, before the next is fetched.
pub fn check_page(manifest: &Manifest, i: usize, data: &[u8]) -> Result<(), FollowError> {
    match manifest.pages.get(i) {
        Some(hash) if page_hash(data) == *hash => Ok(()),
        _ => Err(broken("a page that is not the one the manifest names")),
    }
}

/// One stream, followed.
pub struct Follower {
    stream: StreamId,
    machine_key: [u8; 32],
    keys: Vec<(u32, Zeroizing<[u8; 32]>)>,
    reader: LogReader,
    /// The last head that released anything (or the one resumed from).
    head: Option<SignedHead>,
    /// The machine's key `head` was checked under: its key now, but for the
    /// head resumed from — the key it was stored under, which may be one
    /// it renewed away from since.
    head_key: [u8; 32],
    /// Whether the reader starts from something (a head, a manifest): a
    /// checkpoint at or behind it is not taken again.
    anchored: bool,
    /// The next bodies released replace what was folded.
    reset: bool,
    synced: bool,
    /// Nothing older than this is released.
    floor: Option<Floor>,
}

impl Follower {
    /// From the start of `stream`, written by the machine whose Ed25519 key
    /// is `machine_key`; `keys`: the machine-key epochs held.
    pub fn new(stream: StreamId, machine_key: [u8; 32], keys: &[(u32, [u8; 32])]) -> Self {
        let keys: Vec<_> = keys.iter().map(|(e, k)| (*e, Zeroizing::new(*k))).collect();
        let mut f = Self {
            stream,
            machine_key,
            reader: LogReader::new(stream, machine_key),
            keys,
            head: None,
            head_key: machine_key,
            anchored: false,
            reset: true,
            synced: false,
            floor: None,
        };
        f.add_keys();
        f
    }

    /// Release nothing older than `floor` (the copy's last released head,
    /// when the stream is read again from the start).
    pub fn with_floor(mut self, floor: Option<Floor>) -> Self {
        self.floor = match (self.floor, floor) {
            (Some(a), Some(b)) => Some(a.raise(b)),
            (a, b) => a.or(b),
        };
        self
    }

    /// The floor now.
    pub fn floor(&self) -> Option<Floor> {
        self.floor
    }

    fn rolls_back(&self, head: &StreamHead) -> bool {
        self.floor.is_some_and(|f| f.undercut_by(head))
    }

    /// A head released up to. The floor rises with what becomes visible
    /// only (after the catch-up): during it, the reader may pass through
    /// older heads of an honest hub on the way to its newest.
    fn released(&mut self, head: SignedHead) {
        if self.synced {
            self.raise_floor(&head);
        }
        self.head = Some(head);
        self.head_key = self.machine_key;
        self.anchored = true;
    }

    fn raise_floor(&mut self, head: &SignedHead) {
        let floor = Floor::of(head);
        self.floor = Some(self.floor.map_or(floor, |f| f.raise(floor)));
    }

    /// Carry on after `head`, a head this reader released up to before
    /// (checked again here: it must be `stream`'s, signed by the machine).
    pub fn resume(stream: StreamId, machine_key: [u8; 32], keys: &[(u32, [u8; 32])], head: SignedHead) -> Result<Self, FollowError> {
        Self::resume_stored(stream, machine_key, &machine_key, &[], keys, head)
    }

    /// [`Follower::resume`] from a position this device stored, after the
    /// machine may have renewed its identity key
    /// (`docs/host-identity-rotation.md` §5.4): `head` is checked under
    /// exactly `signed_by`, the machine's key this device verified it under
    /// when it stored it — which must be the machine's key now or one the
    /// chain says it held (`retired`: its `retired_keys`, what `keys_at`
    /// reads), never any key that happens to verify. Everything that comes
    /// from the network after it is checked under `machine_key` only:
    /// nothing a retired key signs anew is taken.
    pub fn resume_stored(
        stream: StreamId,
        machine_key: [u8; 32],
        signed_by: &[u8; 32],
        retired: &[[u8; 32]],
        keys: &[(u32, [u8; 32])],
        head: SignedHead,
    ) -> Result<Self, FollowError> {
        if head.head.stream != stream {
            return Err(broken("a cursor of another stream"));
        }
        if *signed_by != machine_key && !retired.contains(signed_by) {
            return Err(broken("a cursor stored under a key the chain does not say the machine held"));
        }
        if !head.verify(signed_by) {
            return Err(broken("a cursor its recorded key did not sign"));
        }
        let reader = LogReader::from_stored_head(machine_key, signed_by, &head).map_err(broken)?;
        let mut f = Self::new(stream, machine_key, keys);
        f.reader = reader;
        f.add_keys();
        f.raise_floor(&head);
        f.released(head);
        f.head_key = *signed_by;
        f.reset = false;
        Ok(f)
    }

    fn add_keys(&mut self) {
        for (epoch, mk) in &self.keys {
            self.reader.add_epoch(*epoch, mk);
        }
    }

    /// Where to subscribe from (`SUB from_seq`).
    pub fn from_seq(&self) -> u64 {
        self.reader.confirmed_next()
    }

    /// The cursor: the newest machine-signed head released up to.
    pub fn head(&self) -> Option<&SignedHead> {
        self.head.as_ref()
    }

    /// The machine's key [`Follower::head`] was checked under — what a
    /// cursor stored from it must be checked under again
    /// ([`Follower::resume_stored`]): the machine's key now for any head
    /// from the network, and for the head resumed from, until a newer one
    /// is released, the key it was stored under (one the machine may have
    /// renewed away from since).
    pub fn head_key(&self) -> Option<[u8; 32]> {
        self.head.as_ref().map(|_| self.head_key)
    }

    /// The stream followed.
    pub fn stream(&self) -> StreamId {
        self.stream
    }

    /// Whether the catch-up ended.
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// The time (ms) of the newest head the machine signed for this stream.
    pub fn freshest_ms(&self) -> Option<u64> {
        self.reader.freshest_ms()
    }

    /// What `frame` (on this subscription's route) means.
    pub fn on_frame(&mut self, frame: Frame) -> Result<Step, FollowError> {
        match frame {
            Frame::Unknown {
                ty: CONTROL_FRAME, payload, ..
            } => {
                let v: Value = serde_json::from_slice(&payload).map_err(broken)?;
                match v["t"].as_str() {
                    Some("stream_synced") => {
                        self.synced = true;
                        if v["exists"] != true {
                            return Ok(Step::Missing);
                        }
                        // What the catch-up reached is what becomes visible:
                        // not older than the copy already seen.
                        if let Some(floor) = self.floor {
                            match &self.head {
                                Some(head) if !floor.undercut_by(&head.head) => {}
                                _ => {
                                    return Err(broken(format!(
                                        "the hub's newest is behind the copy (seq {}): withheld or rolled back, refused",
                                        floor.next_seq
                                    )))
                                }
                            }
                        }
                        if let Some(head) = self.head.clone() {
                            self.raise_floor(&head);
                        }
                        Ok(Step::Synced)
                    }
                    Some("stream_refused") => Err(FollowError::Refused(v["code"].as_str().unwrap_or("unknown").to_string())),
                    _ => Ok(Step::Nothing),
                }
            }
            Frame::Gone { first_seq, .. } => {
                // Only records past where the reader stands can be gone from
                // under it; anything else is the hub moving it back.
                if first_seq <= self.reader.confirmed_next() {
                    return Err(broken(format!(
                        "GONE from {first_seq}, at or before {} already released: refused",
                        self.reader.confirmed_next()
                    )));
                }
                self.reader = LogReader::new(self.stream, self.machine_key);
                self.add_keys();
                self.head = None;
                self.anchored = false;
                self.reset = true;
                Ok(Step::Nothing)
            }
            Frame::Checkpoint { manifest, upto_seq, .. } => {
                let manifest = Manifest::decode(&manifest).map_err(broken)?;
                if manifest.upto_seq() != upto_seq || manifest.stream() != self.stream {
                    return Err(broken("a checkpoint frame whose manifest stands elsewhere"));
                }
                // The machine's signature first: no page is fetched for a manifest it did not sign.
                if !manifest.verify(&self.machine_key) {
                    return Err(broken("a manifest the machine did not sign"));
                }
                // A compaction behind what is held already: nothing new in it.
                if self.anchored && self.reader.confirmed_next() >= upto_seq {
                    return Ok(Step::Nothing);
                }
                if self.synced && self.rolls_back(&manifest.head.head) {
                    return Err(broken("a checkpoint older than the copy: refused"));
                }
                Ok(Step::Checkpoint(Box::new(manifest)))
            }
            Frame::Recs { records, .. } => {
                for record in &records {
                    self.reader.push(record).map_err(|e| broken(format!("record {}: {e}", record.seq)))?;
                }
                Ok(Step::Nothing)
            }
            Frame::Head { head, .. } => {
                let head = SignedHead::decode(&head).map_err(broken)?;
                let before = self.reader.confirmed_next();
                // After the catch-up, a head is visible at once: not older than the copy.
                // Check `rolls_back` first so normal advancing heads don't verify Ed25519 twice
                // (`self.reader.confirm` verifies `head` right below).
                if self.synced && self.rolls_back(&head.head) && head.verify(&self.machine_key) {
                    return Err(broken("a head older than the copy: refused"));
                }
                match self.reader.confirm(&head) {
                    Ok(released) => {
                        // A head older than what is released moves nothing.
                        if head.head.next_seq < before {
                            return Ok(Step::Nothing);
                        }
                        self.released(head);
                        Ok(Step::Released {
                            reset: std::mem::take(&mut self.reset),
                            bodies: released.into_iter().map(|o| (o.fmt, o.body)).collect(),
                        })
                    }
                    Err(droppen_proto::record::RecordError::Incomplete { .. }) => Err(broken("the hub's head covers records it did not send")),
                    Err(e) => Err(broken(format!("a head the records do not match: {e}"))),
                }
            }
            _ => Ok(Step::Nothing),
        }
    }

    /// Start from `manifest` ([`Step::Checkpoint`]) with its pages, as
    /// fetched, in its order: each must be the one the signed manifest names
    /// and open under a key held. Its pages are released at once (the
    /// manifest is the machine's signature over them), replacing everything.
    pub fn checkpoint(&mut self, manifest: &Manifest, pages: &[Vec<u8>]) -> Result<Step, FollowError> {
        if manifest.stream() != self.stream {
            return Err(broken("a manifest of another stream"));
        }
        if pages.len() != manifest.pages.len() {
            return Err(broken("not every page of the manifest"));
        }
        if self.synced && self.rolls_back(&manifest.head.head) {
            return Err(broken("a checkpoint older than the copy: refused"));
        }
        let mut reader = reader_from_manifest(self.machine_key, manifest).map_err(broken)?;
        let mut bodies = Vec::with_capacity(pages.len());
        let mut derived: Option<(u32, Zeroizing<[u8; 32]>)> = None;
        for (i, data) in pages.iter().enumerate() {
            check_page(manifest, i, data)?;
            let page = SealedPage::decode(data).map_err(broken)?;
            let key = match &derived {
                Some((epoch, k)) if *epoch == page.epoch => k,
                _ => {
                    let mk = self
                        .keys
                        .iter()
                        .find(|(e, _)| *e == page.epoch)
                        .map(|(_, k)| k)
                        .ok_or_else(|| broken(format!("no key for epoch {}", page.epoch)))?;
                    let k = droppen_proto::record::stream_key(mk, &self.stream);
                    &derived.insert((page.epoch, k)).1
                }
            };
            let opened = open_page(key, &self.stream, &page).map_err(broken)?;
            bodies.push((opened.fmt, opened.body));
        }
        for (epoch, mk) in &self.keys {
            reader.add_epoch(*epoch, mk);
        }
        self.reader = reader;
        self.released(manifest.head.clone());
        self.reset = false;
        Ok(Step::Released { reset: true, bodies })
    }
}

#[cfg(test)]
mod tests;

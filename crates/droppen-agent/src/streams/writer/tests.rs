use super::super::store::{Kind, NewStream};
use super::*;
use droppen_proto::record::{self, LogReader, SignedHead};
use droppen_proto::stream::{open_page, reader_from_manifest, SealedPage};

const MK: [u8; 32] = [0x5a; 32];

/// The hub, in memory: a CAS log per stream, pages, a manifest, heads —
/// and the byte-identical retry rule.
#[derive(Default)]
struct FakeHub {
    records: HashMap<StreamId, Vec<SealedRecord>>,
    first: HashMap<StreamId, u64>,
    next: HashMap<StreamId, u64>,
    pages: HashMap<[u8; 32], Vec<u8>>,
    manifest: HashMap<StreamId, Manifest>,
    head: HashMap<StreamId, SignedHead>,
    /// Commit, then lose the answer (the connection drops).
    lose_next_answer: bool,
    /// The machine renewed its identity key to this one: the hub (and a
    /// reader) take its signatures only.
    renewed: Option<[u8; 32]>,
}

impl FakeHub {
    /// The machine's key as the hub has it.
    fn machine_key(&self) -> [u8; 32] {
        self.renewed.unwrap_or_else(|| signing().verifying_key().to_bytes())
    }

    fn take(&mut self, frame: Frame) -> Option<Frame> {
        let answer = match frame {
            Frame::Append {
                ch,
                stream,
                expect_seq,
                records,
            } => {
                let next = *self.next.get(&stream).unwrap_or(&0);
                let log = self.records.entry(stream).or_default();
                if next == expect_seq {
                    log.extend(records.iter().cloned());
                    let head = expect_seq + records.len() as u64;
                    self.next.insert(stream, head);
                    Some(Frame::Ack { ch, stream, head })
                } else if next == expect_seq + records.len() as u64
                    && log.iter().filter(|r| r.seq >= expect_seq).cloned().collect::<Vec<_>>() == records
                {
                    Some(Frame::Ack { ch, stream, head: next })
                } else {
                    Some(Frame::Conflict { ch, stream, head: next })
                }
            }
            Frame::Page { hash, data, .. } => {
                assert_eq!(droppen_proto::stream::page_hash(&data), hash);
                self.pages.insert(hash, data);
                None
            }
            Frame::Checkpoint {
                ch,
                stream,
                upto_seq,
                manifest,
            } => {
                let m = Manifest::decode(&manifest).unwrap();
                assert!(m.verify(&self.machine_key()));
                assert!(m.pages.iter().all(|p| self.pages.contains_key(p)), "pages before the checkpoint");
                let next = *self.next.get(&stream).unwrap_or(&0);
                if upto_seq > next {
                    self.records.insert(stream, Vec::new());
                    self.next.insert(stream, upto_seq);
                    self.first.insert(stream, upto_seq);
                }
                self.manifest.insert(stream, m.clone());
                self.head.insert(stream, m.head.clone());
                Some(Frame::Ack {
                    ch,
                    stream,
                    head: upto_seq.max(next),
                })
            }
            Frame::Head { head, .. } => {
                let head = SignedHead::decode(&head).unwrap();
                self.head.insert(head.head.stream, head);
                None
            }
            _ => None,
        };
        if self.lose_next_answer && answer.is_some() {
            self.lose_next_answer = false;
            return None;
        }
        answer
    }

    /// What a fresh device reads: the manifest's pages, then the records,
    /// released only under the newest head.
    fn read(&self, stream: StreamId) -> Vec<Vec<u8>> {
        let key_pub = self.machine_key();
        let mut bodies = Vec::new();
        let mut reader = match self.manifest.get(&stream) {
            Some(m) => {
                let mut r = reader_from_manifest(key_pub, m).unwrap();
                r.add_epoch(0, &MK);
                let key = stream_key(&MK, &stream);
                for hash in &m.pages {
                    let page = SealedPage::decode(&self.pages[hash]).unwrap();
                    bodies.push(open_page(&key, &stream, &page).unwrap().body);
                }
                r
            }
            None => {
                let mut r = LogReader::new(stream, key_pub);
                r.add_epoch(0, &MK);
                r
            }
        };
        let from = reader.confirmed_next();
        for rec in self.records.get(&stream).into_iter().flatten().filter(|r| r.seq >= from) {
            reader.push(rec).expect("a continuous chain");
        }
        if let Some(head) = self.head.get(&stream) {
            bodies.extend(reader.confirm(head).expect("the head covers the records").into_iter().map(|o| o.body));
        }
        bodies
    }
}

fn signing() -> SigningKey {
    SigningKey::from_bytes(&[0x77; 32])
}

fn writer(dir: &std::path::Path) -> Writer {
    let mut w = Writer::new(Store::at(&dir.join("streams.db")), signing());
    w.add_key(0, Zeroizing::new(MK));
    w
}

fn step(text: &str, cursor: &str) -> Step {
    Step {
        fmt: record::FMT_FEED_V1,
        body: text.as_bytes().to_vec(),
        cursor: cursor.into(),
        diff: None,
    }
}

/// Send `frames`, feed the answers back, send the head after each commit.
fn exchange(w: &mut Writer, hub: &mut FakeHub, frames: Vec<Frame>) -> Vec<Answer> {
    let mut answers = Vec::new();
    for frame in frames {
        if let Some(answer) = hub.take(frame) {
            let a = match answer {
                Frame::Ack { ch, head, .. } => w.on_ack(ch, head, 1),
                Frame::Conflict { ch, head, .. } => w.on_conflict(ch, head),
                _ => Answer::Unknown,
            };
            if let Answer::Committed { stream, .. } = &a {
                let row = w.store.get(stream).unwrap();
                hub.take(w.head(&row, 10).unwrap());
            }
            answers.push(a);
        }
    }
    answers
}

#[test]
fn appends_are_written_ahead_committed_on_ack_and_survive_a_lost_ack_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let stream = record::stream_id(&MK, "claude", "s1").unwrap();
    let mut hub = FakeHub::default();
    let mut w = writer(dir.path());
    let row = w.store.create(
        &stream,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "s1",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    let f = w.append(&row, &[step("one", "c1"), step("two", "c2")]).unwrap().unwrap();
    assert_eq!(exchange(&mut w, &mut hub, vec![f]), vec![Answer::Committed { stream, checkpoint: false }]);
    let row = w.store.get(&stream).unwrap();
    assert_eq!((row.next_seq, row.cursor.as_str(), row.pending.is_none()), (2, "c2", true));

    // The hub commits the next append and the answer is lost; the agent "crashes".
    let f = w.append(&row, &[step("three", "c3")]).unwrap().unwrap();
    hub.lose_next_answer = true;
    assert!(exchange(&mut w, &mut hub, vec![f]).is_empty());
    drop(w);
    let mut w = writer(dir.path());
    let row = w.store.get(&stream).unwrap();
    assert_eq!((row.next_seq, row.cursor.as_str()), (2, "c2"), "nothing moved without the ACK");
    // Re-sent byte for byte: the hub acknowledges what it already holds, and nothing is doubled.
    let again = w.resend(&row).unwrap();
    assert_eq!(
        exchange(&mut w, &mut hub, vec![again]),
        vec![Answer::Committed { stream, checkpoint: false }]
    );
    let row = w.store.get(&stream).unwrap();
    assert_eq!((row.next_seq, row.cursor.as_str()), (3, "c3"));
    assert_eq!(hub.read(stream), vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]);
}

#[test]
fn a_cas_conflict_is_answered_with_a_rebase_readers_restart_from() {
    let dir = tempfile::tempdir().unwrap();
    let stream = record::stream_id(&MK, "claude", "s2").unwrap();
    let mut hub = FakeHub::default();
    let mut w = writer(dir.path());
    let row = w.store.create(
        &stream,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "s2",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    let f = w.append(&row, &[step("one", "c1")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    // The hub moved on without us (another writer with the stream key, or our lost state).
    hub.next.insert(stream, 7);
    let row = w.store.get(&stream).unwrap();
    let f = w.append(&row, &[step("two", "c2")]).unwrap().unwrap();
    let answers = exchange(&mut w, &mut hub, vec![f]);
    assert_eq!(answers, vec![Answer::Conflict { stream, head: 7 }]);
    let row = w.store.get(&stream).unwrap();
    assert!(row.pending.is_none(), "the refused append is dropped");
    // The rebase: the whole state as a page, at the hub's head, with a fresh link.
    let plan = Plan {
        fmt: record::FMT_FEED_V1,
        pages: vec![PageSpec::New {
            body: b"state: one two".to_vec(),
            from: 0,
            to: 2,
            fp: "fp2".into(),
            last_ms: None,
            window: false,
        }],
        upto: 7.max(row.next_seq),
        fresh_link: true,
        cursor: "c2".into(),
        state_bytes: 14,
        rows: None,
    };
    let frames = w.checkpoint(&row, plan, 5).unwrap();
    assert_eq!(exchange(&mut w, &mut hub, frames), vec![Answer::Committed { stream, checkpoint: true }]);
    let row = w.store.get(&stream).unwrap();
    assert_eq!(
        (row.next_seq, row.cursor.as_str(), row.manifest_upto, row.pages.len()),
        (7, "c2", Some(7), 1)
    );
    assert_ne!(row.link, [0; 32]);
    // And appends carry on from the rebase, readable from the start.
    let f = w.append(&row, &[step("three", "c3")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    assert_eq!(hub.read(stream), vec![b"state: one two".to_vec(), b"three".to_vec()]);
}

/// Host identity renewal (`docs/host-identity-rotation.md` §5.4): readers
/// take a manifest from the hub under the machine's current key only, so
/// after a renewal a stream nothing rewrites (outside the sync window)
/// gets its manifest signed again — the same position, link and pages,
/// no page sent again — and reads as before under the new key.
#[test]
fn a_manifest_is_signed_again_with_a_renewed_key_without_its_pages() {
    let dir = tempfile::tempdir().unwrap();
    let stream = record::stream_id(&MK, "claude", "old").unwrap();
    let mut hub = FakeHub::default();
    let mut w = writer(dir.path());
    let row = w.store.create(
        &stream,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "old",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    let f = w.append(&row, &[step("one", "c1"), step("two", "c2")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    let row = w.store.get(&stream).unwrap();
    let plan = Plan {
        fmt: record::FMT_FEED_V1,
        pages: vec![PageSpec::body(b"state: one two".to_vec())],
        upto: row.next_seq,
        fresh_link: false,
        cursor: "c2".into(),
        state_bytes: 14,
        rows: None,
    };
    let frames = w.checkpoint(&row, plan, 5).unwrap();
    exchange(&mut w, &mut hub, frames);
    let before = w.store.get(&stream).unwrap();
    assert_eq!(before.manifest_upto, Some(before.next_seq));
    let pages = hub.pages.len();
    drop(w);
    // Renewed: the writer starts again with the new key.
    let renewed = SigningKey::from_bytes(&[0x78; 32]);
    hub.renewed = Some(renewed.verifying_key().to_bytes());
    assert!(
        !hub.manifest[&stream].verify(&renewed.verifying_key().to_bytes()),
        "the old key signed it"
    );
    let mut w = Writer::new(Store::at(&dir.path().join("streams.db")), renewed.clone());
    w.add_key(0, Zeroizing::new(MK));
    let frame = w.resign(&before, 20).expect("a manifest to sign again");
    assert!(matches!(&frame, Frame::Checkpoint { upto_seq, .. } if *upto_seq == before.next_seq));
    assert!(w.resign(&before, 20).is_none(), "one request in flight");
    assert_eq!(exchange(&mut w, &mut hub, vec![frame]), vec![Answer::Resigned { stream }]);
    assert_eq!(hub.pages.len(), pages, "no page sent again");
    let m = &hub.manifest[&stream];
    assert!(m.verify(&renewed.verifying_key().to_bytes()));
    assert_eq!(
        m.pages,
        before
            .pages
            .iter()
            .map(|p| droppen_base::text::unhex32(&p.hash).unwrap())
            .collect::<Vec<_>>()
    );
    let after = w.store.get(&stream).unwrap();
    assert_eq!(
        (after.next_seq, after.link, after.manifest_upto, after.pages.len(), after.updated_ms),
        (before.next_seq, before.link, before.manifest_upto, before.pages.len(), before.updated_ms),
        "nothing of the stream moved"
    );
    assert_eq!(hub.read(stream), vec![b"state: one two".to_vec()], "readable under the new key");
    // Records past the manifest: no re-signing (a checkpoint does it).
    let f = w.append(&after, &[step("three", "c3")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    assert!(w.resign(&w.store.get(&stream).unwrap(), 30).is_none());
}

#[test]
fn a_compaction_keeps_the_link_and_reuses_unchanged_pages() {
    let dir = tempfile::tempdir().unwrap();
    let stream = record::stream_id(&MK, "codex", "s3").unwrap();
    let mut hub = FakeHub::default();
    let mut w = writer(dir.path());
    let row = w.store.create(
        &stream,
        NewStream {
            kind: Kind::Session,
            source: "codex",
            id: "s3",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    let f = w.append(&row, &[step("a", "1"), step("b", "2")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    let row = w.store.get(&stream).unwrap();
    let link_before = row.link;
    let plan = Plan {
        fmt: record::FMT_FEED_V1,
        pages: vec![PageSpec::New {
            body: b"a b".to_vec(),
            from: 0,
            to: 2,
            fp: "f2".into(),
            last_ms: None,
            window: false,
        }],
        upto: row.next_seq,
        fresh_link: false,
        cursor: row.cursor.clone(),
        state_bytes: 3,
        rows: None,
    };
    let frames = w.checkpoint(&row, plan, 5).unwrap();
    exchange(&mut w, &mut hub, frames);
    let row = w.store.get(&stream).unwrap();
    assert_eq!((row.next_seq, row.link, row.tail_records), (2, link_before, 0));
    let f = w.append(&row, &[step("c", "3")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    let row = w.store.get(&stream).unwrap();
    // The next compaction reuses the first page and adds one.
    let plan = Plan {
        fmt: record::FMT_FEED_V1,
        pages: vec![
            PageSpec::Reuse(row.pages[0].clone()),
            PageSpec::New {
                body: b"c".to_vec(),
                from: 2,
                to: 3,
                fp: "f3".into(),
                last_ms: None,
                window: false,
            },
        ],
        upto: row.next_seq,
        fresh_link: false,
        cursor: row.cursor.clone(),
        state_bytes: 4,
        rows: None,
    };
    let frames = w.checkpoint(&row, plan, 6).unwrap();
    assert_eq!(
        frames.iter().filter(|f| matches!(f, Frame::Page { .. })).count(),
        1,
        "only the new page is uploaded"
    );
    exchange(&mut w, &mut hub, frames);
    assert_eq!(hub.read(stream), vec![b"a b".to_vec(), b"c".to_vec()]);
}

/// An append the hub refused (`quota`) stays written ahead through a
/// compaction — which leaves the stream's position and link as they
/// were, so the append still follows on — and goes after it as it was:
/// the records the manifest covers are not sent again. A rebase moves
/// the stream, and the append goes.
#[test]
fn an_append_held_back_outlives_a_compaction_and_goes_after_it_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let stream = record::stream_id(&MK, "claude", "held").unwrap();
    let mut hub = FakeHub::default();
    let mut w = writer(dir.path());
    let row = w.store.create(
        &stream,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "held",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    let f = w.append(&row, &[step("one", "c1"), step("two", "c2")]).unwrap().unwrap();
    exchange(&mut w, &mut hub, vec![f]);
    let row = w.store.get(&stream).unwrap();
    let Some(Frame::Append { ch, records: refused, .. }) = w.append(&row, &[step("three", "c3")]).unwrap() else {
        panic!("an append")
    };
    assert_eq!(w.on_refused(ch), Some((stream, true)));
    assert!(!w.busy(&stream));

    let row = w.store.get(&stream).unwrap();
    let plan = Plan {
        fmt: record::FMT_FEED_V1,
        pages: vec![PageSpec::body(b"one two".to_vec())],
        upto: row.next_seq,
        fresh_link: false,
        cursor: row.cursor.clone(),
        state_bytes: 7,
        rows: None,
    };
    let frames = w.checkpoint(&row, plan, 5).unwrap();
    assert_eq!(exchange(&mut w, &mut hub, frames), vec![Answer::Committed { stream, checkpoint: true }]);
    let row = w.store.get(&stream).unwrap();
    assert_eq!(
        (row.next_seq, row.manifest_upto, row.tail_records, row.cursor.as_str()),
        (2, Some(2), 0, "c2"),
        "the records the hub held are covered"
    );
    let pending = row.pending.as_ref().expect("still written ahead");
    assert_eq!((pending.expect_seq, &pending.records), (2, &refused), "the very bytes refused");

    let again = w.resend(&row).unwrap();
    assert!(matches!(&again, Frame::Append { expect_seq: 2, records, .. } if *records == refused));
    assert_eq!(
        exchange(&mut w, &mut hub, vec![again]),
        vec![Answer::Committed { stream, checkpoint: false }]
    );
    let row = w.store.get(&stream).unwrap();
    assert_eq!(
        (row.next_seq, row.cursor.as_str(), row.tail_records, row.pending.is_none()),
        (3, "c3", 1, true)
    );
    assert_eq!(
        hub.records[&stream].iter().map(|r| r.seq).collect::<Vec<_>>(),
        [0, 1, 2],
        "each record sent once"
    );
    assert_eq!(hub.read(stream), vec![b"one two".to_vec(), b"three".to_vec()]);

    // Held back again, then a rebase: the stream moved, the append goes.
    let Some(Frame::Append { ch, .. }) = w.append(&row, &[step("four", "c4")]).unwrap() else {
        panic!("an append")
    };
    w.on_refused(ch);
    let row = w.store.get(&stream).unwrap();
    let plan = Plan {
        fmt: record::FMT_FEED_V1,
        pages: vec![PageSpec::body(b"one two three four".to_vec())],
        upto: row.next_seq + 1,
        fresh_link: true,
        cursor: "c4".into(),
        state_bytes: 18,
        rows: None,
    };
    let frames = w.checkpoint(&row, plan, 6).unwrap();
    exchange(&mut w, &mut hub, frames);
    let row = w.store.get(&stream).unwrap();
    assert_eq!((row.next_seq, row.pending.is_none()), (4, true), "a rebase drops it");
    assert_eq!(hub.read(stream), vec![b"one two three four".to_vec()]);
}

#[test]
fn only_one_request_per_stream_is_in_flight_and_a_disconnect_forgets_them() {
    let dir = tempfile::tempdir().unwrap();
    let stream = record::stream_id(&MK, "claude", "s4").unwrap();
    let mut w = writer(dir.path());
    let row = w.store.create(
        &stream,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "s4",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    assert!(w.append(&row, &[step("x", "1")]).unwrap().is_some());
    let row = w.store.get(&stream).unwrap();
    assert!(w.append(&row, &[step("y", "2")]).unwrap().is_none(), "busy, and pending");
    assert!(w.resend(&row).is_none(), "already in flight");
    w.disconnected();
    assert!(w.resend(&row).is_some(), "after a reconnect, the pending append goes again");
    // Many large bodies: one APPEND takes what fits a frame.
    let dir2 = tempfile::tempdir().unwrap();
    let mut w2 = writer(dir2.path());
    let s2 = record::stream_id(&MK, "claude", "s5").unwrap();
    let row2 = w2.store.create(
        &s2,
        NewStream {
            kind: Kind::Session,
            source: "claude",
            id: "s5",
            epoch: 0,
            name_epoch: None,
        },
        1,
    );
    // 15 KB bodies pad to 16 KiB records: three fit a frame, four do not.
    let big: Vec<Step> = (0..5).map(|i| step(&"z".repeat(15_000), &i.to_string())).collect();
    let Some(Frame::Append { records, .. }) = w2.append(&row2, &big).unwrap() else {
        panic!()
    };
    assert_eq!(records.len(), 3);
    assert_eq!(
        w2.store.get(&s2).unwrap().pending.unwrap().cursor,
        "2",
        "the cursor of the last body sent"
    );
}

use super::*;
use crate::testing::rng;
use rand_core::RngCore;

#[test]
fn envelopes_round_trip_and_junk_is_refused() {
    for env in [
        Envelope::Data {
            seq: 1,
            ack: 0,
            frame: vec![2, 0, 0, 0, 1, b'x'],
        },
        Envelope::Data {
            seq: crate::codec::MAX_SAFE_U64,
            ack: 7,
            frame: vec![],
        },
        Envelope::Ack { ack: 9 },
        Envelope::Probe { nonce: 3 },
        Envelope::ProbeAck { nonce: 3 },
        Envelope::Down { reason: DownReason::Timeout },
    ] {
        assert_eq!(Envelope::decode(&env.encode()).unwrap(), env);
    }
    assert_eq!(
        Envelope::Data {
            seq: 1,
            ack: 0,
            frame: vec![9; 10]
        }
        .encode()
        .len(),
        ENVELOPE_HEADER + 10
    );
    assert!(Envelope::decode(&[]).is_err());
    assert!(Envelope::decode(&[9, 0]).is_err(), "unknown kind");
    let mut zero = Envelope::Data {
        seq: 1,
        ack: 0,
        frame: vec![],
    }
    .encode();
    zero[8] = 0;
    assert!(Envelope::decode(&zero).is_err(), "seq 0");
    let mut ack = Envelope::Ack { ack: 1 }.encode();
    ack.push(0);
    assert!(Envelope::decode(&ack).is_err(), "trailing byte");
    let mut big = Envelope::Ack { ack: 1 }.encode();
    big[1] = 0xff;
    assert!(Envelope::decode(&big).is_err(), "above 2^53 - 1");
    assert!(Envelope::decode(&[ENV_DOWN, 9]).is_err(), "unknown reason");
}

#[test]
fn dc_messages_round_trip() {
    for m in [DcMessage::Hello(vec![1, 2]), DcMessage::Reply(vec![]), DcMessage::Sealed(vec![7; 100])] {
        assert_eq!(DcMessage::decode(&m.encode()).unwrap(), m);
    }
    assert!(DcMessage::decode(&[]).is_err());
    assert!(DcMessage::decode(&[4, 1]).is_err());
    let mut huge = vec![DC_SEALED];
    huge.extend(vec![0; crate::frame::MAX_PAYLOAD_LEN + 1]);
    assert!(DcMessage::decode(&huge).is_err());
}

#[test]
fn signals_round_trip_and_bounds_hold() {
    let sdp = "v=0\r\na=fingerprint:sha-256 00:01\r\n".to_string();
    for s in [
        Signal::Offer {
            id: 1,
            fp: [3; 32],
            sdp: sdp.clone(),
        },
        Signal::Answer {
            id: 2,
            fp: [4; 32],
            nonce: [5; 32],
            sdp: sdp.clone(),
        },
        Signal::Candidate {
            id: 3,
            candidate: Some("candidate:1 1 udp 2122260223 2001:db8::1 50000 typ host".into()),
        },
        Signal::Candidate { id: 3, candidate: None },
        Signal::Bye {
            id: 4,
            reason: ByeReason::BadFingerprint,
            detail: "nope".into(),
        },
    ] {
        let bytes = s.encode().unwrap();
        assert_eq!(Signal::decode(&bytes).unwrap(), s);
        assert_eq!(Signal::decode(&bytes).unwrap().id(), s.id());
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(Signal::decode(&extra).is_err(), "trailing byte");
        assert!(Signal::decode(&bytes[..bytes.len() - 1]).is_err(), "truncated");
    }
    assert!(Signal::Offer {
        id: 1,
        fp: [0; 32],
        sdp: "x".repeat(MAX_SDP + 1)
    }
    .encode()
    .is_err());
    assert!(Signal::Candidate {
        id: 1,
        candidate: Some("c".repeat(MAX_CANDIDATE + 1))
    }
    .encode()
    .is_err());
    assert!(Signal::decode(&[9, 0, 0, 0, 1]).is_err(), "unknown kind");
    assert!(Signal::decode(&[SIG_BYE, 0, 0, 0, 1, 9, 0, 0]).is_err(), "unknown reason");
    // A length past the bound is refused before it is read.
    let mut long = vec![SIG_CANDIDATE, 0, 0, 0, 1];
    long.extend_from_slice(&((MAX_CANDIDATE + 1) as u16).to_be_bytes());
    long.extend(vec![b'c'; MAX_CANDIDATE + 1]);
    assert!(Signal::decode(&long).is_err());
}

fn sdp_with(fp_line: &str) -> String {
    format!(
        "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n{fp_line}\r\na=setup:actpass\r\n"
    )
}

#[test]
fn fingerprints_are_parsed_and_a_tampered_one_is_refused() {
    let fp: [u8; 32] = std::array::from_fn(|i| i as u8 * 7);
    let line = format!("a=fingerprint:sha-256 {}", fingerprint_hex(&fp));
    let sdp = sdp_with(&line);
    assert_eq!(sdp_fingerprint(&sdp).unwrap(), fp);
    check_fingerprint(&sdp, &fp).unwrap();
    // Lower-case hex, and the hash name in capitals, are the same thing.
    let lower = sdp_with(&format!("a=fingerprint:SHA-256 {}", fingerprint_hex(&fp).to_lowercase()));
    check_fingerprint(&lower, &fp).unwrap();

    // Someone swapped the certificate in the SDP: the stated one no longer matches.
    let mut other = fp;
    other[31] ^= 1;
    let tampered = sdp_with(&format!("a=fingerprint:sha-256 {}", fingerprint_hex(&other)));
    assert!(matches!(check_fingerprint(&tampered, &fp), Err(PathError::Fingerprint(_))));
    // …or stated a different one next to an honest SDP.
    assert!(matches!(check_fingerprint(&sdp, &other), Err(PathError::Fingerprint(_))));
    // Two different fingerprints, a weaker hash, none, or junk: refused.
    let two = sdp_with(&format!("{line}\r\na=fingerprint:sha-256 {}", fingerprint_hex(&other)));
    assert!(sdp_fingerprint(&two).is_err());
    let same_twice = sdp_with(&format!("{line}\r\n{line}"));
    assert_eq!(sdp_fingerprint(&same_twice).unwrap(), fp, "a session- and a media-level copy");
    assert!(sdp_fingerprint(&sdp_with("a=fingerprint:sha-1 00:11")).is_err());
    assert!(sdp_fingerprint(&sdp_with("a=setup:active")).is_err());
    assert!(sdp_fingerprint(&sdp_with("a=fingerprint:sha-256 00:11:zz")).is_err());
    assert!(parse_fingerprint_hex(&format!("{}:00", fingerprint_hex(&fp))).is_none(), "33 bytes");
    let signed = fingerprint_hex(&fp).replacen("00", "+0", 1);
    assert!(parse_fingerprint_hex(&signed).is_none(), "a sign is not a hex digit");
}

#[test]
fn the_direct_prologue_binds_every_part() {
    let base = DirectBinding {
        binding: Binding {
            account: "acct".into(),
            device: "dev".into(),
            machine: "m".into(),
        },
        relay_hash: [1; 32],
        nonce: [2; 32],
        device_fp: [3; 32],
        agent_fp: [4; 32],
    };
    let p = base.prologue().unwrap();
    assert!(p.starts_with(DIRECT_PROLOGUE_LABEL));
    assert_ne!(p, base.binding.prologue().unwrap(), "never the hub channel's prologue");
    let variants = [
        DirectBinding {
            relay_hash: [9; 32],
            ..base.clone()
        },
        DirectBinding {
            nonce: [9; 32],
            ..base.clone()
        },
        DirectBinding {
            device_fp: [9; 32],
            ..base.clone()
        },
        DirectBinding {
            agent_fp: [9; 32],
            ..base.clone()
        },
        // Swapping the two fingerprints is a different binding too.
        DirectBinding {
            device_fp: [4; 32],
            agent_fp: [3; 32],
            ..base.clone()
        },
    ];
    for v in variants {
        assert_ne!(v.prologue().unwrap(), p, "{v:?}");
    }
    let bad = DirectBinding {
        binding: Binding {
            device: String::new(),
            ..base.binding.clone()
        },
        ..base
    };
    assert!(bad.prologue().is_err());
}

#[test]
fn the_feature_token_is_matched_whole() {
    assert!(client_wants_paths(b"web/1 paths/1"));
    assert!(client_wants_paths(b"paths/1"));
    assert!(!client_wants_paths(b"web/1"));
    assert!(!client_wants_paths(b"web/1 paths/10"));
    assert!(!client_wants_paths(&[0xff, 0xfe]));
}

#[test]
fn lanes_deliver_in_order_and_drop_duplicates() {
    let mut tx = Lanes::new();
    let mut rx = Lanes::new();
    let frames: Vec<Envelope> = (0..5u8).map(|i| tx.stamp(vec![i], true)).collect();
    // 1 arrives, then 3 and 4 (held), then 2 releases the rest; then 0..4 again.
    let get = |e: &Envelope| match e {
        Envelope::Data { seq, frame, .. } => (*seq, frame.clone()),
        _ => unreachable!(),
    };
    let mut out = Vec::new();
    for i in [0, 2, 3, 1, 4, 0, 1, 2, 3, 4] {
        let (seq, frame) = get(&frames[i]);
        out.extend(rx.receive(seq, frame, true, 0).unwrap());
    }
    assert_eq!(out, (0..5u8).map(|i| vec![i]).collect::<Vec<_>>());
    let stats = rx.stats();
    assert_eq!((stats.delivered, stats.duplicates, stats.held), (5, 5, 2));
    assert_eq!(rx.owed(), 10);
    assert_eq!(rx.ack_due_ms(), Some(ACK_DELAY_MS), "ten owed: due after the delay");
    assert_eq!(rx.take_ack(), 5);
    assert_eq!(rx.owed(), 0);
    // Acks free what they cover; an old ack is moot; an ack for the future is an error.
    assert_eq!(tx.unacked_bytes(), 5);
    tx.on_ack(3).unwrap();
    assert_eq!(tx.unacked_bytes(), 2);
    tx.on_ack(1).unwrap();
    assert_eq!(tx.unacked_bytes(), 2);
    assert!(tx.on_ack(6).is_err());
    let again = tx.take_unacked();
    assert_eq!(again.iter().map(|e| get(e).0).collect::<Vec<_>>(), [4, 5]);
    assert_eq!(tx.unacked_bytes(), 0);
    assert_eq!(tx.stats().resent, 2);
    // Bounds: seq 0, far ahead, and too much held.
    let mut r = Lanes::new();
    assert!(r.receive(0, vec![], false, 0).is_err());
    assert!(r.receive(2 + MAX_AHEAD, vec![], false, 0).is_err());
    let mut r = Lanes::new();
    assert_eq!(r.receive(3, vec![0; MAX_HELD_BYTES], false, 0).unwrap(), Vec::<Vec<u8>>::new());
    assert_eq!(r.receive(4, vec![0], false, 0), Err(PathError::Overflow));
}

#[test]
fn acks_fall_due_after_a_delay_or_a_count() {
    let mut rx = Lanes::new();
    assert_eq!(rx.ack_due_ms(), None);
    rx.receive(1, vec![], true, 100).unwrap();
    assert_eq!(rx.ack_due_ms(), Some(100 + ACK_DELAY_MS));
    for seq in 2..=u64::from(ACK_EVERY) {
        rx.receive(seq, vec![], true, 105).unwrap();
    }
    assert_eq!(rx.ack_due_ms(), Some(100), "at once once enough are owed");
    // Frames over the hub owe nothing.
    let mut hub = Lanes::new();
    hub.receive(1, vec![], false, 0).unwrap();
    assert_eq!(hub.ack_due_ms(), None);
}

#[test]
fn the_deadlines_keep_their_floors_unloaded_stretch_with_the_bytes_ahead_and_stop_at_the_cap() {
    let none = DirectLoad {
        rtt_ms: Some(50.0),
        ..DirectLoad::default()
    };
    let d = direct_deadline(DirectTimer::Silence, &none);
    assert_eq!(
        d,
        DirectDeadline {
            limit_ms: DIRECT_TIMEOUT_MS as f64,
            floor_ms: DIRECT_TIMEOUT_MS as f64,
            load_ms: 0.0,
            ahead_bytes: 0,
            bytes_per_ms: ASSUMED_BYTES_PER_MS,
        }
    );
    assert_eq!(direct_deadline(DirectTimer::Progress, &none).limit_ms, UNACKED_TIMEOUT_MS as f64);
    // Ten round trips, when longer, for no progress only (as before).
    let slow = DirectLoad { rtt_ms: Some(485.0), ..none };
    assert_eq!(direct_deadline(DirectTimer::Progress, &slow).floor_ms, 4_850.0);
    assert_eq!(direct_deadline(DirectTimer::Silence, &slow).floor_ms, DIRECT_TIMEOUT_MS as f64);
    // 300 KB unacknowledged at 1 Mbit/s: twice the 2.4 s they take; 600 KB: the cap.
    let full = |bytes| DirectLoad {
        unacked_bytes: bytes,
        bytes_per_ms: Some(125.0),
        ..none
    };
    let d = direct_deadline(DirectTimer::Progress, &full(300_000));
    assert_eq!(
        (d.ahead_bytes, d.load_ms, d.limit_ms),
        (300_000, 4_800.0, (UNACKED_TIMEOUT_MS + 4_800) as f64)
    );
    assert_eq!(
        direct_deadline(DirectTimer::Progress, &full(600_000)).limit_ms,
        DIRECT_TIMEOUT_MAX_MS as f64
    );
    // What is unacknowledged does not hold the peer's answers back.
    assert_eq!(direct_deadline(DirectTimer::Silence, &full(600_000)).limit_ms, DIRECT_TIMEOUT_MS as f64);
    // The peer's bulk over the direct path: one message ahead, and the
    // no-progress floor is the silence one while it comes.
    let bulk = DirectLoad {
        direct_bulk_received: true,
        bytes_per_ms: Some(125.0),
        ..none
    };
    let d = direct_deadline(DirectTimer::Silence, &bulk);
    assert_eq!(
        (d.ahead_bytes, d.load_ms),
        (crate::frame::MAX_PAYLOAD_LEN, 2.0 * crate::frame::MAX_PAYLOAD_LEN as f64 / 125.0)
    );
    assert_eq!(direct_deadline(DirectTimer::Progress, &bulk).floor_ms, DIRECT_TIMEOUT_MS as f64);
    // Bulk over the hub path: a whole hub window ahead — but this side's
    // own does not hold the peer's probes back.
    let window = crate::flow::INITIAL_CREDIT as usize;
    let relay_in = DirectLoad {
        relay_bulk_received: true,
        ..none
    };
    let relay_out = DirectLoad {
        relay_bulk_sent: true,
        ..none
    };
    assert_eq!(direct_deadline(DirectTimer::Silence, &relay_in).ahead_bytes, window);
    assert_eq!(direct_deadline(DirectTimer::Progress, &relay_out).ahead_bytes, window);
    assert_eq!(direct_deadline(DirectTimer::Silence, &relay_out).ahead_bytes, 0);
    // Never past the cap, whatever the round trip; a rate of nothing is the assumed one.
    let far = DirectLoad {
        rtt_ms: Some(5_000.0),
        ..none
    };
    assert_eq!(direct_deadline(DirectTimer::Progress, &far).limit_ms, DIRECT_TIMEOUT_MAX_MS as f64);
    let zero = DirectLoad {
        bytes_per_ms: Some(0.0),
        ..full(1_000)
    };
    assert_eq!(direct_deadline(DirectTimer::Progress, &zero).bytes_per_ms, ASSUMED_BYTES_PER_MS);
    assert_eq!(
        (DirectTimer::Silence.name(), DirectTimer::Progress.name()),
        ("DIRECT_TIMEOUT_MS", "UNACKED_TIMEOUT_MS")
    );
}

#[test]
fn the_rate_falls_half_the_way_rises_a_quarter_and_fades_to_the_assumed_one() {
    assert_eq!(next_rate(None, 100.0), 100.0);
    assert_eq!(next_rate(Some(100.0), 40.0), 70.0);
    assert_eq!(next_rate(Some(40.0), 120.0), 60.0);
    assert_eq!(next_rate(Some(60.0), 60.0), 60.0);
    assert_eq!(decayed_rate(1_064.0, 0.0), 1_064.0);
    assert_eq!(decayed_rate(1_064.0, RATE_DECAY_MS as f64), 564.0, "halfway at RATE_DECAY_MS");
    assert_eq!(decayed_rate(4.0, RATE_DECAY_MS as f64), 34.0, "a slow one rises towards it too");
    assert_eq!(decayed_rate(1_064.0, -5.0), 1_064.0);
}

#[test]
fn the_deadline_rate_takes_only_backlogged_samples_over_two_round_trips_and_starts_afresh() {
    let mut r = DeadlineRate::default();
    // One 20 KiB upload, acknowledged a round trip later with nothing behind it: no sample.
    r.acked(20 * 1024, 0.0, 0, 220.0, Some(220.0));
    assert_eq!(r.value(220.0), None);
    // A backlog: 64 KiB freed a second, 500 KB still waiting, over 50 ms round trips.
    for k in 1..=3u32 {
        r.acked(65_536, 1_000.0, 500_000, 1_000.0 + 1_000.0 * f64::from(k), Some(50.0));
    }
    let rate = r.value(4_000.0).unwrap();
    assert!((60.0..70.0).contains(&rate), "about 65.5 B/ms: {rate}");
    // Bulk back to back over the direct path, too quick for two round trips: no sample yet.
    r.heard(Via::Direct, 65_536, 5_000.0, Some(500.0));
    r.heard(Via::Direct, 65_536, 5_100.0, Some(500.0));
    assert_eq!(r.value(5_100.0), Some(decayed_rate(rate, 5_100.0 - 4_000.0)));
    // Fades with the time to the latest arrival; a new path starts afresh.
    assert!(r.value(64_000.0).unwrap() < rate);
    r.reset();
    assert_eq!(r.value(64_000.0), None);
}

/// Two paths, a sender that switches between them, a direct path that
/// loses whatever is in flight when it dies, a hub path that is slower but
/// loses nothing: every frame comes out exactly once, in order. Many runs,
/// each with its own interleaving.
#[test]
fn sequencing_survives_switches_and_a_dying_direct_path() {
    for seed in 0..200u64 {
        let mut r = rng(seed);
        let mut tx = Lanes::new();
        let mut rx = Lanes::new();
        let mut relay: VecDeque<Envelope> = VecDeque::new();
        let mut direct: VecDeque<Envelope> = VecDeque::new();
        let mut on_direct = false;
        let mut delivered: Vec<u32> = Vec::new();
        let total = 300u32;
        let mut sent = 0u32;
        let mut steps = 0;
        while (sent < total || !relay.is_empty() || !direct.is_empty() || tx.unacked_bytes() > 0) && steps < 100_000 {
            steps += 1;
            match r.next_u32() % 10 {
                // Send the next frame on the current path.
                0..=2 if sent < total => {
                    let env = tx.stamp(sent.to_be_bytes().to_vec(), on_direct);
                    if on_direct {
                        direct.push_back(env);
                    } else {
                        relay.push_back(env);
                    }
                    sent += 1;
                }
                // The direct path comes up.
                3 if !on_direct && r.next_u32().is_multiple_of(4) => on_direct = true,
                // The direct path dies: what is in flight on it is lost,
                // the sender resends what was not acknowledged over the hub.
                4 if on_direct && r.next_u32().is_multiple_of(6) => {
                    let lost = r.next_u32() as usize % (direct.len() + 1);
                    direct.truncate(direct.len() - lost);
                    on_direct = false;
                    relay.extend(tx.take_unacked());
                    // What was not lost on the direct path still arrives
                    // (it was already on the wire); the hub copies are dups.
                }
                // Deliver one from the fast path (often) or the slow one.
                5..=7 => {
                    if let Some(Envelope::Data { seq, frame, .. }) = direct.pop_front() {
                        for f in rx.receive(seq, frame, true, 0).unwrap() {
                            delivered.push(u32::from_be_bytes(f.try_into().unwrap()));
                        }
                    }
                }
                8 => {
                    if let Some(Envelope::Data { seq, frame, .. }) = relay.pop_front() {
                        for f in rx.receive(seq, frame, false, 0).unwrap() {
                            delivered.push(u32::from_be_bytes(f.try_into().unwrap()));
                        }
                    }
                }
                // The receiver acknowledges (over whichever path).
                _ => {
                    if rx.owed() > 0 {
                        let ack = rx.take_ack();
                        tx.on_ack(ack).unwrap();
                    } else if sent == total && relay.is_empty() && direct.is_empty() {
                        // Nothing in flight and nothing owed: whatever is
                        // still unacked was delivered; the final ack.
                        let ack = rx.take_ack();
                        tx.on_ack(ack).unwrap();
                    }
                }
            }
        }
        assert_eq!(delivered, (0..total).collect::<Vec<_>>(), "seed {seed}");
    }
}

use super::*;
use crate::chain::tests::{fixture, h, sample_chain};
use crate::chain::{Action, Signer};

/// An agent's side with a live clock and the given attestations.
struct Agent {
    clock: ChainClock,
    guard: ReplayGuard,
    attestations: Vec<Attestation>,
}

impl Agent {
    fn new(attestations: Vec<Attestation>, per_device: usize) -> Self {
        Self {
            // Enrolled after the sample chain's five entries: its removal
            // (seq 4) is history, not one dev-0 made just now.
            clock: ChainClock::live(0, 5),
            guard: ReplayGuard::new(60_000, 60_000, per_device, 0),
            attestations,
        }
    }

    fn side<'a>(&'a mut self, chain: &'a mut ChainState, key: &'a DhKeypair) -> AgentSide<'a> {
        AgentSide {
            chain,
            clock: &mut self.clock,
            guard: &mut self.guard,
            key,
            machine: "m-1",
            policy: RekeyPolicy::default(),
            server_info: b"v0.3",
            attestations: &self.attestations,
            freshness_max_age_ms: FRESHNESS_MAX_AGE_MS,
        }
    }
}

/// dev-0 is the sample chain's only active full device, so its own
/// attestation is what makes a view fresh.
fn vouch(chain: &ChainState, f: &crate::chain::tests::Fixture, time_ms: u64) -> Vec<Attestation> {
    vec![Attestation::create(chain, "dev-0", &f.devices[0].0, time_ms)]
}

#[test]
fn hello_and_reply_bodies_round_trip_and_refuse_junk() {
    let f = fixture();
    let chain = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let body = HelloBody::for_chain(&chain, b"web/1");
    assert_eq!(HelloBody::decode(&body.encode().unwrap()).unwrap(), body);
    let mut junk = body.encode().unwrap();
    junk.push(0);
    assert!(HelloBody::decode(&junk).is_err());
    assert!(
        HelloBody::decode(br#"{"rpc":"POST /api/terminals/1/input"}"#).is_err(),
        "a hello is not a request"
    );
    for status in [ReplyStatus::NeedEntries, ReplyStatus::Stale] {
        let reply = ReplyBody {
            status,
            chain_seq: 3,
            chain_head: [1; 32],
            need_from: 4,
            server: vec![],
            entries: vec![],
        };
        assert_eq!(ReplyBody::decode(&reply.encode().unwrap()).unwrap(), reply);
    }
}

/// §3.4 rule 10 (大小上限): [`MAX_HELLO_ENTRIES`] renewal pauses of the
/// most bytes the chain takes fill a hello and a reply beside the most
/// info, within what a handshake message carries; one fills a `CHAIN`
/// frame; an entry past a u16 length is refused, never cut.
#[test]
fn the_largest_renewal_pauses_fit_every_transport() {
    use crate::chain::{Draft, PausePhase, MAX_PAUSE_ENTRY_LEN, VERSION_3};
    use crate::frame::Frame;
    let f = fixture();
    let entry = |ids: &[String]| {
        Draft {
            version: VERSION_3,
            account: "acct-1".into(),
            seq: 9,
            prev: [0; 32],
            created_ms: 1,
            signer: Signer::Device("dev-0".into()),
            action: Action::RenewalPause {
                op: [1; 16],
                phase: PausePhase::Start,
                removals: vec![("m-1".into(), ids.to_vec())],
            },
        }
        .sign(&f.devices[0].0)
    };
    let mut ids: Vec<String> = Vec::new();
    while entry(&ids).encode().len() + 2 * 66 <= MAX_PAUSE_ENTRY_LEN {
        ids.push(format!("{:064}", ids.len()));
    }
    let rest = MAX_PAUSE_ENTRY_LEN - entry(&ids).encode().len() - 4;
    ids.push("a".repeat(rest / 2));
    ids.push("b".repeat(rest - rest / 2));
    let largest = entry(&ids);
    assert_eq!(largest.encode().len(), MAX_PAUSE_ENTRY_LEN);

    let hello = HelloBody {
        chain_seq: 9,
        chain_head: [2; 32],
        entries: vec![largest.clone(); MAX_HELLO_ENTRIES],
        client: vec![7; MAX_INFO],
    };
    let bytes = hello.encode().unwrap();
    assert!(bytes.len() <= crate::noise::MAX_HELLO_PAYLOAD, "{} bytes", bytes.len());
    assert_eq!(HelloBody::decode(&bytes).unwrap(), hello);
    let reply = ReplyBody {
        status: ReplyStatus::Accepted,
        chain_seq: 9,
        chain_head: [2; 32],
        need_from: 0,
        server: vec![7; MAX_INFO],
        entries: vec![largest.clone(); MAX_HELLO_ENTRIES],
    };
    let bytes = reply.encode().unwrap();
    assert!(bytes.len() <= crate::noise::MAX_HELLO_PAYLOAD, "{} bytes", bytes.len());
    assert_eq!(ReplyBody::decode(&bytes).unwrap(), reply);
    let frame = Frame::Chain {
        ch: 0,
        entries: vec![largest.encode()],
    };
    assert_eq!(Frame::decode(&frame.encode().unwrap()).unwrap(), frame);

    // Past a u16 length: refused, never cut.
    let mut huge = largest.clone();
    let Action::RenewalPause { removals, .. } = &mut huge.draft.action else {
        unreachable!()
    };
    removals[0].1 = (0..1100).map(|i| format!("{i:064}")).collect();
    assert!(huge.encode().len() > usize::from(u16::MAX));
    let hello = HelloBody {
        entries: vec![huge.clone()],
        ..hello
    };
    assert!(hello.encode().is_err());
    assert!(ReplyBody {
        entries: vec![huge.clone()],
        ..reply
    }
    .encode()
    .is_err());
    assert!(Frame::Chain {
        ch: 0,
        entries: vec![huge.encode()]
    }
    .encode()
    .is_err());
    // No count is clamped: one past u16::MAX does not encode at all.
    let mut wide = largest.draft.clone();
    let Action::RenewalPause { removals, .. } = &mut wide.action else {
        unreachable!()
    };
    *removals = vec![("m-1".into(), vec!["d".into()]); 0x10000];
    assert!(
        std::panic::catch_unwind(|| wide.encode()).is_err(),
        "a count past u16::MAX is refused, never cut"
    );
}

#[test]
fn a_device_and_an_agent_with_the_same_view_open_a_channel() {
    let f = fixture();
    let entries = sample_chain(&f);
    let device_view = ChainState::verify(&entries, None, &mut h()).unwrap();
    let mut agent_view = device_view.clone();
    let mut agent = Agent::new(vouch(&device_view, &f, 900), 8);
    let (initiator, hello) = start(&device_view, &f.devices[0].1, "dev-0", "m-1", 1_000, b"web").unwrap();
    let Accepted::Open { reply, mut transport, .. } = accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000).unwrap() else {
        panic!("accepted")
    };
    let (mut device, body) = finish(
        initiator,
        &mut device_view.clone(),
        &mut ChainClock::live(0, 5),
        &reply,
        RekeyPolicy::default(),
        1_000,
    )
    .unwrap();
    assert_eq!(body.server, b"v0.3");
    assert_eq!(transport.open(&device.seal(1_001, b"now a request").unwrap()).unwrap(), b"now a request");
    // The same first message again is a replay.
    assert!(matches!(
        accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_500),
        Err(HandshakeError::Channel(ChannelError::Replay))
    ));
}

#[test]
fn an_agent_refuses_to_verify_with_a_history_clock() {
    let f = fixture();
    let device_view = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let mut agent_view = device_view.clone();
    let mut agent = Agent::new(vouch(&device_view, &f, 900), 8);
    agent.clock = ChainClock::history();
    let (_, hello) = start(&device_view, &f.devices[0].1, "dev-0", "m-1", 1_000, b"").unwrap();
    assert_eq!(
        accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000).err(),
        Some(HandshakeError::HistoryClock)
    );
}

#[test]
fn every_channel_needs_a_recent_attestation_of_the_agents_head() {
    let f = fixture();
    let device_view = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    for (attestations, now) in [(vec![], 1_000), (vouch(&device_view, &f, 1_000), 1_000 + FRESHNESS_MAX_AGE_MS + 1)] {
        let mut agent_view = device_view.clone();
        let mut agent = Agent::new(attestations, 8);
        let (initiator, hello) = start(&device_view, &f.devices[0].1, "dev-0", "m-1", now, b"").unwrap();
        let Accepted::Stale { reply, applied, .. } = accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, now).unwrap() else {
            panic!("a view nobody vouched for is stale")
        };
        assert_eq!(applied, 0);
        assert!(agent.guard.snapshot().is_empty(), "a refused hello does not spend the guard");
        assert_eq!(
            finish(
                initiator,
                &mut device_view.clone(),
                &mut ChainClock::live(0, 5),
                &reply,
                RekeyPolicy::default(),
                now
            )
            .err(),
            Some(HandshakeError::Refused {
                status: ReplyStatus::Stale,
                need_from: 0
            })
        );
    }
}

#[test]
fn a_lagging_agent_catches_up_from_the_device_or_asks_for_more() {
    let f = fixture();
    let entries = sample_chain(&f);
    let device_view = ChainState::verify(&entries, None, &mut h()).unwrap();
    // Two entries behind: the hello's suffix covers them.
    let mut agent_view = ChainState::verify(&entries[..3], None, &mut h()).unwrap();
    let mut agent = Agent::new(vouch(&device_view, &f, 900), 8);
    let (_, hello) = start(&device_view, &f.devices[0].1, "dev-0", "m-1", 1_000, b"").unwrap();
    let Accepted::Open { applied, .. } = accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000).unwrap() else {
        panic!("caught up")
    };
    assert_eq!(applied, 2);
    assert_eq!(agent_view.checkpoint(), device_view.checkpoint());
    assert_eq!(
        agent.clock.first_seen().keys().copied().collect::<Vec<_>>(),
        vec![3, 4],
        "the chain recorded when the agent first saw each entry"
    );

    // Further behind than a hello reaches: grow the device's chain past the suffix.
    let mut long = device_view.clone();
    for i in 0..MAX_HELLO_ENTRIES {
        let id = format!("m-x{i}");
        let m = crate::chain::MachineInfo {
            id: id.clone(),
            sign_key: f.machine.0.verifying_key().to_bytes(),
            dh_key: f.machine.1.public(),
        };
        long.apply(
            &long.draft(Signer::Device("dev-0".into()), Action::AddMachine(m), 0).sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    }
    let mut agent_view = ChainState::verify(&entries[..2], None, &mut h()).unwrap();
    let mut agent = Agent::new(vouch(&long, &f, 1_900), 8);
    let (initiator, hello) = start(&long, &f.devices[0].1, "dev-0", "m-1", 2_000, b"").unwrap();
    let Accepted::NeedEntries { reply, from, applied } = accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 2_000).unwrap() else {
        panic!("needs entries")
    };
    assert_eq!((from, applied), (2, 0));
    assert_eq!(
        finish(
            initiator,
            &mut long.clone(),
            &mut ChainClock::live(0, 5),
            &reply,
            RekeyPolicy::default(),
            2_000
        )
        .err(),
        Some(HandshakeError::Refused {
            status: ReplyStatus::NeedEntries,
            need_from: 2
        })
    );
}

#[test]
fn need_entries_reports_what_the_hello_already_taught_the_agent() {
    // The hello covers the agent's gap but the device attests to a head
    // beyond even that (an attestation relayed from the hub): the agent
    // keeps what it learnt and still asks for more.
    let f = fixture();
    let entries = sample_chain(&f);
    let device_view = ChainState::verify(&entries, None, &mut h()).unwrap();
    let mut ahead = device_view.clone();
    ahead
        .apply(
            &ahead
                .draft(Signer::Device("dev-0".into()), Action::RemoveMachine("m-1".into()), 9)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    let mut agent_view = ChainState::verify(&entries[..3], None, &mut h()).unwrap();
    let mut agent = Agent::new(vouch(&ahead, &f, 900), 8);
    let (_, hello) = start(&device_view, &f.devices[0].1, "dev-0", "m-1", 1_000, b"").unwrap();
    let Accepted::NeedEntries { from, applied, .. } = accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000).unwrap() else {
        panic!("behind the attestation")
    };
    assert_eq!((from, applied), (5, 2));
    assert_eq!(agent_view.seq(), 4, "the two entries from the hello stay applied");
}

/// M2 re-review N3: the hub can send a hello under any device id with any
/// chain view; a conflict it fakes is a refusal, not an alarm to every
/// device. Only a hello under a current device's own key raises one.
#[test]
fn only_a_device_the_chain_names_can_raise_a_fork_alarm() {
    let f = fixture();
    let entries = sample_chain(&f);
    let mut agent_view = ChainState::verify(&entries, None, &mut h()).unwrap();
    // A view that disagrees at seq 4, under a key no device has.
    let mut forged = ChainState::verify(&entries[..4], None, &mut h()).unwrap();
    forged
        .apply(
            &forged
                .draft(
                    Signer::Device("dev-0".into()),
                    Action::AddDevice(crate::chain::tests::device_info(&f, 3, true)),
                    9,
                )
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    let stranger = DhKeypair::from_secret(crate::testing::bytes32(77));
    let mut agent = Agent::new(vec![], 8);
    for id in ["dev-0", "dev-9"] {
        let (_, hello) = start(&forged, &stranger, id, "m-1", 1_000, b"").unwrap();
        let err = accept(agent.side(&mut agent_view, &f.machine.1), id, &hello, 1_000).err().unwrap();
        assert_eq!(err, HandshakeError::Unauthorized, "{id}");
        assert!(!err.is_alarm());
    }
    // From dev-0's own key, the same conflict is the alarm it is.
    let (_, hello) = start(&forged, &f.devices[0].1, "dev-0", "m-1", 1_000, b"").unwrap();
    assert!(accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000)
        .err()
        .unwrap()
        .is_alarm());
}

#[test]
fn a_fork_between_the_views_is_an_alarm_on_both_sides() {
    let f = fixture();
    let entries = sample_chain(&f);
    let device_view = ChainState::verify(&entries, None, &mut h()).unwrap();
    let mut forked = ChainState::verify(&entries[..4], None, &mut h()).unwrap();
    forked
        .apply(
            &forked
                .draft(Signer::Device("dev-0".into()), Action::RemoveMachine("m-1".into()), 9)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    // The agent's view diverges from the device's at seq 4.
    let mut agent = Agent::new(vec![], 8);
    let (_, hello) = start(&device_view, &f.devices[0].1, "dev-0", "m-1", 1_000, b"").unwrap();
    let err = accept(agent.side(&mut forked, &f.machine.1), "dev-0", &hello, 1_000).err().unwrap();
    assert!(err.is_alarm(), "{err:?}");
}

#[test]
fn an_unauthorised_device_gets_no_reply_and_no_replay_slot() {
    let f = fixture();
    let entries = sample_chain(&f);
    let view = ChainState::verify(&entries, None, &mut h()).unwrap();
    let mut agent = Agent::new(vouch(&view, &f, 900), 1);
    // dev-1 was removed at seq 4; it still has its key and an old view.
    let stale = ChainState::verify(&entries[..4], None, &mut h()).unwrap();
    let (_, hello) = start(&stale, &f.devices[1].1, "dev-1", "m-1", 1_000, b"").unwrap();
    let mut agent_view = view.clone();
    assert_eq!(
        accept(agent.side(&mut agent_view, &f.machine.1), "dev-1", &hello, 1_000).err(),
        Some(HandshakeError::Unauthorized)
    );
    assert!(agent.guard.snapshot().is_empty(), "the guard was never touched");
}

/// A hello under `key` for `device` that claims the view `(seq, head)` and
/// carries no entries.
fn hello_claiming(chain: &ChainState, key: &DhKeypair, device: &str, seq: u64, head: [u8; 32]) -> Vec<u8> {
    let binding = Binding {
        account: chain.account().into(),
        device: device.into(),
        machine: "m-1".into(),
    };
    let mut initiator = Initiator::new(key, &chain.machine("m-1").unwrap().info.dh_key, &binding).unwrap();
    let body = HelloBody {
        chain_seq: seq,
        chain_head: head,
        entries: vec![],
        client: vec![],
    };
    initiator.write_hello(1_000, &body.encode().unwrap()).unwrap()
}

/// A removed device keeps its key, and a pending one holds its own; the
/// chain admits neither, so a view of theirs that conflicts with the
/// agent's — a claimed head or a conflicting entry — gets the refusal any
/// unauthorised hello gets, never a fork alarm. The same conflict from a
/// current device still is one.
#[test]
fn a_removed_or_pending_devices_conflicting_view_is_a_refusal_not_a_fork_alarm() {
    let f = fixture();
    let entries = sample_chain(&f);
    // dev-1 was removed at seq 4; dev-r joins with the recovery key at
    // seq 5 and stays pending.
    let mut agent_view = ChainState::verify(&entries, None, &mut h()).unwrap();
    let join = |chain: &ChainState| {
        chain
            .draft(Signer::Recovery, Action::RecoveryJoin(crate::chain::tests::recovered_device(&f)), 6_000)
            .sign(&f.recovery.signing)
    };
    agent_view.apply(&join(&agent_view), &mut h()).unwrap();
    assert!(matches!(
        agent_view.device_record("dev-r").map(|d| d.status),
        Some(crate::chain::DeviceStatus::Pending { .. })
    ));
    // A view whose seq 4 differs from the agent's, signed as any entry is,
    // and that view with dev-r's join on top.
    let mut forked = ChainState::verify(&entries[..4], None, &mut h()).unwrap();
    forked
        .apply(
            &forked
                .draft(Signer::Device("dev-0".into()), Action::RemoveDevice("dev-2".into()), 9)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    let mut forked_pending = forked.clone();
    forked_pending.apply(&join(&forked), &mut h()).unwrap();

    let mut agent = Agent::new(vec![], 8);
    let removed = (&f.devices[1].1, "dev-1", &forked);
    let pending = (&f.devices[3].1, "dev-r", &forked_pending);
    for (key, id, view) in [removed, pending] {
        // A conflicting entry in the hello.
        let (_, hello) = start(view, key, id, "m-1", 1_000, b"").unwrap();
        // Only a claimed head at a seq the agent has.
        let claimed = hello_claiming(&agent_view, key, id, 2, [0xaa; 32]);
        for (what, hello) in [("entry", hello), ("head", claimed)] {
            let err = accept(agent.side(&mut agent_view, &f.machine.1), id, &hello, 1_000).err().unwrap();
            assert_eq!(err, HandshakeError::Unauthorized, "{id}: {what}");
            assert!(!err.is_alarm(), "{id}: {what}");
        }
    }
    assert_eq!(agent_view.seq(), 5, "nothing was merged");
    assert!(agent.guard.snapshot().is_empty(), "the guard was never touched");

    // From current dev-0 under its own key, both conflicts are the alarm they are.
    let (_, hello) = start(&forked, &f.devices[0].1, "dev-0", "m-1", 1_000, b"").unwrap();
    let claimed = hello_claiming(&agent_view, &f.devices[0].1, "dev-0", 2, [0xaa; 32]);
    for hello in [hello, claimed] {
        assert!(accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000)
            .err()
            .unwrap()
            .is_alarm());
    }
}

/// The hub channel's transports for dev-0 and a direct binding grown from it.
fn relay_and_binding(f: &crate::chain::tests::Fixture, view: &ChainState, agent: &mut Agent) -> (Transport, Transport, DirectBinding) {
    let mut agent_view = view.clone();
    let (initiator, hello) = start(view, &f.devices[0].1, "dev-0", "m-1", 1_000, b"web/1 paths/1").unwrap();
    let Accepted::Open { reply, transport, hello, .. } = accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 1_000).unwrap() else {
        panic!("accepted")
    };
    assert!(crate::path::client_wants_paths(&hello.client));
    let (device, _) = finish(
        initiator,
        &mut view.clone(),
        &mut ChainClock::live(0, 5),
        &reply,
        RekeyPolicy::default(),
        1_000,
    )
    .unwrap();
    let bind = DirectBinding {
        binding: Binding {
            account: view.account().into(),
            device: "dev-0".into(),
            machine: "m-1".into(),
        },
        relay_hash: device.handshake_hash(),
        nonce: [7; 32],
        device_fp: [8; 32],
        agent_fp: [9; 32],
    };
    (device, *transport, bind)
}

#[test]
fn a_direct_path_is_admitted_like_a_hub_channel_and_has_its_own_keys() {
    let f = fixture();
    let view = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let mut agent = Agent::new(vouch(&view, &f, 900), 8);
    let (mut relay_device, mut relay_agent, bind) = relay_and_binding(&f, &view, &mut agent);
    assert_eq!(relay_device.handshake_hash(), relay_agent.handshake_hash());
    let (initiator, hello) = start_direct(&view, &f.devices[0].1, &bind, 2_000, b"web/1 paths/1").unwrap();
    let mut agent_view = view.clone();
    let Accepted::Open { reply, mut transport, .. } =
        accept_direct(agent.side(&mut agent_view, &f.machine.1), "dev-0", &bind, &hello, 2_000).unwrap()
    else {
        panic!("the direct handshake is admitted")
    };
    let (mut direct, _) = finish(
        initiator,
        &mut view.clone(),
        &mut ChainClock::live(0, 5),
        &reply,
        RekeyPolicy::default(),
        2_000,
    )
    .unwrap();
    assert_ne!(direct.handshake_hash(), relay_device.handshake_hash());
    assert_eq!(
        transport.open(&direct.seal(2_001, b"over the direct path").unwrap()).unwrap(),
        b"over the direct path"
    );
    // No key is shared between the paths: a message sealed for one does not open on the other.
    let sealed = relay_device.seal(2_002, b"hub").unwrap();
    assert!(transport.open(&sealed).is_err());
    assert_eq!(relay_agent.open(&sealed).unwrap(), b"hub", "the hub channel still opens its own");
    // The same direct hello again is a replay.
    assert!(matches!(
        accept_direct(agent.side(&mut agent_view, &f.machine.1), "dev-0", &bind, &hello, 2_100),
        Err(HandshakeError::Channel(ChannelError::Replay))
    ));
}

#[test]
fn a_direct_handshake_bound_to_another_certificate_or_channel_fails() {
    let f = fixture();
    let view = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let mut agent = Agent::new(vouch(&view, &f, 900), 64);
    let (_, _, bind) = relay_and_binding(&f, &view, &mut agent);
    // Each side's view of the binding differs in one part: the device saw a
    // different agent certificate (a swapped SDP), the agent a different
    // device certificate, another attempt's nonce, another hub channel.
    let tampered = [
        DirectBinding {
            agent_fp: [0xee; 32],
            ..bind.clone()
        },
        DirectBinding {
            device_fp: [0xee; 32],
            ..bind.clone()
        },
        DirectBinding {
            nonce: [0xee; 32],
            ..bind.clone()
        },
        DirectBinding {
            relay_hash: [0xee; 32],
            ..bind.clone()
        },
    ];
    for (i, device_side) in tampered.iter().enumerate() {
        let (_, hello) = start_direct(&view, &f.devices[0].1, device_side, 2_000 + i as u64, b"").unwrap();
        let mut agent_view = view.clone();
        assert_eq!(
            accept_direct(agent.side(&mut agent_view, &f.machine.1), "dev-0", &bind, &hello, 2_000 + i as u64).err(),
            Some(HandshakeError::Channel(ChannelError::Decrypt)),
            "{device_side:?}"
        );
    }
    // A binding that names another device than the one the hub channel was for.
    let (_, hello) = start_direct(&view, &f.devices[0].1, &bind, 3_000, b"").unwrap();
    let mut agent_view = view.clone();
    assert_eq!(
        accept_direct(agent.side(&mut agent_view, &f.machine.1), "dev-2", &bind, &hello, 3_000).err(),
        Some(HandshakeError::Unauthorized)
    );
    // The hub channel's own prologue does not open a direct hello either.
    let mut agent_view = view.clone();
    assert!(accept(agent.side(&mut agent_view, &f.machine.1), "dev-0", &hello, 3_000).is_err());
}

#[test]
fn a_removed_or_stale_device_gets_no_direct_path() {
    let f = fixture();
    let entries = sample_chain(&f);
    let view = ChainState::verify(&entries, None, &mut h()).unwrap();
    // dev-1 was removed at seq 4: with its old view and its key it asks for a direct path.
    let old = ChainState::verify(&entries[..4], None, &mut h()).unwrap();
    let bind = DirectBinding {
        binding: Binding {
            account: view.account().into(),
            device: "dev-1".into(),
            machine: "m-1".into(),
        },
        relay_hash: [1; 32],
        nonce: [2; 32],
        device_fp: [3; 32],
        agent_fp: [4; 32],
    };
    let mut agent = Agent::new(vouch(&view, &f, 900), 8);
    let (_, hello) = start_direct(&old, &f.devices[1].1, &bind, 1_000, b"").unwrap();
    let mut agent_view = view.clone();
    assert_eq!(
        accept_direct(agent.side(&mut agent_view, &f.machine.1), "dev-1", &bind, &hello, 1_000).err(),
        Some(HandshakeError::Unauthorized)
    );
    assert!(agent.guard.snapshot().is_empty());

    // A current device, but nobody has vouched for the agent's head lately.
    let bind0 = DirectBinding {
        binding: Binding {
            device: "dev-0".into(),
            ..bind.binding.clone()
        },
        ..bind
    };
    for (attestations, now) in [(vec![], 1_000), (vouch(&view, &f, 1_000), 1_000 + FRESHNESS_MAX_AGE_MS + 1)] {
        let mut agent = Agent::new(attestations, 8);
        let (initiator, hello) = start_direct(&view, &f.devices[0].1, &bind0, now, b"").unwrap();
        let mut agent_view = view.clone();
        let Accepted::Stale { reply, .. } = accept_direct(agent.side(&mut agent_view, &f.machine.1), "dev-0", &bind0, &hello, now).unwrap() else {
            panic!("stale")
        };
        assert!(matches!(
            finish(
                initiator,
                &mut view.clone(),
                &mut ChainClock::live(0, 5),
                &reply,
                RekeyPolicy::default(),
                now
            ),
            Err(HandshakeError::Refused {
                status: ReplyStatus::Stale,
                ..
            })
        ));
    }
}

//! A renewal as the page and the hub drive it: `POST /rh/rotate` ([`rotate`]),
//! the hub's answers to a staging, `rotation_pending` ([`on_pending`]), what the
//! chain says acted on ([`on_chain`]), and when the device role may sign in.

use super::*;

/// `POST /rh/rotate` (see the module docs). 200 `{signKey, dhKey, oldSig,
/// newSig, mac, stagedSeq, stagedHead, readyMs}`; 400 `bad_request`; 403
/// `forbidden`/`limited_device`; 412 `stale`; 409 `not_current_host`,
/// `not_v3`, `not_on_chain`, `assurance_required`, `hub_not_ready`,
/// `hub_refused {reason}`; 504
/// `hub_timeout` (the hub said nothing in [`STAGE_WAIT`]: the new seed is
/// kept, unshown, for the attempt's ten minutes in case the hub staged it
/// after all — [`late_answer`]).
pub(in super::super) async fn rotate(shared: &Arc<Shared>, device: &str, body: &[u8]) -> (u16, Value) {
    let req = match Request::parse(body) {
        Ok(req) => req,
        Err(message) => {
            return (
                400,
                Refused {
                    error: "bad_request",
                    message,
                }
                .body(),
            )
        }
    };
    let _one = shared.rotation.gate.lock().await;
    // The bridge refused already; the chain (and who vouched for it) may
    // have moved since, and this route changes who this device is.
    if let Some(refused) = super::bridge::refusal("POST", "/rh/rotate", super::link::standing_of(shared, device)) {
        return refused.answer();
    }
    let (account, machine) = match check_chain(shared, &req) {
        Ok(found) => found,
        Err(answer) => return answer,
    };
    let session = shared.rotation.session().filter(|s| s.offered && !s.staged_key);
    let text = shared.hub_text.lock().expect("hub text").clone();
    let (Some(session), Some(text)) = (session, text) else {
        let refused = Refused {
            error: "hub_not_ready",
            message: "this device's hub connection is down, or its hub does not stage identity renewals yet",
        };
        return (409, refused.body());
    };
    let store = FileSeedStore::for_instance(&shared.files);
    let uuid = match store.load() {
        Ok(Some(seed)) => seed.uuid,
        _ => {
            let refused = Refused {
                error: "unavailable",
                message: "this device's identity key does not read",
            };
            return (500, refused.body());
        }
    };
    let stagings = shared.files.staged_seeds(&shared.identity);
    let existing = stagings.iter().find(|s| s.nonce == req.nonce).cloned();
    if let Some(s) = &existing {
        if (s.chain_seq, s.chain_head, s.assurance) != (req.chain_seq, req.chain_head, req.assurance) {
            let refused = Refused {
                error: "bad_request",
                message: "this nonce came before with another chain view or assurance",
            };
            return (400, refused.body());
        }
    }
    let is_new = existing.is_none();
    let staged = match existing {
        Some(staged) => staged,
        None => {
            let mut seed = Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.fill_bytes(seed.as_mut());
            StagedSeed {
                uuid,
                seed,
                nonce: req.nonce,
                chain_seq: req.chain_seq,
                chain_head: req.chain_head,
                assurance: req.assurance,
                created_ms: now_ms_u64(),
                accepted_ms: None,
            }
        }
    };
    let new = staged.identity();
    let body = proof(&account, &machine, &staged, &shared.identity, &new);
    let Some(mac) = chain::host_rotate_confirm(new.dh(), &req.eph, &body) else {
        return (
            400,
            Refused {
                error: "bad_request",
                message: "eph is not a usable X25519 key",
            }
            .body(),
        );
    };
    let old_sig = sig::sign(shared.identity.signing_key(), sig::HOST_ROTATE, &body);
    let new_sig = sig::sign(new.signing_key(), sig::HOST_ROTATE, &body);
    let answer = |ready_ms: Option<u64>| {
        Rotated {
            sign_key: hex(&new.sign_public()),
            dh_key: hex(&new.dh_public()),
            old_sig: hex(&old_sig),
            new_sig: hex(&new_sig),
            mac: hex(&mac),
            staged_seq: staged.chain_seq,
            staged_head: hex(&staged.chain_head),
            ready_ms,
        }
        .body()
    };
    // The same nonce, staged on the hub already: the same answer.
    let taken = shared.rotation.lock().taken.get(&req.nonce).copied();
    if let Some(ready_ms) = taken {
        return (200, answer(ready_ms));
    }
    if is_new {
        make_room(&store, &stagings, session.since_ms, now_ms_u64());
    }
    // On disk before the hub hears of it: a renewal the hub stages is one
    // this device can always finish.
    if let Err(error) = store.stage(&staged) {
        tracing::error!(%error, "cannot stage a new identity key");
        return (
            500,
            Refused {
                error: "unavailable",
                message: "cannot store the new identity key",
            }
            .body(),
        );
    }
    let hash = hex(&nonce_hash(&req.nonce));
    let (tx, rx) = oneshot::channel();
    shared.rotation.lock().waiting.insert(hash.clone(), tx);
    let stage = AgentToHub::RotationStage {
        nonce: hex(&req.nonce),
        staged_seq: staged.chain_seq,
        staged_head: hex(&staged.chain_head),
        sign_key: hex(&new.sign_public()),
        dh_key: hex(&new.dh_public()),
        assurance: staged.assurance.to_byte(),
        old_sig: hex(&old_sig),
        new_sig: hex(&new_sig),
    };
    if text.send(stage.text()).is_err() {
        shared.rotation.lock().waiting.remove(&hash);
        return (
            409,
            Refused {
                error: "hub_not_ready",
                message: "this device's hub connection went",
            }
            .body(),
        );
    }
    tracing::info!(%device, assurance = staged.assurance.to_byte(), "staged a new identity key; the hub is staging the renewal");
    let heard = tokio::time::timeout(STAGE_WAIT, rx).await;
    shared.rotation.lock().waiting.remove(&hash);
    match heard {
        Ok(Ok(v)) if v["t"] == "rotation_staged" => {
            let ready_ms = v["ready_ms"].as_u64();
            // Taken by the hub: kept until it expires, whatever is asked next.
            let accepted = StagedSeed {
                accepted_ms: Some(staged.accepted_ms.unwrap_or_else(now_ms_u64)),
                ..staged.clone()
            };
            if let Err(error) = store.stage(&accepted) {
                tracing::error!(%error, "cannot note that the hub staged the renewal");
            }
            shared.rotation.lock().taken.insert(req.nonce, ready_ms);
            if staged.assurance == Assurance::OnDevice {
                log_code(&chain::rotate_sas(&body));
            }
            (200, answer(ready_ms))
        }
        Ok(Ok(v)) => {
            let reason = v["reason"].as_str().unwrap_or("unknown").to_string();
            tracing::warn!(%reason, "the hub refused to stage the renewal; forgetting the staged key");
            // Only one the hub never took: a staging it took once may still
            // be committed (the same nonce asked again, and refused now).
            if staged.accepted_ms.is_none() {
                if let Err(error) = store.discard_staged(&req.nonce) {
                    tracing::error!(%error, "cannot forget the staged identity key");
                }
            }
            let refused = RefusedWithReason {
                error: "hub_refused",
                reason: &reason,
                message: "the hub refused to stage this renewal",
            };
            (409, refused.body())
        }
        Ok(Err(_)) | Err(_) => {
            // Not answered in time — but the hub may still have staged it
            // (its answer late, the page's withdrawal lost): kept, unshown,
            // for the attempt's ten minutes, so a later sign-in asked to
            // confirm it still can; a late `rotation_staged` makes it one the
            // hub took ([`late_answer`]).
            if staged.accepted_ms.is_none() {
                tracing::warn!("the hub did not answer the staging in time; keeping the staged key for the attempt's ten minutes");
            }
            let refused = Refused {
                error: "hub_timeout",
                message: "the hub did not answer the staging in time: ask again",
            };
            (504, refused.body())
        }
    }
}

/// A high-assurance renewal waits for its code to be typed on the admin
/// device: said at WARN without the code — the code is in the local settings
/// and `droppen agent status` ([`AgentFiles::rotation_status`]) — and the code itself at DEBUG at
/// most: logs are kept, and read by more than the person here.
pub(super) fn log_code(code: &str) {
    tracing::warn!(
        "an admin device renews this device's identity key and asks you to confirm it: its code is in this computer's Droppen settings (and `droppen agent status`) for 10 minutes"
    );
    tracing::debug!(%code, "the renewal's confirmation code");
}

/// A `rotation_staged` / `rotation_refused` nobody waits for any more: the
/// answer to a staging whose wait timed out. Taken: the staging is kept as
/// one the hub took (it may be committed); refused: forgotten. An answer
/// for a staging no longer kept is ignored.
pub(in super::super) fn late_answer(shared: &Shared, value: &Value) {
    let hash = value["nonce_hash"].as_str().and_then(unhex32);
    let staged = hash.and_then(|hash| {
        shared
            .files
            .staged_seeds(&shared.identity)
            .into_iter()
            .find(|s| nonce_hash(&s.nonce) == hash && s.accepted_ms.is_none())
    });
    let Some(staged) = staged else {
        tracing::info!(t = %value["t"], nonce_hash = %value["nonce_hash"], "a staging answer for no staged key waiting for one: ignored");
        return;
    };
    let store = FileSeedStore::for_instance(&shared.files);
    match value["t"].as_str() {
        Some("rotation_staged") => {
            tracing::info!("the hub's late answer: it staged the renewal; keeping the staged key");
            let nonce = staged.nonce;
            let accepted = StagedSeed {
                accepted_ms: Some(now_ms_u64()),
                ..staged
            };
            if let Err(error) = store.stage(&accepted) {
                tracing::error!(%error, "cannot note that the hub staged the renewal");
            }
            shared.rotation.lock().taken.insert(nonce, value["ready_ms"].as_u64());
        }
        _ => {
            tracing::info!(reason = %value["reason"], "the hub's late answer: it refused the staging; forgetting the staged key");
            if let Err(error) = store.discard_staged(&staged.nonce) {
                tracing::error!(%error, "cannot forget the staged identity key");
            }
        }
    }
}

/// Room for a new staging among `stagings`: one the hub never answered goes
/// once its attempt's ten minutes are over by `now`; one it took stays until
/// it expired before `since` — when the key in use signed in, so nothing
/// committed it — and beyond [`MAX_STAGINGS`] the oldest the hub took goes.
/// "Goes" is set aside, never deleted ([`AgentFiles::set_aside_expired_stagings`]): only asked
/// while the chain names the key in use, so it names none of them.
pub(super) fn make_room(store: &FileSeedStore, stagings: &[StagedSeed], since: u64, now: u64) {
    let mut kept: Vec<&StagedSeed> = Vec::new();
    for staged in stagings {
        let expired = match staged.accepted_ms {
            None => expiry(staged) < now,
            Some(_) => expiry(staged) < since,
        };
        if staged.accepted_ms.is_none() && !expired {
            continue;
        }
        if expired {
            if let Err(error) = store.expire(&staged.nonce) {
                tracing::error!(%error, "cannot set aside a staged identity key");
            }
        } else {
            kept.push(staged);
        }
    }
    kept.sort_by_key(|s| s.accepted_ms);
    while kept.len() >= MAX_STAGINGS {
        let oldest = kept.remove(0);
        tracing::warn!("more renewals staged on the hub than kept: setting aside the oldest staged identity key");
        if let Err(error) = store.expire(&oldest.nonce) {
            tracing::error!(%error, "cannot set aside a staged identity key");
        }
    }
}

/// The account and this machine's id, if the chain lets it renew now:
/// a current host whose chain names the keys it runs with, asked about a
/// view on that chain.
fn check_chain(shared: &Shared, req: &Request) -> Result<(String, String), (u16, Value)> {
    let not_host = |message: &str| {
        (
            409,
            Refused {
                error: "not_current_host",
                message,
            }
            .body(),
        )
    };
    let st = shared.state.lock().expect("agent state");
    let Some(chain) = st.chain.as_ref() else {
        return Err(not_host("this device is not in the account yet"));
    };
    let Some(me) = chain.machine(&st.machine) else {
        return Err(not_host("this device does not run AI in the account now"));
    };
    // A renewal is a chain v3 entry: a v2 account re-enrolls instead.
    if !chain.is_v3() {
        let refused = Refused {
            error: "not_v3",
            message: "this account's device chain is not at version 3: identity keys are renewed on v3 accounts only",
        };
        return Err((409, refused.body()));
    }
    if (me.info.sign_key, me.info.dh_key) != (shared.identity.sign_public(), shared.identity.dh_public()) {
        return Err(not_host(
            "the device chain names other keys for this device than the ones it runs with: a renewal it has not taken yet",
        ));
    }
    if req.chain_seq > chain.seq() || chain.hash_at(req.chain_seq) != Some(req.chain_head) {
        let refused = NotOnChain {
            error: "not_on_chain",
            message: "that chain view is not on this device's chain: sync and retry",
            chain_seq: chain.seq(),
        };
        return Err((409, refused.body()));
    }
    // The account's renewal policy (`SetRenewalPolicy`, §3.4 rule 9): every
    // renewal confirmed on the device. The chain would never take another, so
    // nothing is staged for one.
    if chain.always_assured() && req.assurance != Assurance::OnDevice {
        let refused = Refused {
            error: "assurance_required",
            message: "this account renews identity keys only when confirmed on the device (assurance 1)",
        };
        return Err((409, refused.body()));
    }
    Ok((st.account.clone(), st.machine.clone()))
}

/// A `POST /rh/rotate` body.
struct Request {
    nonce: [u8; 16],
    eph: [u8; 32],
    chain_seq: u64,
    chain_head: [u8; 32],
    assurance: Assurance,
}

impl Request {
    fn parse(body: &[u8]) -> Result<Self, &'static str> {
        let v: Value = serde_json::from_slice(body).map_err(|_| "JSON expected")?;
        let nonce = v["nonce"]
            .as_str()
            .and_then(droppen_base::text::unhex)
            .and_then(|n| <[u8; 16]>::try_from(n).ok())
            .ok_or("nonce: 16 bytes of hex expected")?;
        let eph = v["eph"].as_str().and_then(unhex32).ok_or("eph: 32 bytes of hex expected")?;
        let chain_seq = v["chainSeq"].as_u64().ok_or("chainSeq: a number expected")?;
        let chain_head = v["chainHead"].as_str().and_then(unhex32).ok_or("chainHead: 32 bytes of hex expected")?;
        let assurance = v["assurance"]
            .as_u64()
            .and_then(|a| u8::try_from(a).ok())
            .and_then(|a| Assurance::from_byte(a).ok())
            .ok_or("assurance: 0 or 1 expected")?;
        Ok(Self {
            nonce,
            eph,
            chain_seq,
            chain_head,
            assurance,
        })
    }
}

/// `rotation_pending` (§3.3): the hub holds a staging for this device and
/// asks this connection, signed in with the old key, to confirm it with the
/// new one. `rotation_ack` when the key asked about is the staged seed's —
/// the new key's signature over this connection's own challenge nonce —
/// else `rotation_unknown`. Nothing at all on a connection whose `welcome`
/// did not offer `rotate/1`.
pub(in super::super) fn on_pending(shared: &Shared, value: &Value, text: &mpsc::UnboundedSender<String>) {
    let Some(session) = shared.rotation.session().filter(|s| s.offered && !s.staged_key) else {
        return;
    };
    let asked = value["sign_key"].as_str().and_then(unhex32);
    let ack = asked.and_then(|asked| {
        let stagings = shared.files.staged_seeds(&shared.identity);
        let staged = stagings.iter().find(|s| {
            let new = s.identity();
            new.sign_public() == asked
                && value["dh_key"].as_str().and_then(unhex32) == Some(new.dh_public())
                && value["nonce_hash"].as_str().and_then(unhex32) == Some(nonce_hash(&s.nonce))
        })?;
        let new = staged.identity();
        let st = shared.state.lock().expect("agent state");
        let body = proof(&st.account, &st.machine, staged, &shared.identity, &new);
        Some(chain::sign_rotate_ack(new.signing_key(), &st.account, &st.machine, &body, &session.nonce))
    });
    let reply = match ack {
        Some(sig) => {
            tracing::info!("the hub asks this sign-in to confirm the staged identity key: confirmed");
            AgentToHub::RotationAck {
                sign_key: value["sign_key"].clone(),
                sig: hex(&sig),
            }
        }
        None => {
            tracing::warn!(sign_key = %value["sign_key"], "the hub asks to confirm an identity key this device does not hold");
            AgentToHub::RotationUnknown {
                sign_key: value["sign_key"].clone(),
            }
        }
    };
    let _ = text.send(reply.text());
}

/// What the chain says about this device's own keys now, acted on: renewed
/// to its staged seed — the connection signed in with the old key ends and
/// the next signs in with the new one, to promote; renewed to keys it does
/// not hold — [`foreign`].
pub(in super::super) fn on_chain(shared: &Arc<Shared>) -> Verdict {
    let store = FileSeedStore::for_instance(&shared.files);
    // One set aside as expired that the chain names after all: back among
    // the stagings first, to be signed in with and promoted.
    let keys = named_keys(&shared.state.lock().expect("agent state"));
    if let Some(keys) = keys.filter(|k| *k != (shared.identity.sign_public(), shared.identity.dh_public())) {
        restore_named(&store, keys, &shared.identity);
    }
    let staged = identities(&shared.files.staged_seeds(&shared.identity));
    let any_unreadable = !store.unreadable().is_empty();
    let verdict = verdict(&shared.state.lock().expect("agent state"), &shared.identity, &staged, any_unreadable);
    match &verdict {
        Verdict::Unchanged => {}
        Verdict::Unreadable => unreadable(shared, &store),
        Verdict::Renewed => {
            let mut inner = shared.rotation.lock();
            inner.committed = true;
            if inner.session.is_some_and(|s| !s.staged_key) && !inner.switch {
                tracing::info!("the device chain renewed this device's identity key to the staged one: signing in with it");
                inner.switch = true;
                drop(inner);
                shared.rotation.wake.notify_one();
            }
        }
        Verdict::Foreign { seq, fingerprint } => foreign(shared, *seq, fingerprint),
    }
    verdict
}

/// `foreign_rotation` (§3.5, §3.8 「只剩退役钥时」): this device's own verified
/// chain renewed its id (entry `seq`) to keys it never staged — it holds
/// only a retired identity key: this computer came back from a backup made
/// before a renewal, or another copy of its old key renewed it. No rule lets
/// a retired key renew again: alarmed (kept, in the status stream every
/// device reads, pushed — Web Push and Bark), noted for the local settings
/// (which offer to add this device again under a new identity,
/// [`re_enroll_fresh`]), and the link stops; the old seed stays until then.
///
/// The evidence: a statement the retired key signs over
/// the hash of the renewal that retired it, kept here and delivered to the
/// hub until it takes it ([`super::dispute`]). No sign-in with the retired
/// key is made for it.
fn foreign(shared: &Arc<Shared>, seq: u64, fingerprint: &str) {
    let statement = {
        let mut st = shared.state.lock().expect("agent state");
        st.rotation.foreign_ms.get_or_insert(now_ms_u64());
        st.rotation.foreign_reason = Some(FOREIGN_RENEWED_ELSEWHERE.to_string());
        st.rotation.refused_ms = None;
        st.rotation.unreadable_ms = None;
        // Once the hub took it (its file is gone then), not again.
        if st.rotation.evidence_ms.is_some() {
            Err(())
        } else {
            Ok(super::dispute::statement(&st, &shared.identity, now_ms_u64()))
        }
    };
    tracing::warn!(
        alarm = "foreign_rotation",
        seq,
        %fingerprint,
        "the device chain gave this device's id keys it does not hold; the link stops"
    );
    super::link::raise_alarm(shared, REPLACED_ELSEWHERE.to_string());
    shared.save();
    shared.cancel.cancel();
    match statement {
        Ok(Some(statement)) => {
            match shared.files.keep_dispute(&statement) {
                Ok(true) => tracing::warn!(
                    seq = statement.seq,
                    "signed a dispute of that renewal with the retired key; delivering it to the hub"
                ),
                Ok(false) => {}
                Err(error) => tracing::error!(%error, "cannot keep the dispute statement"),
            }
            shared.files.deliver_disputes();
        }
        Ok(None) => tracing::warn!("the device chain retired no key this device holds: no dispute statement to sign"),
        Err(()) => tracing::info!("the hub took this device's dispute statement already"),
    }
}

/// The chain renewed this device to keys it does not hold while a staged
/// seed's file does not read — the renewal may be to that
/// one. Not "replaced elsewhere": nothing archived, nothing offered; alarmed
/// ("staged key unreadable", the files named in the log), noted for the
/// settings, and the link stops until the file is put right.
fn unreadable(shared: &Arc<Shared>, store: &FileSeedStore) {
    let files: Vec<String> = store.unreadable().iter().map(|p| p.display().to_string()).collect();
    tracing::error!(
        alarm = "staged_key_unreadable",
        ?files,
        "the device chain renewed this device to keys only a staged identity key that does not read may hold; the link stops"
    );
    let news = {
        let mut st = shared.state.lock().expect("agent state");
        let news = st.rotation.unreadable_ms.is_none();
        st.rotation.unreadable_ms.get_or_insert(now_ms_u64());
        news
    };
    if news {
        super::link::raise_alarm(shared, STAGED_KEY_UNREADABLE.to_string());
    }
    shared.save();
    shared.cancel.cancel();
}

/// What this device says when a staged key it may have been renewed to does
/// not read.
pub const STAGED_KEY_UNREADABLE: &str = "Staged key unreadable: this device's identity key was renewed, and the staged key it may \
     have been renewed to does not read (a damaged file beside its key). It stopped connecting: put the file right, or remove \
     this device and add it again.";

/// Whether `st`'s chain names this device with other keys than `identity`
/// (a renewal the link has not taken yet, or one made elsewhere): nothing
/// signs in with `identity` then — the hub keeps a sign-in with a retired
/// key as evidence against this very device.
pub fn renewed_away(st: &AgentState, identity: &MachineIdentity) -> bool {
    st.chain
        .as_ref()
        .and_then(|c| c.device_record(&st.machine))
        .is_some_and(|d| (d.info.sign_key, d.info.dh_key) != (identity.sign_public(), identity.dh_public()))
}

/// Whether this computer's device role (and its relay connections) may sign
/// in with the key in use now (`docs/host-identity-rotation.md` §3.5
/// 「不拿旧钥误伤自己」): always while no staged seed is kept; while one is,
/// only while the link is signed in with the key in use on a connection that
/// heard from the hub within [`LIVE_MS`] by the wall clock — a renewal
/// committed while this device slept, its chain still stale, would make
/// that key retired, and the hub keeps a retired key's sign-in as evidence
/// against this very device. Never once its own chain names other keys for
/// it ([`renewed_away`]: a renewal the link has not taken yet, or one made
/// elsewhere).
pub(in super::super) fn device_role_may_sign_in(shared: &Shared) -> bool {
    device_role_may_sign_in_at(shared, now_ms_u64())
}

/// [`device_role_may_sign_in`] at wall-clock time `now`.
pub(in super::super) fn device_role_may_sign_in_at(shared: &Shared, now: u64) -> bool {
    if renewed_away(&shared.state.lock().expect("agent state"), &shared.identity) {
        return false;
    }
    let staged = FileSeedStore::for_instance(&shared.files).stagings().is_ok_and(|s| !s.is_empty());
    !staged || shared.rotation.key_in_use_confirmed(now)
}

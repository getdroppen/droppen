//! Joining this instance to an account (`docs/cross-machine-architecture.md`
//! §6): `agent enroll <code> --hub <url>` on the command line, and the local
//! settings' "Sign in to Droppen" in process
//! (`cloud::control::Control::enroll`) — the same [`AgentFiles::begin_enrollment`], then either
//! [`AgentFiles::wait_enrollment_confirmed`] here or the link.
//!
//! 1. Dial the hub and present the code's *token* — `HMAC(secret, …)`, never
//!    the secret. The hub assigns this machine an id in the account the token
//!    was registered to.
//! 2. Prove possession of the code: `HMAC(secret, account | machine id | both
//!    public keys | token)`, alongside a `HubLogin` signature showing this
//!    process holds the signing key. The device that issued the code checks
//!    the proof before it signs "add machine" with exactly these keys, so a
//!    hub cannot enroll a machine of its own.
//! 3. Follow the account's chain until that entry arrives, verifying it from
//!    genesis against the fingerprint in the code — then pin genesis itself.
//!
//! State is saved as soon as the hub has assigned the id, so an interrupted
//! enrollment completes on the next `serve`/`agent run` — and an in-process
//! one is completed by the link, which follows the chain the same way.

use std::time::Duration;

use futures_util::StreamExt;
use droppen_proto::chain::{Attestation, Entry};
use droppen_proto::frame::Frame;
use droppen_proto::identity::{device_fingerprint_text, display_fingerprint, EnrollCode, MachineIdentity};
use droppen_proto::wire::agent::AgentToHub;
use tokio_tungstenite::tungstenite::Message;

use super::hub;
use super::state::AgentState;
use super::AgentFiles;
use droppen_base::text::hex;
use droppen_base::time::now_ms_u64;

/// How long to wait for the device to confirm (the code's own lifetime).
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Why an enrollment could not begin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginError {
    /// This instance is enrolled already.
    Enrolled(String),
    /// The hub could not be reached (or went away mid-way).
    Unreachable(String),
    /// The hub refused the enrollment because this device's clock is out of sync.
    ClockSkew {
        /// Local Unix epoch time (ms) when the enrollment was attempted.
        local_ms: u64,
        /// The hub's reported Unix epoch time (ms), when present.
        server_time_ms: Option<u64>,
    },
    /// The hub refused the code or the proof.
    Refused(String),
    /// This machine's own files, or a hub address that is not one.
    Local(String),
}

impl std::fmt::Display for BeginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BeginError::Enrolled(m) | BeginError::Unreachable(m) | BeginError::Refused(m) | BeginError::Local(m) => f.write_str(m),
            BeginError::ClockSkew { local_ms, server_time_ms } => {
                let hint = droppen_proto::clock_skew::format_skew_hint(*local_ms, *server_time_ms);
                write!(
                    f,
                    "enrollment refused due to clock skew: {hint}. The one-time enrollment code was already consumed — \
                     sync this device's system clock (for example by enabling NTP), generate a new enrollment code, and try again."
                )
            }
        }
    }
}

/// An enrollment the hub has taken: the machine id it assigned, and the
/// socket it was taken on (signed in as that machine). The enrolling state is
/// saved already, so whoever follows the chain from here — [`AgentFiles::wait_enrollment_confirmed`]
/// on this socket, or the link ([`super::link::start`]) on its own — completes it.
pub struct Begun {
    /// The hub's origin, as the machine signs in to it.
    pub origin: String,
    /// The account the code belongs to.
    pub account: String,
    /// The machine id the hub assigned.
    pub machine: String,
    /// The per-enrollment nonce persisted in `state.json`.
    pub enroll_nonce: String,
    sink: hub::Sink,
    source: hub::Source,
}

impl AgentFiles {
    /// Steps 1 and 2 (see the module docs): present the code's token, prove the
    /// code and the keys, and save the enrolling state. Fast — a few round trips
    /// — and the same for the command line and the local API.
    pub async fn begin_enrollment(&self, identity: &MachineIdentity, code: &EnrollCode, hub_url: &str) -> Result<Begun, BeginError> {
        if let Some(existing) = AgentState::load(self).map_err(BeginError::Local)? {
            if existing.enrolled() {
                return Err(BeginError::Enrolled(format!(
                    "this instance is already enrolled as {} in account {} at {}.\n\
                     To enroll it again, stop its server and run `remote-hand-server agent unenroll` (a new device id is minted).",
                    existing.machine, existing.account, existing.hub
                )));
            }
        }
        let origin = hub::origin(hub_url).map_err(BeginError::Local)?;
        let (mut sink, mut source, nonce) = hub::dial(&origin).await.map_err(BeginError::Unreachable)?;
        hub::send(&mut sink, &AgentToHub::Enroll { token: hex(&code.token()) })
            .await
            .map_err(BeginError::Unreachable)?;
        let assigned = hub::next_json(&mut source).await.map_err(BeginError::Unreachable)?;
        if assigned["t"] != "enroll_assigned" {
            if assigned["t"] == "error" && assigned["code"] == "clock_skew" {
                return Err(BeginError::ClockSkew {
                    local_ms: now_ms_u64(),
                    server_time_ms: crate::clock_skew::parse_server_time_ms(&assigned),
                });
            }
            return Err(BeginError::Refused(format!(
                "the hub refused the enrollment code: {}",
                assigned["message"]
            )));
        }
        let account = assigned["account"]
            .as_str()
            .ok_or_else(|| BeginError::Refused("no account in the hub's answer".into()))?
            .to_string();
        let machine = assigned["machine"]
            .as_str()
            .ok_or_else(|| BeginError::Refused("no device id in the hub's answer".into()))?
            .to_string();
        let time_ms = now_ms_u64();
        let sig = hub::login_signature(identity, &account, &machine, &origin, nonce, time_ms).map_err(BeginError::Local)?;
        let proof = code.proof(&account, &machine, &identity.sign_public(), &identity.dh_public());
        hub::send(
            &mut sink,
            &AgentToHub::EnrollProof {
                sign_key: hex(&identity.sign_public()),
                dh_key: hex(&identity.dh_public()),
                time_ms,
                sig: hex(&sig),
                proof: hex(&proof),
            },
        )
        .await
        .map_err(BeginError::Unreachable)?;
        let welcome = hub::next_json(&mut source).await.map_err(BeginError::Unreachable)?;
        if welcome["t"] != "welcome" {
            if welcome["t"] == "error" && welcome["code"] == "clock_skew" {
                return Err(BeginError::ClockSkew {
                    local_ms: time_ms,
                    server_time_ms: crate::clock_skew::parse_server_time_ms(&welcome),
                });
            }
            return Err(BeginError::Refused(format!(
                "the hub refused the enrollment proof: {}",
                welcome["message"]
            )));
        }
        let state = AgentState::enrolling(&origin, &account, &machine, code.account_fingerprint, now_ms_u64());
        let enroll_nonce = state.enroll_nonce().expect("fresh enrollment has a nonce").to_string();
        // Re-check under the state lock that no confirmed enrollment landed
        // while we talked to the hub, clear earlier leftovers, and write the
        // new enrolling state atomically.
        state.save_new_enrollment(self)?;
        Ok(Begun {
            origin,
            account,
            machine,
            enroll_nonce,
            sink,
            source,
        })
    }
}

/// How [`AgentFiles::enroll`] ended without the device being added, as the command line
/// tells the two apart.
#[derive(Debug)]
pub enum EnrollFailure {
    /// The hub took the code and gave this device an id, and the device is
    /// not added yet: the enrolling state is saved, and `serve` finishes the
    /// enrollment once the droppen.app page that showed the code adds it.
    Pending(String),
    /// Nothing that will finish by itself: the code was refused or expired,
    /// the hub could not be reached, the chain did not verify.
    Failed(String),
}

impl From<String> for EnrollFailure {
    fn from(message: String) -> Self {
        EnrollFailure::Failed(message)
    }
}

impl std::fmt::Display for EnrollFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnrollFailure::Pending(m) | EnrollFailure::Failed(m) => f.write_str(m),
        }
    }
}

impl AgentFiles {
    /// Enroll this instance with `code` at the hub at `hub_url` (see the module
    /// docs): `agent enroll` on the command line, which waits here until the
    /// page that showed the code has added this device (or the code expired).
    pub(crate) async fn enroll(&self, identity: &MachineIdentity, code: &EnrollCode, hub_url: &str) -> Result<(), EnrollFailure> {
        let begun = self.begin_enrollment(identity, code, hub_url)
            .await
            .map_err(|e| EnrollFailure::Failed(e.to_string()))?;
        println!(
            "hub {} assigned this device the id {} in account {}",
            begun.origin, begun.machine, begun.account
        );
        println!(
            "waiting for the droppen.app page that showed the code to add this device (it checks this device's proof first; account key {})…",
            display_fingerprint(&code.account_fingerprint)
        );
        println!(
            "  device fingerprint  {}  (must match this device's fingerprint in my devices)",
            device_fingerprint_text(&identity.sign_public(), &identity.dh_public())
        );
        let origin = begun.origin.clone();
        let seq = self.wait_enrollment_confirmed(identity, begun, CONFIRM_TIMEOUT).await?;
        println!("enrolled: the device chain (seq {seq}) names this device; genesis pinned");
        println!("start this instance's server (`serve` or `agent run`) and it will connect to {origin}");
        Ok(())
    }
}

impl AgentFiles {
    /// Step 3 on the enrollment's own socket: follow the account's chain until
    /// it names this machine with exactly its keys; the chain's seq then.
    pub(crate) async fn wait_enrollment_confirmed(&self, identity: &MachineIdentity, begun: Begun, timeout: Duration) -> Result<u64, EnrollFailure> {
        let Begun {
            machine,
            enroll_nonce,
            mut sink,
            mut source,
            ..
        } = begun;
        let mut state = AgentState::load(self)?.ok_or_else(|| "the enrollment's state is gone".to_string())?;
        if state.enroll_nonce() != Some(enroll_nonce.as_str()) {
            return Err("the enrollment's state was replaced by another enrollment".to_string().into());
        }
        // Say first that this agent reads chain v3 (`docs/local-aggregator.md` §3.5): the
        // hub then sends it the v3 entry that adds it, and lets an account that
        // writes v3 add it at all.
        hub::send(
            &mut sink,
            &AgentToHub::AgentInfo {
                version: droppen_http::SERVER_VERSION.into(),
                features: vec![super::CHAIN_V3_FEATURE.into(), super::POLICY_FEATURE.into()],
            },
        )
        .await?;
        hub::send(&mut sink, &AgentToHub::ChainSub { from: 0 }).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut ping = tokio::time::interval(Duration::from_secs(20));
        let mut nonce_n = 0u64;
        loop {
            let message = tokio::select! {
                m = source.next() => m,
                _ = ping.tick() => {
                    nonce_n += 1;
                    use futures_util::SinkExt;
                    let ping = Frame::Ping { nonce: nonce_n }.encode().map_err(|e| e.to_string())?;
                    sink.send(Message::Binary(ping.into())).await.map_err(|e| e.to_string())?;
                    continue;
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(EnrollFailure::Failed(
                        "the droppen.app page did not add this device in time, and the code has expired. Get a new one (my devices → add a device, choose a device that runs AI if it asks, then show a one-time code) and enroll again.".into(),
                    ));
                }
            };
            let Some(Ok(message)) = message else {
                return Err(EnrollFailure::Pending(format!(
                    "the hub closed the connection before the page added this device; `serve` finishes the enrollment once it does (state saved in {})",
                    self.state().display()
                )));
            };
            let Message::Binary(bytes) = message else { continue };
            match Frame::decode(&bytes) {
                Ok(Frame::Chain { entries, .. }) => {
                    let entries = entries
                        .iter()
                        .map(|e| Entry::decode(e))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?;
                    let absorbed = state.absorb(&entries, now_ms_u64());
                    // Whatever took effect is kept, even when the batch stopped short.
                    state.save(self)?;
                    match absorbed.error {
                        // A recovered device's self-activation, too early by this
                        // agent's clock: it waits here, the rest goes on.
                        None | Some(droppen_proto::chain::ChainError::TooEarly { .. }) => {}
                        Some(e) => return Err(format!("the account's chain does not verify against the code's fingerprint: {e}").into()),
                    }
                    if state.enrolled() {
                        if !state.keys_match(&identity.sign_public(), &identity.dh_public()) {
                            return Err(format!("the chain added {machine} with other keys; refusing it").into());
                        }
                        return Ok(state.seq().unwrap_or(0));
                    }
                }
                Ok(Frame::Attest { attestation, .. }) => {
                    if let Ok(att) = Attestation::decode(&attestation) {
                        state.attest(att);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures_util::SinkExt;
    use serde_json::Value;

    use super::*;
    use crate::hub::BlankExt;
    use serde_json::json;

    /// What a machine sends the hub while it enrolls, compared whole: the
    /// code's token, the proof, then what it reads and the chain it asks for.
    #[tokio::test]
    async fn an_enrollment_sends_its_messages_in_the_documented_shape() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let heard: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (kept, hub) = (heard.clone(), url.clone());
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let challenge = json!({"t": "challenge", "nonce": hex(&[5; 32]), "hub": hub, "version": 1});
            ws.send(Message::Text(challenge.to_string().into())).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let v: Value = serde_json::from_str(text.as_str()).unwrap();
                kept.lock().unwrap().push(v.clone());
                let answer = match v["t"].as_str() {
                    Some("enroll") => json!({"t": "enroll_assigned", "account": "a-1", "machine": "m-1"}),
                    Some("enroll_proof") => json!({"t": "welcome"}),
                    _ => continue,
                };
                ws.send(Message::Text(answer.to_string().into())).await.unwrap();
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let files = AgentFiles::of(&droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "enroll"));
        let identity = MachineIdentity::from_seed(&[4; 32]);
        let code = EnrollCode {
            account_fingerprint: [1; 16],
            secret: [2; 16],
        };
        let begun = files.begin_enrollment(&identity, &code, &url).await.unwrap();
        // Nothing adds it here: the wait runs out, after asking.
        assert!(files.wait_enrollment_confirmed(&identity, begun, Duration::from_millis(300)).await.is_err());
        let heard = heard.lock().unwrap().clone();
        assert_eq!(heard[0], json!({"t": "enroll", "token": hex(&code.token())}));
        let proof = code.proof("a-1", "m-1", &identity.sign_public(), &identity.dh_public());
        assert_eq!(
            heard[1].clone().blank(&["time_ms", "sig"]),
            json!({
                "t": "enroll_proof", "sign_key": hex(&identity.sign_public()), "dh_key": hex(&identity.dh_public()), "time_ms": 0, "sig": "",
                "proof": hex(&proof),
            })
        );
        assert_eq!(
            heard[2..],
            [
                json!({"t": "agent_info", "version": droppen_http::SERVER_VERSION, "features": [super::super::CHAIN_V3_FEATURE, super::super::POLICY_FEATURE]}),
                json!({"t": "chain_sub", "from": 0}),
            ]
        );
    }

    #[tokio::test]
    async fn enrollment_clock_skew_returns_offset_and_new_code_guidance() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let hub = url.clone();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let challenge = json!({"t": "challenge", "nonce": hex(&[5; 32]), "hub": hub, "version": 1});
            ws.send(Message::Text(challenge.to_string().into())).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let v: Value = serde_json::from_str(text.as_str()).unwrap();
                let answer = match v["t"].as_str() {
                    Some("enroll") => json!({"t": "enroll_assigned", "account": "a-1", "machine": "m-1"}),
                    Some("enroll_proof") => json!({
                        "t": "error",
                        "code": "clock_skew",
                        "message": "clock out of sync",
                        "server_time_ms": 1_700_000_000_000u64,
                    }),
                    _ => continue,
                };
                ws.send(Message::Text(answer.to_string().into())).await.unwrap();
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let files = AgentFiles::of(&droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "enroll-skew"));
        let identity = MachineIdentity::from_seed(&[4; 32]);
        let code = EnrollCode {
            account_fingerprint: [1; 16],
            secret: [2; 16],
        };
        let err = files.begin_enrollment(&identity, &code, &url).await.err().unwrap();
        assert!(
            matches!(err, BeginError::ClockSkew { server_time_ms: Some(1_700_000_000_000), .. }),
            "{err:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains("NTP"), "missing NTP hint: {msg}");
        assert!(msg.contains("new enrollment code"), "missing regenerate code hint: {msg}");
        assert!(msg.contains("server_time_ms=1700000000000"), "missing offset/time info: {msg}");
    }
}

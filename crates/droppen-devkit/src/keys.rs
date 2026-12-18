//! The M2 part B flows a headless device runs, as the browser does: signing
//! in as a second device, user keys and the account keyring, pairing by QR
//! offer and by numeric code (CPace through the hub), recovery with `RK`, and
//! removing a device with the key rotation that follows.

use std::collections::BTreeMap;
use std::time::Duration;

use rand::rngs::OsRng;
use rand::RngCore;
use droppen_proto::chain::{recovery_keys, Action, ChainClock, ChainState, Entry, Signer};
use droppen_proto::pairing::{channel_id, Answer, Delivery, Hello, Offer};
use droppen_proto::pake::{Cpace, Role};
use droppen_proto::wrap::{self, context};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::{err, get, hex, now_ms, post, unhex, Device, HubUrl, Result};

mod inspect;
mod pairing_code;
mod rotation;
#[cfg(test)]
mod tests;

/// Mailbox purposes.
pub use droppen_proto::wrap::{MAIL_MACHINE_KEY, MAIL_PAIRING, MAIL_USER_KEY};
pub use inspect::{held_user_key, open_machine_copies, open_recovery_package, user_key_stale};
pub use rotation::{Enrolled3, HostKeyMail, Rotation3};

impl Device {
    /// Sign in to an existing account as a new device (registered at the hub,
    /// not in the chain yet).
    pub async fn log_in(hub: &HubUrl, email: &str, password: &str) -> Result<Device> {
        let http = droppen_client::http::plain_client(None).map_err(err("http client"))?;
        let v: Value = post(
            &http,
            &format!("{}/v1/login", hub.http),
            None,
            &json!({"email": email, "password": password}),
        )
        .await?;
        let account = v["account"].as_str().ok_or("no account")?.to_string();
        let login = v["token"].as_str().ok_or("no token")?.to_string();
        Self::register_with_login(hub, http, account, &login).await
    }

    /// Fetch the chain from the hub and verify it (from genesis the first
    /// time, the new entries after that).
    pub async fn sync_chain(&mut self) -> Result<()> {
        let from = self.chain.as_ref().map_or(0, |c| c.seq() + 1);
        let v: Value = get(&self.http, &format!("{}/v1/chain?from={from}", self.hub.http), &self.token).await?;
        let entries: Vec<Entry> = v["entries"]
            .as_array()
            .ok_or("no entries")?
            .iter()
            .map(|e| unhex(e.as_str().unwrap_or_default()).and_then(|b| Entry::decode(&b).map_err(|e| e.to_string())))
            .collect::<Result<_>>()?;
        self.clock.set_now(now_ms());
        match &mut self.chain {
            Some(chain) => {
                chain.merge(&entries, &mut self.clock).map_err(err("chain"))?;
            }
            None if !entries.is_empty() => {
                self.clock = ChainClock::live(now_ms(), entries.len() as u64);
                self.chain = Some(ChainState::verify(&entries, None, &mut self.clock).map_err(err("chain"))?);
            }
            None => {}
        }
        Ok(())
    }

    /// Commit new key epochs in the chain (a `KeyEpochs` entry): a new user
    /// key, and a new key for each of `machines` — each the epoch after the
    /// chain's last, never one picked from anywhere else. The user key is
    /// kept. Returns the epochs: `(user, [(machine, epoch)])`.
    pub async fn commit_keys(&mut self, user: Option<[u8; 32]>, machines: &[(String, [u8; 32])]) -> Result<(Option<u32>, Vec<(String, u32)>)> {
        use droppen_proto::chain::{machine_key_commit, user_key_commit, KeyCommit, KeyCommits};
        self.sync_chain().await?;
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let user_epoch = user.map(|_| chain.user_key_epochs());
        let machine_epochs: Vec<(String, u32)> = machines.iter().map(|(m, _)| (m.clone(), chain.machine_key_epochs(m))).collect();
        let commits = KeyCommits {
            user: user.zip(user_epoch).map(|(key, epoch)| KeyCommit {
                epoch,
                hash: user_key_commit(&self.account, epoch, &key),
            }),
            machines: machines
                .iter()
                .zip(&machine_epochs)
                .map(|((m, key), (_, epoch))| {
                    (
                        m.clone(),
                        KeyCommit {
                            epoch: *epoch,
                            hash: machine_key_commit(&self.account, m, *epoch, key),
                        },
                    )
                })
                .collect(),
        };
        self.append(Action::KeyEpochs(commits)).await?;
        if let (Some(key), Some(epoch)) = (user, user_epoch) {
            self.user_keys.insert(epoch, key);
        }
        Ok((user_epoch, machine_epochs))
    }

    /// A fresh user key epoch, committed in the chain; returns it.
    pub async fn new_user_key(&mut self) -> Result<u32> {
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        Ok(self.commit_keys(Some(key), &[]).await?.0.expect("a user key"))
    }

    /// A fresh key epoch for `machine`, committed in the chain and wrapped
    /// into the keyring under the current user key (if this device has one):
    /// `(epoch, key)`, for the caller to hand to the agent.
    pub async fn issue_machine_key(&mut self, machine: &str) -> Result<(u32, [u8; 32])> {
        let mk = crate::random_key();
        let (_, epochs) = self.commit_keys(None, &[(machine.to_string(), mk)]).await?;
        let epoch = epochs[0].1;
        if self.current_user_epoch().is_some() {
            self.wrap_machine_key(machine, epoch, &mk).await?;
        }
        Ok((epoch, mk))
    }

    /// `SetAccept` for `host`. When it narrows who may control the host
    /// (chain v3 review, D2), the host's next machine key epoch goes in the
    /// same batch and is wrapped into the keyring: `Some((epoch, key))` for
    /// the caller to hand to the agent; `None` when nothing narrowed.
    pub async fn set_accept(&mut self, host: &str, from: droppen_proto::chain::Accept) -> Result<Option<(u32, [u8; 32])>> {
        use droppen_proto::chain::{machine_key_commit, KeyCommit, KeyCommits};
        self.sync_chain().await?;
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let action = Action::SetAccept { host: host.into(), from };
        let mut probe = chain.clone();
        let entry = probe.draft(Signer::Device(self.id.clone()), action.clone(), now_ms()).sign(&self.sign);
        probe.apply(&entry, &mut ChainClock::history()).map_err(err("own entry"))?;
        if probe.host_key_due().is_none() {
            self.append(action).await?;
            return Ok(None);
        }
        let mk = crate::random_key();
        let epoch = chain.machine_key_epochs(host);
        let commit = KeyCommits {
            user: None,
            machines: vec![(
                host.into(),
                KeyCommit {
                    epoch,
                    hash: machine_key_commit(&self.account, host, epoch, &mk),
                },
            )],
        };
        self.append_batch(vec![action, Action::KeyEpochs(commit)]).await?;
        if self.current_user_epoch().is_some() {
            self.wrap_machine_key(host, epoch, &mk).await?;
        }
        Ok(Some((epoch, mk)))
    }

    pub fn current_user_epoch(&self) -> Option<u32> {
        self.user_keys.keys().next_back().copied()
    }

    /// Store a keyring blob; names are written once, so `Ok(false)` when
    /// the name already holds something (the same or another blob).
    pub async fn put_key(&self, name: &str, blob: &[u8]) -> Result<bool> {
        let (url, body) = (format!("{}/v1/keys/{name}", self.hub.http), json!({"blob": hex(blob)}));
        let (status, v) = droppen_client::http::request(
            &self.http,
            reqwest::Method::PUT,
            &url,
            Some(&self.token),
            Some(&body),
        )
        .await?;
        if status == reqwest::StatusCode::CONFLICT {
            return Ok(false);
        }
        if !status.is_success() {
            return Err(format!("PUT /v1/keys/{name}: {status}"));
        }
        if v.is_null() {
            return Err("body: not JSON".into());
        }
        Ok(v["stored"].as_bool().unwrap_or(false))
    }

    pub async fn keyring(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let v: Value = get(&self.http, &format!("{}/v1/keys", self.hub.http), &self.token).await?;
        v["keys"]
            .as_array()
            .ok_or("no keys")?
            .iter()
            .map(|k| {
                Ok((
                    k["name"].as_str().unwrap_or_default().to_string(),
                    unhex(k["blob"].as_str().unwrap_or_default())?,
                ))
            })
            .collect()
    }

    /// Put machine key `mk` (epoch `mk_epoch`) into the keyring, wrapped under
    /// the current user key.
    pub async fn wrap_machine_key(&self, machine: &str, mk_epoch: u32, mk: &[u8; 32]) -> Result<()> {
        let uk_epoch = self.current_user_epoch().ok_or("no user key")?;
        self.wrap_machine_key_under(machine, mk_epoch, uk_epoch, mk).await
    }

    /// [`Device::wrap_machine_key`] under user key epoch `uk_epoch`.
    pub async fn wrap_machine_key_under(&self, machine: &str, mk_epoch: u32, uk_epoch: u32, mk: &[u8; 32]) -> Result<()> {
        let uk = self.user_keys.get(&uk_epoch).ok_or("no such user key")?;
        let ctx = context::machine_key_under_user_key(&self.account, machine, mk_epoch, uk_epoch);
        let wrapped = wrap::wrap_under(uk, &ctx, mk, &mut OsRng).map_err(err("wrap"))?;
        // Names end with their writer, and the hub takes them only for committed epochs.
        self.put_key(&format!("mk/{machine}/{mk_epoch}/{uk_epoch}/{}", self.id), &wrapped.encode())
            .await?;
        Ok(())
    }

    /// Every machine key epoch of `machine` this device can unwrap — each
    /// exactly the key the chain committed (a blob planted under a stolen old
    /// user key, or any other, is skipped). Every copy the hub serves is
    /// tried, whoever wrote it ([`open_machine_copies`]).
    pub async fn machine_keys(&self, machine: &str) -> Result<BTreeMap<u32, Zeroizing<[u8; 32]>>> {
        let chain = self.chain.as_ref().ok_or("no chain")?;
        Ok(open_machine_copies(chain, &self.user_keys, machine, &self.keyring().await?))
    }

    /// Seal user key `epoch` into the recovery package (if the chain names a recovery key).
    pub async fn seal_recovery_package(&self, epoch: u32) -> Result<bool> {
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let Some(rsk) = chain.recovery_key() else { return Ok(false) };
        let sealed =
            wrap::seal_for_recovery(&self.dh, &self.id, &self.account, &rsk, epoch, &self.user_keys[&epoch], &mut OsRng).map_err(err("seal"))?;
        // Written once: a package this device sealed before stands. The name
        // carries the recovery key's tag and ends with its writer (the sender).
        let tag = hex(&rsk[..8]);
        self.put_key(&format!("rk/{epoch}/{}/{tag}/{}", self.id, self.id), &sealed.encode())
            .await?;
        Ok(true)
    }

    /// Create the account as the web app does (`createGenesis`): on chain v3
    /// from its genesis — `Genesis3` naming this device the first admin (a
    /// device that runs no AI) and user key epoch 0 as a v3 `KeyEpochs`, in
    /// one batch — with a recovery key (and its package) when
    /// `with_recovery`. Returns `RK` (what the words encode), if any.
    pub async fn create_genesis3(&mut self, with_recovery: bool) -> Result<Option<[u8; 16]>> {
        use droppen_proto::chain::{genesis3_draft, user_key_commit, KeyCommit, KeyCommits, RecoveryKey};
        let rk = with_recovery.then(|| {
            let mut rk = [0u8; 16];
            OsRng.fill_bytes(&mut rk);
            rk
        });
        let ak = droppen_proto::keys::ed25519_generate(&mut OsRng);
        let ak_pub = ak.verifying_key().to_bytes();
        let recovery = rk.map(|rk| RecoveryKey::new(&recovery_keys(&rk).signing, &self.account, &ak_pub));
        let genesis = genesis3_draft(&self.account, ak_pub, self.device_v3(false, true), recovery, now_ms()).sign(&ak);
        drop(ak);
        self.clock.set_now(now_ms());
        let mut chain = ChainState::verify(std::slice::from_ref(&genesis), None, &mut self.clock).map_err(err("genesis"))?;
        let mut uk = [0u8; 32];
        OsRng.fill_bytes(&mut uk);
        let first_key = KeyCommits {
            user: Some(KeyCommit {
                epoch: 0,
                hash: user_key_commit(&self.account, 0, &uk),
            }),
            machines: Vec::new(),
        };
        let commit = chain
            .draft(Signer::Device(self.id.clone()), Action::KeyEpochs(first_key), now_ms())
            .sign(&self.sign);
        chain.apply(&commit, &mut self.clock).map_err(err("own entry"))?;
        self.push_entries(&[genesis, commit]).await?;
        self.chain = Some(chain);
        self.user_keys.insert(0, uk);
        if rk.is_some() {
            self.seal_recovery_package(0).await?;
        }
        Ok(rk)
    }

    async fn push_entries(&self, entries: &[Entry]) -> Result<u64> {
        let v: Value = post(
            &self.http,
            &format!("{}/v1/chain", self.hub.http),
            Some(&self.token),
            &json!({"entries": entries.iter().map(|e| hex(&e.encode())).collect::<Vec<_>>()}),
        )
        .await?;
        v["seq"].as_u64().ok_or_else(|| "no seq".into())
    }

    pub async fn mail(&self, recipient: &str, purpose: u8, epoch: u32, sealed: &[u8]) -> Result<()> {
        let _: Value = post(
            &self.http,
            &format!("{}/v1/mailbox", self.hub.http),
            Some(&self.token),
            &json!({"recipient": recipient, "sender": self.id, "purpose": purpose, "epoch": epoch, "sealed": hex(sealed)}),
        )
        .await?;
        Ok(())
    }

    /// This device's mail, every page: `(id, sender, purpose, epoch, sealed)`.
    pub async fn my_mail(&self) -> Result<Vec<(i64, String, u8, u32, Vec<u8>)>> {
        let mut out = Vec::new();
        let mut after = 0i64;
        loop {
            let v: Value = get(&self.http, &format!("{}/v1/mailbox?after={after}", self.hub.http), &self.token).await?;
            let page_len = v["mail"].as_array().ok_or("no mail")?.len();
            for m in droppen_client::http::parse_mailbox_page(&v) {
                after = after.max(m.id);
                out.push((m.id, m.sender, m.purpose, m.epoch, m.sealed));
            }
            if page_len < 64 {
                return Ok(out);
            }
        }
    }

    async fn ack(&self, id: i64) -> Result<()> {
        let url = format!("{}/v1/mailbox/{id}", self.hub.http);
        let _ = droppen_client::http::request(&self.http, reqwest::Method::DELETE, &url, Some(&self.token), None).await?;
        Ok(())
    }

    // ------------------------------------------------------------ pairing

    /// What this (new) device shows: its keys and a fresh secret.
    pub fn offer(&self) -> Offer {
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        Offer {
            account: self.account.clone(),
            device: self.id.clone(),
            sign_key: self.sign.verifying_key().to_bytes(),
            dh_key: self.dh.public(),
            secret,
            replaces: None,
        }
    }

    /// Chain v3 (as the web's `pairDevice`): an admin adds the device behind
    /// `offer` — `AddDevice3`, a device that runs no AI, managing the account
    /// when `admin` — and mails it its pairing delivery, MAC'd with `secret`:
    /// every user key epoch for an admin, none for a device that is not one
    /// (it holds no user key, §3.3), which is mailed the machine keys of the
    /// hosts that accept it instead ([`Device::send_host_keys`], purpose 5).
    /// Only on a chain that holds a v3 entry.
    pub async fn add_and_deliver3(&mut self, device: &str, sign_key: [u8; 32], dh_key: [u8; 32], secret: &[u8; 32], admin: bool) -> Result<()> {
        self.sync_chain().await?;
        if !self.chain.as_ref().ok_or("no chain")?.is_v3() {
            return Err("the chain holds no v3 entry: a v3 device is added only to an account on chain v3".into());
        }
        self.append(Action::AddDevice3(droppen_proto::chain::DeviceV3 {
            id: device.into(),
            sign_key,
            dh_key,
            flags: droppen_proto::chain::Flags { host: false, admin },
        }))
        .await?;
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let uks: Vec<(u32, &[u8])> = if admin {
            self.user_keys.iter().map(|(e, k)| (*e, &k[..])).collect()
        } else {
            Vec::new()
        };
        let delivery = Delivery::create(
            chain,
            &self.id,
            self.sign.verifying_key().to_bytes(),
            &self.dh,
            device,
            &dh_key,
            &uks,
            secret,
            &mut OsRng,
        )
        .map_err(err("delivery"))?;
        self.mail(device, MAIL_PAIRING, 0, &delivery.encode()).await?;
        // The pairing stands whatever happens to the host keys (as the web's
        // `pairDevice`): the device asks for what it lacks (purpose 4).
        if !admin {
            if let Err(e) = self.send_host_keys(device).await {
                eprintln!("droppen-devkit: could not send {device} the hosts' keys (it asks again): {e}");
            }
        }
        Ok(())
    }

    /// The new device waits for its pairing delivery and opens it against the
    /// verified chain; returns how many user key epochs it got.
    pub async fn await_delivery(&mut self, secret: &[u8; 32], timeout: Duration) -> Result<usize> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            for (id, _, purpose, _, sealed) in self.my_mail().await? {
                if purpose != MAIL_PAIRING {
                    continue;
                }
                let delivery = Delivery::decode(&sealed).map_err(err("delivery"))?;
                delivery.check_tag(secret).map_err(err("delivery"))?;
                self.sync_chain().await?;
                let chain = self.chain.as_ref().ok_or("no chain")?;
                let keys = delivery
                    .open(secret, chain, &self.id, &self.sign.verifying_key().to_bytes(), &self.dh)
                    .map_err(err("delivery"))?;
                for (epoch, key) in &keys {
                    self.user_keys
                        .insert(*epoch, key.as_slice().try_into().map_err(|_| "a user key is 32 bytes")?);
                }
                self.ack(id).await?;
                return Ok(keys.len());
            }
            if tokio::time::Instant::now() > deadline {
                return Err("no pairing delivery arrived".into());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn pairing_post(&self, id: &str, from: &str, body: &[u8]) -> Result<()> {
        let _: Value = post(
            &self.http,
            &format!("{}/v1/pairings/{id}/messages", self.hub.http),
            Some(&self.token),
            &json!({"from": from, "body": hex(body)}),
        )
        .await?;
        Ok(())
    }

    async fn pairing_wait(&self, id: &str, from: &str, timeout: Duration) -> Result<Vec<u8>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let v: Value = get(&self.http, &format!("{}/v1/pairings/{id}/messages", self.hub.http), &self.token).await?;
            if let Some(m) = v["messages"].as_array().into_iter().flatten().find(|m| m["from"] == from) {
                return unhex(m["body"].as_str().unwrap_or_default());
            }
            if tokio::time::Instant::now() > deadline {
                return Err(format!("no {from} message"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The new device's half of a numeric-code pairing: open the rendezvous,
    /// answer one run for `code`, then wait for the delivery MAC'd with the
    /// run's secret. The code is spent whatever happens.
    pub async fn pair_by_code(&mut self, code: &str, timeout: Duration) -> Result<usize> {
        self.pair_by_code_replacing(code, None, timeout).await
    }

    async fn pairing_close(&self, id: &str) {
        let _ = self
            .http
            .delete(format!("{}/v1/pairings/{id}", self.hub.http))
            .bearer_auth(&self.token)
            .send()
            .await;
    }

    /// The existing device's half: find the new device's rendezvous, run
    /// CPace with the code typed in, check the answer (a wrong code ends it),
    /// add the device and deliver.
    pub async fn pair_with_code(&mut self, new_device: &str, code: &str, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        let id = loop {
            let v: Value = get(&self.http, &format!("{}/v1/pairings", self.hub.http), &self.token).await?;
            if let Some(p) = v["pairings"].as_array().into_iter().flatten().find(|p| p["device"] == new_device) {
                break p["id"].as_str().unwrap_or_default().to_string();
            }
            if tokio::time::Instant::now() > deadline {
                return Err("the new device never opened a pairing".into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let mut sid = [0u8; 16];
        OsRng.fill_bytes(&mut sid);
        let ci = channel_id(&self.account, new_device);
        let (run, share) = Cpace::start(Role::Initiator, code.as_bytes(), &ci, &sid, &mut OsRng).map_err(err("cpace"))?;
        let hello = Hello { sid, share };
        self.pairing_post(&id, "initiator", &hello.encode()).await?;
        // The new device closes the rendezvous (only its creator may); it
        // answers this one run and no other.
        let answer = Answer::decode(&self.pairing_wait(&id, "responder", timeout).await?).map_err(err("answer"))?;
        let keys = run.finish(&answer.share).map_err(err("cpace"))?;
        answer.verify(&hello, &keys).map_err(err("answer"))?;
        if answer.device != new_device {
            return Err("the answer names another device".into());
        }
        let secret = *keys.pair_secret;
        self.sync_chain().await?;
        self.add_and_deliver3(new_device, answer.sign_key, answer.dh_key, &secret, true).await
    }

    // ------------------------------------------------------------ recovery

    /// A fresh device recovers with `RK`: opens the recovery package and
    /// joins as a pending device (signed with RSK).
    pub async fn recover(&mut self, rk: &[u8]) -> Result<usize> {
        self.sync_chain().await?;
        let keys = recovery_keys(rk);
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let mut got = 0;
        for (name, blob) in self.keyring().await? {
            if let Some((epoch, uk)) = open_recovery_package(&keys, chain, &name, &blob) {
                self.user_keys
                    .insert(epoch, uk.as_slice().try_into().map_err(|_| "a user key is 32 bytes")?);
                got += 1;
            }
        }
        // On a v3 chain the join is v3 too (no v2 entry after a v3 one): a
        // device that comes back to manage the account, never a host.
        let join = if chain.is_v3() {
            Action::RecoveryJoin3(self.device_v3(false, true))
        } else {
            Action::RecoveryJoin(self.info())
        };
        let entry = chain.draft(Signer::Recovery, join, now_ms()).sign(&keys.signing);
        self.push_entries(&[entry]).await?;
        self.sync_chain().await?;
        Ok(got)
    }

    pub async fn approve(&mut self, device: &str) -> Result<u64> {
        self.sync_chain().await?;
        self.append(Action::ApproveDevice(device.into())).await
    }
}

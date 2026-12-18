//! Key rotation, host enrollment, and host/user key-mail flows for [`Device`].

use std::time::Duration;

use droppen_proto::chain::Action;
use droppen_proto::identity::fingerprint;
use droppen_proto::wrap::{self, Purpose, SealContext, SealedKey, MAIL_USER_KEY};
use rand::rngs::OsRng;
use rand::RngCore;

use crate::{err, Device, Result};

use super::inspect::{held_user_key, key_epochs, user_key_stale};

impl Device {
    /// Rotate: a new user key and a new key for every machine, committed in
    /// one `KeyEpochs` entry, then (in this order, so a device that refreshes
    /// on the mail finds them) the keyring blobs — the recovery package of
    /// every user key epoch this device holds, and each machine key under the
    /// new user key — then the new user key mailed to the other full devices.
    /// The machine keys are returned for the caller to hand to the agents.
    pub async fn rotate(&mut self) -> Result<(u32, Vec<(String, u32, [u8; 32])>)> {
        let mut uk = [0u8; 32];
        OsRng.fill_bytes(&mut uk);
        let chain = self.chain.clone().ok_or("no chain")?;
        let machines: Vec<(String, [u8; 32])> = chain
            .hosts()
            .filter(|m| m.is_current_host())
            .map(|m| (m.info.id.clone(), crate::random_key()))
            .collect();
        let (uk_epoch, epochs) = self.commit_keys(Some(uk), &machines).await?;
        let uk_epoch = uk_epoch.expect("a user key");
        for epoch in self.user_keys.keys().copied().collect::<Vec<_>>() {
            self.seal_recovery_package(epoch).await?;
        }
        let mut rotated = Vec::new();
        for ((machine, mk), (_, epoch)) in machines.iter().zip(&epochs) {
            self.wrap_machine_key(machine, *epoch, mk).await?;
            rotated.push((machine.clone(), *epoch, *mk));
        }
        if let Some((to, why)) = self.mail_user_key(uk_epoch).await?.into_iter().next() {
            return Err(format!("the new user key did not go to {to}: {why}"));
        }
        Ok((uk_epoch, rotated))
    }

    /// Seal user key `epoch` to every other current admin and mail it; the
    /// ones it did not reach, `(device, why)`.
    async fn mail_user_key(&self, epoch: u32) -> Result<Vec<(String, String)>> {
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let uk = self.user_keys.get(&epoch).ok_or("no such user key")?;
        let mut failed = Vec::new();
        for d in chain.admins().filter(|d| d.info.id != self.id) {
            let ctx = SealContext {
                purpose: Purpose::UserKey,
                account: self.account.clone(),
                sender: self.id.clone(),
                recipient: d.info.id.clone(),
                epoch,
            };
            let sent = match wrap::seal_to(&self.dh, &d.info.dh_key, &ctx, uk, &mut OsRng) {
                Ok(sealed) => self.mail(&d.info.id, MAIL_USER_KEY, epoch, &sealed.encode()).await,
                Err(e) => Err(format!("seal: {e}")),
            };
            if let Err(why) = sent {
                failed.push((d.info.id.clone(), why));
            }
        }
        Ok(failed)
    }

    /// Whether a batch that issues machine keys may wrap them under the
    /// newest user key, as the web's `commitHostKey` and `rotate` decide
    /// before anything is committed: `Some(epoch)`, the newest epoch, which
    /// this device holds as the chain committed it; `None`, the newest is
    /// stale ([`user_key_stale`]: a device that held it no longer manages the
    /// account), so a new one must come in the same batch. An error when this
    /// device is not an admin, or lacks the newest user key (take it from
    /// the mail first). On this device's view of the chain: sync it first.
    pub fn usable_user_key(&self) -> Result<Option<u32>> {
        let chain = self.chain.as_ref().ok_or("no chain")?;
        if chain.admin(&self.id).is_none() {
            return Err("only a device that manages the account issues keys".into());
        }
        if user_key_stale(chain) {
            return Ok(None);
        }
        let latest = chain.latest_user_epoch().ok_or("the account has no user key yet")?;
        let uk = self
            .user_keys
            .get(&latest)
            .ok_or_else(|| format!("this device does not hold user key epoch {latest}, the newest (take it from the mail first)"))?;
        chain.check_user_key(latest, uk).map_err(|e| format!("user key epoch {latest}: {e}"))?;
        Ok(Some(latest))
    }

    /// Keep a user key epoch just committed (as the web's `keepUserKey`):
    /// held here, and the recovery package of every epoch held. Not mailed
    /// yet ([`Device::share_user_key`], once the keyring holds what goes
    /// under it). What did not go is said in `failed`, never undoing the
    /// commit.
    async fn keep_user_key(&mut self, epoch: u32, uk: [u8; 32], failed: &mut Vec<String>) {
        self.user_keys.insert(epoch, uk);
        for e in self.user_keys.keys().copied().collect::<Vec<_>>() {
            if let Err(why) = self.seal_recovery_package(e).await {
                failed.push(format!("recovery package of user key epoch {e}: {why}"));
            }
        }
    }

    /// Mail user key `epoch` to the other admins (as the web's
    /// `mailUserKey`) — after the keyring copies that go under it, so a
    /// device that reads the keyring when the mail lands finds them all.
    async fn share_user_key(&self, epoch: u32, failed: &mut Vec<String>) {
        match self.mail_user_key(epoch).await {
            Ok(missed) => failed.extend(missed.into_iter().map(|(to, why)| format!("user key epoch {epoch} to {to}: {why}"))),
            Err(why) => failed.push(format!("user key epoch {epoch}: {why}")),
        }
    }

    /// Chain v3, as the web's `rotate`: `prefix` (a removal) and, in the same
    /// batch, a new machine key epoch for every current host the batch keeps,
    /// with a new user key epoch when `user_key`, or when the newest is
    /// stale. Machine keys alone go under the newest user key, which this
    /// device must hold ([`Device::usable_user_key`]: checked before anything
    /// is committed). Then, in this order, the new user key kept (recovery
    /// packages), each machine key wrapped into the keyring, the new user key
    /// mailed to the other admins, and each machine key sealed to the devices
    /// that are not admins and that its host accepts (purpose 5). Nothing
    /// after the commit undoes it:
    /// what did not go is logged and said in [`Rotation3::failed`].
    /// Post-commit key distribution shared by [`Device::rotate3`] and
    /// [`Device::enroll_host3`]: keep any new user key (recovery packages),
    /// wrap each machine key into the keyring, share any new user key to
    /// other admins, and mail each machine key to non-admin controllers.
    async fn distribute_committed_keys(
        &mut self,
        fresh: Option<(u32, [u8; 32])>,
        wrap_under: u32,
        machines: &[(String, u32, [u8; 32])],
        context_label: &str,
    ) -> Result<Vec<String>> {
        let mut failed = Vec::new();
        if let Some((uk_epoch, uk)) = fresh {
            self.keep_user_key(uk_epoch, uk, &mut failed).await;
        }
        for (host, epoch, mk) in machines {
            if let Err(why) = self.wrap_machine_key_under(host, *epoch, wrap_under, mk).await {
                failed.push(format!("keyring copy of {host}'s key epoch {epoch}: {why}"));
            }
        }
        if let Some((uk_epoch, _)) = fresh {
            self.share_user_key(uk_epoch, &mut failed).await;
        }
        for (host, epoch, mk) in machines {
            let mail = self.mail_host_key(host, *epoch, mk).await?;
            failed.extend(
                mail.failed
                    .into_iter()
                    .map(|(to, why)| format!("{host}'s key epoch {epoch} to {to}: {why}")),
            );
        }
        for why in &failed {
            eprintln!("droppen-devkit: {context_label}: {why}");
        }
        Ok(failed)
    }

    async fn rotate3(&mut self, prefix: Vec<Action>, user_key: bool) -> Result<Rotation3> {
        use droppen_proto::chain::{machine_key_commit, user_key_commit, KeyCommit};
        self.sync_chain().await?;
        let chain = self.chain.clone().ok_or("no chain")?;
        if !chain.is_v3() {
            return Err("the chain holds no v3 entry: this rotation goes only on an account on chain v3".into());
        }
        if chain.admin(&self.id).is_none() {
            return Err("only a device that manages the account rotates the keys".into());
        }
        // Machine keys never go under a stale user key: a new one comes with them then.
        let with_user_key = user_key || user_key_stale(&chain);
        let wrap_epoch = if with_user_key { None } else { self.usable_user_key()? };
        // The hosts the batch takes out get no new key.
        let gone: Vec<&str> = prefix
            .iter()
            .filter_map(|a| match a {
                Action::RemoveDevice3(id) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let fresh = with_user_key.then(crate::random_key);
        let uk_epoch = chain.user_key_epochs();
        let machines: Vec<(String, u32, [u8; 32])> = chain
            .hosts()
            .filter(|h| h.is_current_host() && !gone.contains(&h.info.id.as_str()))
            .map(|h| (h.info.id.clone(), chain.machine_key_epochs(&h.info.id), crate::random_key()))
            .collect();
        let user = fresh.map(|uk| KeyCommit {
            epoch: uk_epoch,
            hash: user_key_commit(&self.account, uk_epoch, &uk),
        });
        let commits = machines
            .iter()
            .map(|(id, epoch, mk)| {
                (
                    id.clone(),
                    KeyCommit {
                        epoch: *epoch,
                        hash: machine_key_commit(&self.account, id, *epoch, mk),
                    },
                )
            })
            .collect();
        let mut actions = prefix;
        actions.extend(key_epochs(user, commits));
        self.append_batch(actions).await?;
        let wrap_under = if fresh.is_some() { uk_epoch } else { wrap_epoch.expect("checked") };
        let failed = self
            .distribute_committed_keys(fresh.map(|uk| (uk_epoch, uk)), wrap_under, &machines, "after the rotation")
            .await?;
        Ok(Rotation3 {
            uk_epoch: fresh.map(|_| uk_epoch),
            machines,
            failed,
        })
    }

    /// Chain v3, as the web's `removeDevice`: remove `device` and, in the same
    /// batch, turn the keys over (`[RemoveDevice3, KeyEpochs…]`, as the web's
    /// `rotate`): a new machine key epoch for every host the
    /// account keeps, and a new user key epoch when `device` ever held the
    /// user key ([`held_user_key`], by the chain's history, not its flags
    /// now) or the newest is stale — never for a limited device or a host
    /// that never held it. The machine keys are in the report, for the caller
    /// to hand to the agents (in a channel, or [`Device::mail_machine_key`]).
    /// Only on a chain that holds a v3 entry.
    pub async fn remove_and_rotate3(&mut self, device: &str) -> Result<Rotation3> {
        self.sync_chain().await?;
        let held = held_user_key(self.chain.as_ref().ok_or("no chain")?, device);
        self.rotate3(vec![Action::RemoveDevice3(device.into())], held).await
    }

    /// Chain v3, as the web's `completeEnrollment`: wait for the agent's
    /// proof of `code`, check it, and add the host with exactly the keys it
    /// covers, its first machine key epoch `mk` in the same batch
    /// (`[AddDevice3{host}, KeyEpochs]`; never an admin, review D1). Before
    /// anything is asked of the hub, this device must hold a usable user key
    /// ([`Device::usable_user_key`]); while the newest is stale the batch
    /// carries a new one, which is kept as a rotation keeps it. Then, in the
    /// web's order, `mk` is wrapped into the keyring, a new user key mailed
    /// to the other admins, and `mk` sealed to the devices that are not
    /// admins and that the host accepts (none until an admin lets one). What
    /// did not go after the commit is in [`Enrolled3::failed`] (and logged):
    /// the host is in the chain either way. The caller hands `mk` to the
    /// agent ([`Device::mail_machine_key`], or a channel).
    /// [`Device::complete_enrollment_v3`] is the bare batch.
    pub async fn enroll_host3(&mut self, code: &droppen_proto::identity::EnrollCode, mk: &[u8; 32], timeout: Duration) -> Result<Enrolled3> {
        use droppen_proto::chain::{machine_key_commit, user_key_commit, DeviceV3, Flags, KeyCommit};
        self.sync_chain().await?;
        if !self.chain.as_ref().ok_or("no chain")?.is_v3() {
            return Err("the chain holds no v3 entry: a host joins this way only on an account on chain v3".into());
        }
        let wrap_epoch = self.usable_user_key()?;
        let machine = self.await_proof(code, timeout).await?;
        self.sync_chain().await?;
        let chain = self.chain.clone().ok_or("no chain")?;
        // On the chain as it stands now: a new user key when its newest is stale, or is not the one checked above.
        let fresh = (user_key_stale(&chain) || wrap_epoch.is_none() || chain.latest_user_epoch() != wrap_epoch).then(crate::random_key);
        let uk_epoch = chain.user_key_epochs();
        let mk_epoch = chain.machine_key_epochs(&machine.id);
        let user = fresh.map(|uk| KeyCommit {
            epoch: uk_epoch,
            hash: user_key_commit(&self.account, uk_epoch, &uk),
        });
        let commit = KeyCommit {
            epoch: mk_epoch,
            hash: machine_key_commit(&self.account, &machine.id, mk_epoch, mk),
        };
        let mut actions = vec![Action::AddDevice3(DeviceV3 {
            id: machine.id.clone(),
            sign_key: machine.sign_key,
            dh_key: machine.dh_key,
            flags: Flags { host: true, admin: false },
        })];
        actions.extend(key_epochs(user, vec![(machine.id.clone(), commit)]));
        self.append_batch(actions).await?;
        let wrap_under = if fresh.is_some() { uk_epoch } else { wrap_epoch.expect("checked") };
        let failed = self
            .distribute_committed_keys(
                fresh.map(|uk| (uk_epoch, uk)),
                wrap_under,
                &[(machine.id.clone(), mk_epoch, *mk)],
                &format!("after adding {}", machine.id),
            )
            .await?;
        Ok(Enrolled3 {
            machine,
            mk_epoch,
            uk_epoch: fresh.map(|_| uk_epoch),
            failed,
        })
    }

    /// Chain v3, S1-4 (as the web's `mailHostKey`): seal host `host`'s key
    /// epoch `epoch` to every current device that is not an admin and that
    /// the host accepts control from, and mail it (purpose 5). A host's
    /// device role that has not signed in at the hub yet is `waiting` (it
    /// asks for its keys once it does). A mail that does not go is said in
    /// `failed` (and logged), the others still sent: the device asks for it
    /// again (purpose 4).
    pub async fn mail_host_key(&self, host: &str, epoch: u32, mk: &[u8; 32]) -> Result<HostKeyMail> {
        let chain = self.chain.as_ref().ok_or("no chain")?;
        let mut out = HostKeyMail::default();
        for d in chain.devices() {
            let id = &d.info.id;
            if !d.is_active() || d.admin || *id == self.id || chain.may_control(id, host).is_err() {
                continue;
            }
            match self.seal_host_key_to(id, &d.info.dh_key, host, epoch, mk).await {
                Ok(()) => out.sent.push(id.clone()),
                // The hub's refusal for a host's device role that never signed in (docs/hub-api/http.md, `POST /v1/mailbox`).
                Err(e) if d.host && e.contains("gets it once it signs in as a device") => out.waiting.push(id.clone()),
                Err(e) => {
                    eprintln!("droppen-devkit: could not mail {host}'s key epoch {epoch} to {id}: {e}");
                    out.failed.push((id.clone(), e));
                }
            }
        }
        Ok(out)
    }

    async fn seal_host_key_to(&self, to: &str, to_dh: &[u8; 32], host: &str, epoch: u32, mk: &[u8; 32]) -> Result<()> {
        let ctx = wrap::HostKeyContext {
            account: self.account.clone(),
            sender: self.id.clone(),
            recipient: to.into(),
            host: host.into(),
            epoch,
        };
        let sealed = wrap::seal_host_key(&self.dh, to_dh, &ctx, mk, &mut OsRng).map_err(err("seal"))?;
        self.mail(to, wrap::MAIL_HOST_KEY, epoch, &wrap::encode_host_key_mail(host, &sealed))
            .await
    }

    /// Chain v3, S1-4: remove `device`, which never held the user key (a
    /// limited device, or a host's device role), and in the same batch turn
    /// every remaining host's machine key over — as the web's `rotate` with
    /// `userKey: false`: the user key stays, unless the
    /// newest is stale, when a new one comes with them. A device that ever
    /// held the user key is refused here: [`Device::remove_and_rotate3`]
    /// turns that over too.
    pub async fn remove3_and_rotate_hosts(&mut self, device: &str) -> Result<Rotation3> {
        self.sync_chain().await?;
        if held_user_key(self.chain.as_ref().ok_or("no chain")?, device) {
            return Err(format!(
                "{device} held the user key: remove it with remove_and_rotate3, which turns that over too"
            ));
        }
        self.rotate3(vec![Action::RemoveDevice3(device.into())], false).await
    }

    /// Chain v3, S1-4 (as the web's `sendHostKeys`): seal every committed
    /// machine-key epoch this admin can unwrap of every host that accepts
    /// control from `to` — a device that is not an admin, a host's device
    /// role included — and mail them (purpose 5). How many went.
    pub async fn send_host_keys(&mut self, to: &str) -> Result<usize> {
        self.sync_chain().await?;
        let chain = self.chain.clone().ok_or("no chain")?;
        let recipient = chain.device(to).ok_or("not a current device")?;
        if recipient.admin {
            return Err(format!("{to} manages the account: it reads the hosts' keys with the user key"));
        }
        let dh = recipient.info.dh_key;
        let hosts: Vec<String> = chain.hosts_admitting(to).map(|h| h.info.id.clone()).collect();
        let mut sent = 0;
        for host in hosts {
            for (epoch, mk) in self.machine_keys(&host).await? {
                self.seal_host_key_to(to, &dh, &host, epoch, &mk).await?;
                sent += 1;
            }
        }
        Ok(sent)
    }

    /// Chain v3, S1-4 (as the web's automatic answer): the key requests
    /// (purpose 4) in this admin's mailbox from current devices that are not
    /// admins are answered with [`Device::send_host_keys`] — never a user key
    /// — and acknowledged. Who was answered.
    pub async fn answer_key_requests(&mut self) -> Result<Vec<String>> {
        self.sync_chain().await?;
        let mut answered = Vec::new();
        for (id, sender, purpose, _, _) in self.my_mail().await? {
            if purpose != wrap::MAIL_KEY_REQUEST {
                continue;
            }
            self.ack(id).await?;
            let asks = self.chain.as_ref().and_then(|c| c.device(&sender)).is_some_and(|d| !d.admin);
            if asks && !answered.contains(&sender) {
                self.send_host_keys(&sender).await?;
                answered.push(sender);
            }
        }
        Ok(answered)
    }

    /// Take user key epochs other devices mailed this one (after a rotation).
    pub async fn take_user_key_mail(&mut self) -> Result<usize> {
        self.sync_chain().await?;
        let chain = self.chain.clone().ok_or("no chain")?;
        let mut got = 0;
        for (id, sender, purpose, epoch, sealed) in self.my_mail().await? {
            if purpose != MAIL_USER_KEY {
                continue;
            }
            let ctx = SealContext {
                purpose: Purpose::UserKey,
                account: self.account.clone(),
                sender,
                recipient: self.id.clone(),
                epoch,
            };
            let Ok(sealed) = SealedKey::decode(&sealed) else { continue };
            if let Ok(uk) = wrap::open_user_key(&self.dh, &self.id, &chain, &ctx, &sealed) {
                self.user_keys
                    .insert(epoch, uk.as_slice().try_into().map_err(|_| "a user key is 32 bytes")?);
                got += 1;
            }
            self.ack(id).await?;
        }
        Ok(got)
    }

    /// The account key's fingerprint as this device sees it.
    pub fn account_fingerprint(&self) -> Option<[u8; 16]> {
        self.chain.as_ref().map(|c| fingerprint(&c.account_key()))
    }
}

/// What a chain v3 rotation committed ([`Device::remove_and_rotate3`],
/// [`Device::remove3_and_rotate_hosts`]).
#[derive(Debug, Clone, Default)]
pub struct Rotation3 {
    /// The new user key epoch, if one was committed.
    pub uk_epoch: Option<u32>,
    /// `(host, epoch, key)`: each host's new machine key, for the caller to
    /// hand to its agent.
    pub machines: Vec<(String, u32, [u8; 32])>,
    /// What did not go after the commit (a mail, a keyring copy, a recovery
    /// package), in words: none of it undoes the rotation.
    pub failed: Vec<String>,
}

/// What [`Device::enroll_host3`] committed.
#[derive(Debug, Clone)]
pub struct Enrolled3 {
    /// The host, with exactly the keys its proof covers.
    pub machine: droppen_proto::chain::MachineInfo,
    /// The epoch its first machine key was committed as.
    pub mk_epoch: u32,
    /// A new user key epoch the batch carried (the newest was stale).
    pub uk_epoch: Option<u32>,
    /// What did not go after the commit, in words (see [`Rotation3::failed`]).
    pub failed: Vec<String>,
}

/// Where one host key epoch went ([`Device::mail_host_key`]).
#[derive(Debug, Clone, Default)]
pub struct HostKeyMail {
    pub sent: Vec<String>,
    /// `(device, why)`.
    pub failed: Vec<(String, String)>,
    /// Hosts' device roles that have not signed in at the hub yet.
    pub waiting: Vec<String>,
}

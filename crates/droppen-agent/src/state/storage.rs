//! The agent's two files: where they are; the lock guarding `state.json`
//! updates and deletion; `state.json` read back (and re-verified) and
//! written with its stale-writer checks; and the machine keys in
//! `machine-keys.json`, read and written directly.

use std::collections::BTreeMap;
use std::path::PathBuf;

use droppen_proto::chain::{Attestation, ChainClock, ChainState, Entry, TrustRoot};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::models::{SaveError, StateFile, StateHeader};
use super::AgentState;
use crate::AgentFiles;
use droppen_base::text::{hex, unhex};

const VERSION: u32 = 1;

/// The machine keys this agent holds, by epoch. Secret.
#[derive(Default, Serialize, Deserialize)]
struct KeysFile {
    epochs: BTreeMap<u32, String>,
}

impl AgentFiles {
    /// `<instance dir>/agent/state.json`.
    pub(crate) fn state(&self) -> PathBuf {
        self.0.join("state.json")
    }

    /// `<instance dir>/agent-state.lock`: exclusive advisory lock serialising
    /// read-check-write and delete operations on `agent/state.json`. Lives
    /// beside `agent/` so `unenroll` never unlinks the locked inode and
    /// directory listings of `agent/` stay unchanged.
    ///
    /// **Lock ordering:** always acquire `InstanceLock` (`<instance dir>/lock`)
    /// *before* `agent-state.lock`, and never acquire `InstanceLock` while
    /// holding `agent-state.lock`. Every `lock_state` critical section is
    /// synchronous and drops the lock before returning.
    pub(crate) fn state_lock(&self) -> PathBuf {
        match self.0.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join("agent-state.lock"),
            _ => self.0.with_file_name("agent-state.lock"),
        }
    }

    /// Acquire the exclusive advisory lock guarding `agent/state.json`.
    ///
    /// Lock ordering: `InstanceLock` first, then `agent-state.lock`.
    pub(crate) fn lock_state(&self) -> Result<std::fs::File, String> {
        let path = self.state_lock();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let file = opts.open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        loop {
            match file.lock() {
                Ok(()) => return Ok(file),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }

    /// `<instance dir>/agent/machine-keys.json`.
    pub(crate) fn keys(&self) -> PathBuf {
        self.0.join("machine-keys.json")
    }

    /// Store machine-key epoch `epoch`.
    pub(crate) fn store_machine_key(&self, epoch: u32, key: &[u8]) -> Result<(), String> {
        let path = self.keys();
        let mut file: KeysFile = match std::fs::read(&path) {
            Ok(bytes) => {
                droppen_base::fsutil::check_private(&path)?;
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => KeysFile::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        file.epochs.insert(epoch, hex(key));
        let bytes = Zeroizing::new(serde_json::to_vec_pretty(&file).map_err(|e| e.to_string())?);
        droppen_base::fsutil::write_private_reporting_path(&path, &bytes)
    }

    /// Every machine-key epoch this agent holds (empty until a device delivered one).
    pub(crate) fn load_machine_keys(&self) -> Result<BTreeMap<u32, Zeroizing<[u8; 32]>>, String> {
        let path = self.keys();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        droppen_base::fsutil::check_private(&path)?;
        let file: KeysFile = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        file.epochs
            .iter()
            .map(|(epoch, key)| {
                let raw = Zeroizing::new(unhex(key).ok_or_else(|| format!("{}: a key that is not hex", path.display()))?);
                let key: [u8; 32] = raw
                    .as_slice()
                    .try_into()
                    .map_err(|_| format!("{}: a key that is not 32 bytes", path.display()))?;
                Ok((*epoch, Zeroizing::new(key)))
            })
            .collect()
    }

    /// Whether this instance has agent state (`agent/state.json`): enrollment
    /// state is per instance.
    pub fn has_state(&self) -> bool {
        self.state().exists()
    }
}

impl AgentState {
    /// The saved state, re-verified; `None` when this instance was never enrolled.
    pub fn load(files: &AgentFiles) -> Result<Option<Self>, String> {
        let path = files.state();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        droppen_base::fsutil::check_private(&path)?;
        let file: StateFile = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if file.version != VERSION {
            return Err(format!("{}: unsupported version {}", path.display(), file.version));
        }
        let bad = |what: &str| format!("{}: bad {what}", path.display());
        let fingerprint: [u8; 16] = unhex(&file.fingerprint)
            .and_then(|f| f.try_into().ok())
            .ok_or_else(|| bad("fingerprint"))?;
        let genesis = match &file.genesis {
            Some(g) => Some(unhex(g).and_then(|g| <[u8; 32]>::try_from(g).ok()).ok_or_else(|| bad("genesis pin"))?),
            None => None,
        };
        let root = TrustRoot {
            account_fingerprint: fingerprint,
            genesis_hash: genesis,
        };
        let mut clock = ChainClock::live(droppen_base::time::now_ms_u64(), file.live_from);
        clock.restore(file.first_seen.clone());
        let chain = if file.chain.is_empty() {
            None
        } else {
            let entries = file
                .chain
                .iter()
                .map(|e| {
                    unhex(e)
                        .ok_or_else(|| bad("chain entry"))
                        .and_then(|b| Entry::decode(&b).map_err(|e| format!("{}: {e}", path.display())))
                })
                .collect::<Result<Vec<_>, _>>()?;
            // Re-verified from genesis with the agent's own clock and pins.
            let chain = ChainState::verify_rooted(&entries, &root, &mut clock)
                .map_err(|e| format!("{}: the saved chain does not verify: {e}", path.display()))?;
            Some(chain)
        };
        let attestations = file
            .attestations
            .iter()
            .filter_map(|a| unhex(a).and_then(|b| Attestation::decode(&b).ok()))
            .map(|a| (a.device.clone(), a))
            .collect();
        let replay = file
            .replay
            .iter()
            .filter_map(|(d, e, x)| Some((d.clone(), unhex(e).and_then(|e| <[u8; 32]>::try_from(e).ok())?, *x)))
            .collect();
        // A file from before the record was kept: it is complete from now on.
        let (controllers_from, controllers_from_ms) = match file.controllers_from {
            Some(from) => (from, file.controllers_from_ms.unwrap_or(file.enrolled_ms)),
            None => (chain.as_ref().map_or(0, ChainState::seq), droppen_base::time::now_ms_u64()),
        };
        Ok(Some(Self {
            hub: file.hub,
            account: file.account,
            machine: file.machine,
            root,
            chain,
            clock,
            attestations,
            mk_epoch: file.mk_epoch,
            display_name: file.display_name,
            alarms: file.alarms,
            changes: file.changes,
            removed_ms: file.removed_ms,
            rotation: file.rotation,
            controllers: file.controllers,
            controllers_from,
            controllers_from_ms,
            live_from: file.live_from,
            replay,
            replay_complete: file.replay_complete,
            enrolled_ms: file.enrolled_ms,
            enroll_nonce: file.enroll_nonce,
            from_disk: true,
            sole_admins: Default::default(),
            #[cfg(test)]
            between_note_and_save: None,
        }))
    }

    fn matches_enrollment(&self, disk: &StateHeader) -> bool {
        if self.enroll_nonce.is_some() || disk.enroll_nonce.is_some() {
            disk.enroll_nonce == self.enroll_nonce && disk.account == self.account && disk.machine == self.machine
        } else {
            // Legacy state.json from before `enroll_nonce` existed.
            disk.account == self.account && disk.machine == self.machine && disk.enrolled_ms == self.enrolled_ms
        }
    }

    fn write_unlocked(&self, files: &AgentFiles) -> Result<(), String> {
        let file = StateFile {
            version: VERSION,
            hub: self.hub.clone(),
            account: self.account.clone(),
            machine: self.machine.clone(),
            fingerprint: hex(&self.root.account_fingerprint),
            genesis: self.root.genesis_hash.map(|g| hex(&g)),
            chain: self.chain.iter().flat_map(|c| c.entries().iter().map(|e| hex(&e.encode()))).collect(),
            first_seen: self.clock.first_seen().clone(),
            live_from: self.live_from,
            replay: self.replay.iter().map(|(d, e, x)| (d.clone(), hex(e), *x)).collect(),
            replay_complete: self.replay_complete,
            attestations: self.attestations.values().map(|a| hex(&a.encode())).collect(),
            mk_epoch: self.mk_epoch,
            enrolled_ms: self.enrolled_ms,
            display_name: self.display_name.clone(),
            alarms: self.alarms.clone(),
            changes: self.changes.clone(),
            removed_ms: self.removed_ms,
            controllers: self.controllers.clone(),
            controllers_from: Some(self.controllers_from),
            controllers_from_ms: Some(self.controllers_from_ms),
            rotation: self.rotation.clone(),
            enroll_nonce: self.enroll_nonce.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| e.to_string())?;
        droppen_base::fsutil::write_private_reporting_path(&files.state(), &bytes)
    }

    /// Write the state (0600, atomically) under [`AgentFiles::state_lock`],
    /// refusing to overwrite a different enrollment, roll back a longer chain,
    /// or resurrect a state file removed since this state was loaded.
    pub(crate) fn save_checked(&self, files: &AgentFiles) -> Result<(), SaveError> {
        let _lock = files.lock_state().map_err(SaveError::Io)?;
        let path = files.state();
        match std::fs::read(&path) {
            Ok(bytes) => {
                let disk: StateHeader = serde_json::from_slice(&bytes).map_err(|e| SaveError::Io(format!("{}: {e}", path.display())))?;
                if !self.matches_enrollment(&disk) {
                    return Err(SaveError::Stale(format!(
                        "{}: agent state on disk belongs to another enrollment (machine {}); refusing to overwrite with stale state for {}",
                        path.display(),
                        disk.machine,
                        self.machine
                    )));
                }
                let self_chain_len = self.chain.as_ref().map_or(0, |c| c.entries().len());
                if disk.chain.len() > self_chain_len {
                    return Err(SaveError::Stale(format!(
                        "{}: agent state on disk has a newer chain ({} entries vs {}); refusing to overwrite with stale state for {}",
                        path.display(),
                        disk.chain.len(),
                        self_chain_len,
                        self.machine
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.from_disk {
                    return Err(SaveError::Stale(format!(
                        "{}: agent state was removed on disk; refusing to write stale state for {}",
                        path.display(),
                        self.machine
                    )));
                }
            }
            Err(e) => return Err(SaveError::Io(format!("{}: {e}", path.display()))),
        }
        self.write_unlocked(files).map_err(SaveError::Io)
    }

    /// Persist a newly begun enrollment (`begin_enrollment`) under
    /// [`AgentFiles::state_lock`]: refuses if on-disk `state.json` is already
    /// confirmed (`enrolled()`), removes earlier enrollment leftovers under
    /// the same lock, and writes the new state atomically.
    pub(crate) fn save_new_enrollment(&self, files: &AgentFiles) -> Result<(), super::enroll::BeginError> {
        let _lock = files.lock_state().map_err(super::enroll::BeginError::Local)?;
        if let Some(existing) = AgentState::load(files).map_err(super::enroll::BeginError::Local)? {
            if existing.enrolled() {
                return Err(super::enroll::BeginError::Enrolled(format!(
                    "this instance is already enrolled as {} in account {} at {}.\n\
                     To enroll it again, stop its server and run `remote-hand-server agent unenroll` (a new device id is minted).",
                    existing.machine, existing.account, existing.hub
                )));
            }
        }
        files.forget_enrollment_leftovers().map_err(super::enroll::BeginError::Local)?;
        self.write_unlocked(files).map_err(super::enroll::BeginError::Local)
    }

    /// Write the state (0600, atomically), refusing stale overwrites.
    pub fn save(&self, files: &AgentFiles) -> Result<(), String> {
        self.save_checked(files).map_err(|e| e.to_string())
    }
}

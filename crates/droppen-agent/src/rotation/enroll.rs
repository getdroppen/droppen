//! Taking a renewed key ([`promote`]); a seed this device must never use again,
//! and adding it again under a fresh identity ([`re_enroll_fresh`]); and where
//! it stands with renewing ([`Status`]).

use super::*;

impl AgentFiles {
    /// Whether the seed in use is one this device must never use again
    /// ([`AgentFiles::seed_retired`]); `false` when there is none. The seed is
    /// read here, so that only the agent ever holds it.
    pub fn seed_in_use_retired(&self) -> Result<bool, String> {
        let current = match FileSeedStore::for_instance(self).load() {
            Ok(Some(seed)) => MachineIdentity::from_seed(&seed.seed),
            Ok(None) => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(self.seed_retired(&current))
    }

    /// Whether `identity` is a seed this device must never use again: one it
    /// archived ([`re_enroll_fresh`]), or one the chain it knows (`state.json`'s)
    /// renewed away to keys it holds in no staging, waiting or set aside
    /// ([`Verdict::Foreign`]). Never one the chain renewed to a key it staged —
    /// its own renewal, to be taken, not wiped — nor one whose
    /// renewal a staged seed that does not read may hold ([`Verdict::Unreadable`]).
    pub(crate) fn seed_retired(&self, identity: &MachineIdentity) -> bool {
        if self.seed_archived(identity) {
            return true;
        }
        let Ok(Some(st)) = AgentState::load(self) else { return false };
        matches!(self.stored_verdict(&st, identity), Verdict::Foreign { .. })
    }
}

impl AgentFiles {
    /// Whether `identity`'s seed is one [`re_enroll_fresh`] archived.
    pub(crate) fn seed_archived(&self, identity: &MachineIdentity) -> bool {
        let key = self.machine_key();
        let Some(Ok(entries)) = key.parent().map(std::fs::read_dir) else { return false };
        entries.filter_map(Result::ok).any(|e| {
            let name = e.file_name();
            name.to_str().is_some_and(|n| n.starts_with("machine-key.retired-") && n.ends_with(".json"))
                && FileSeedStore::at(e.path())
                    .load()
                    .ok()
                    .flatten()
                    .is_some_and(|s| MachineIdentity::from_seed(&s.seed).sign_public() == identity.sign_public())
        })
    }
}

/// The identity an enrollment signs up with (every path: `agent enroll`, the
/// local settings' sign-in): the seed in use — or, when it is one this
/// device must never use again ([`AgentFiles::seed_retired`]), a fresh one, the old
/// archived and its enrollment forgotten ([`re_enroll_fresh`]). A retired key
/// never joins again (the chain refuses it, `KEY_RETIRED`).
pub fn identity_for_enrolling(paths: &Paths) -> Result<MachineIdentity, String> {
    let files = AgentFiles::of(paths);
    if let Some(identity) = finish_re_enroll(paths)? {
        return Ok(identity);
    }
    if let Some(stored) = FileSeedStore::for_instance(&files).load()? {
        let current = MachineIdentity::from_seed(&stored.seed);
        if files.seed_retired(&current) {
            tracing::warn!("the identity key in use was replaced elsewhere (or archived): this enrollment uses a fresh one");
            return re_enroll_fresh(paths, now_ms_u64());
        }
    }
    super::load_or_create(paths).map(|(identity, _)| identity)
}

impl AgentFiles {
    /// `<instance dir>/agent/re-enroll-fresh.json`: [`re_enroll_fresh`] began and
    /// has not finished: whatever start comes next finishes it
    /// ([`finish_re_enroll`]).
    pub(super) fn re_enroll_marker(&self) -> std::path::PathBuf {
        self.machine_key().with_file_name("re-enroll-fresh.json")
    }
}

/// "Add this device again with a new identity" (§3.8 「只剩退役钥时」): for a
/// device left holding only a retired key, which no rule lets renew in
/// place. The link must be stopped first (`cloud::control::Control::re_enroll_fresh`).
///
/// Refused when this device's own chain renewed it to a key it staged
/// (waiting, or set aside as expired) — that is its own renewal, which it
/// takes; nothing is archived or forgotten — or when a staged key that does
/// not read may be the one.
///
/// Otherwise the seed in use is archived as `machine-key.retired-<ms>.json` —
/// kept, never loaded again — and the staged ones dropped; the old enrollment
/// is forgotten (the other devices' keys and copies, the machine keys, the
/// streams' store, `state.json` last); and a fresh seed is made: the instance
/// is back at "enter a registration code", and joins under a new id. A
/// marker is written first and removed last, so a crash anywhere in between
/// is finished at the next start ([`finish_re_enroll`]) — never the old seed
/// in use without its enrollment, never an enrollment without its seed.
///
/// It takes the whole [`Paths`] rather than [`AgentFiles`]: the other
/// devices' keys and copies are `aggregator/`'s, and the fresh seed is bound
/// to the instance identity ([`super::load_or_create`]).
pub fn re_enroll_fresh(paths: &Paths, now: u64) -> Result<MachineIdentity, String> {
    let files = AgentFiles::of(paths);
    if let Some(identity) = finish_re_enroll(paths)? {
        return Ok(identity);
    }
    let store = FileSeedStore::for_instance(&files);
    if let (Ok(Some(seed)), Ok(Some(st))) = (store.load(), AgentState::load(&files)) {
        match files.stored_verdict(&st, &MachineIdentity::from_seed(&seed.seed)) {
            Verdict::Renewed => {
                return Err(
                    "this device's own chain renewed it to an identity key it staged: it takes that key, and is not added again"
                        .into(),
                )
            }
            Verdict::Unreadable => {
                return Err(
                    "a staged identity key of this device does not read, and may be the one its chain renewed it to: put the file right first"
                        .into(),
                )
            }
            Verdict::Unchanged | Verdict::Foreign { .. } => {}
        }
    }
    let marker = files.re_enroll_marker();
    droppen_base::fsutil::write_private_reporting_path(&marker, b"{}")?;
    super::sync_dir(&marker);
    forget_for_a_fresh_identity(paths, now)
}

/// A [`re_enroll_fresh`] a crash interrupted, finished (at the link's start,
/// the control's, and before any sign-up): the new identity, or `None` when
/// none was interrupted.
pub fn finish_re_enroll(paths: &Paths) -> Result<Option<MachineIdentity>, String> {
    if !AgentFiles::of(paths).re_enroll_marker().exists() {
        return Ok(None);
    }
    tracing::warn!("adding this device again under a new identity was interrupted: finishing it");
    forget_for_a_fresh_identity(paths, now_ms_u64()).map(Some)
}

#[cfg(test)]
thread_local! {
    /// Tests: [`forget_for_a_fresh_identity`] stops right after archiving, as
    /// a crash there would.
    pub(super) static CRASH_AFTER_ARCHIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`re_enroll_fresh`]'s steps after its marker; each may run again.
fn forget_for_a_fresh_identity(paths: &Paths, now: u64) -> Result<MachineIdentity, String> {
    let files = AgentFiles::of(paths);
    let current = files.machine_key();
    if current.exists() {
        // Whatever seed is in place: the old one, or (a crash after the
        // fresh one was made) one never enrolled anywhere.
        let archived = files.free_archive(now);
        std::fs::rename(&current, &archived).map_err(|e| format!("{} → {}: {e}", current.display(), archived.display()))?;
        super::sync_dir(&current);
        tracing::warn!(archived = %archived.display(), "archived this device's retired identity key; it is never used again");
    }
    #[cfg(test)]
    if CRASH_AFTER_ARCHIVE.with(|c| c.replace(false)) {
        return Err("crashed after archiving (test)".into());
    }
    FileSeedStore::for_instance(&files).discard_all_staged()?;
    crate::aggregator::forget_all(paths)?;
    files.forget_enrollment()?;
    let (identity, created) = super::load_or_create(paths)?;
    if !created {
        return Err("a seed was in place after the old one was archived".into());
    }
    let marker = files.re_enroll_marker();
    std::fs::remove_file(&marker).map_err(|e| format!("{}: {e}", marker.display()))?;
    super::sync_dir(&marker);
    tracing::warn!(
        fingerprint = %super::fingerprint::machine_fingerprint(&identity),
        "made a fresh identity for this device: add it to the account again with a new registration code"
    );
    Ok(identity)
}

impl AgentFiles {
    /// Where [`re_enroll_fresh`] archives a retired seed:
    /// `<instance dir>/agent/machine-key.retired-<ms>.json`.
    pub(crate) fn archived_key(&self, now: u64) -> std::path::PathBuf {
        self.machine_key().with_file_name(format!("machine-key.retired-{now}.json"))
    }
}

impl AgentFiles {
    /// [`AgentFiles::archived_key`], or beside it when that is taken (an archive is
    /// never written over: it is what keeps its seed from being used again).
    fn free_archive(&self, now: u64) -> std::path::PathBuf {
        let first = self.archived_key(now);
        if !first.exists() {
            return first;
        }
        (1u32..)
            .map(|n| first.with_file_name(format!("machine-key.retired-{now}-{n}.json")))
            .find(|p| !p.exists())
            .unwrap_or(first)
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: what happens in [`promote`] between saving the state and
    /// renaming the staged seed into place.
    pub(in super::super) static BETWEEN_SAVE_AND_SWAP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Take the staged seed the chain names (see the module docs): only once
/// this device's own verified chain names exactly its keys, and only the key
/// that just signed in to the hub (`signed_in`). Renamed into place
/// atomically — the other stagings go — noted for the local settings, and
/// the link restarted with it.
pub(in super::super) fn promote(shared: &Arc<Shared>, signed_in: &MachineIdentity) -> Result<(), String> {
    let store = FileSeedStore::for_instance(&shared.files);
    let stagings = shared.files.staged_seeds(&shared.identity);
    let new = {
        let st = shared.state.lock().expect("agent state");
        let staged = named(&st, &stagings).ok_or("the device chain names none of the staged identity keys")?;
        if staged.identity().sign_public() != signed_in.sign_public() {
            return Err("the device chain names another staged identity key than the one that signed in".into());
        }
        staged.clone()
    };
    let previous = super::fingerprint::machine_fingerprint(&shared.identity);
    // The push keys follow the identity key: noted before the staged key is
    // moved into place, so a crash after it still renews them at the next
    // start.
    let push_renew = std::mem::replace(&mut shared.state.lock().expect("agent state").rotation.push_renew, true);
    // Saved before the staged key is moved into place, or nothing is moved:
    // the state on disk must hold the chain that names the new key before
    // that key is the one in use. Else, after an earlier
    // renewal, the next start reads a chain naming keys this device holds
    // nowhere any more, with a renewal on it, and takes its own renewal for
    // one made elsewhere. The staged seed is kept: the next sign-in with it
    // tries again.
    if let Err(error) = shared.try_save() {
        shared.state.lock().expect("agent state").rotation.push_renew = push_renew;
        return Err(format!("cannot save the agent state, so the renewed identity key is not taken yet: {error}"));
    }
    #[cfg(test)]
    if let Some(between) = BETWEEN_SAVE_AND_SWAP.with(|b| b.borrow_mut().take()) {
        between();
    }
    // Not renamed (the rename is the swap): the key in use stays, and so do
    // its push keys — not refused as being renewed, in memory and on disk.
    if let Err(error) = store.promote(&new.nonce) {
        shared.state.lock().expect("agent state").rotation.push_renew = push_renew;
        shared.save();
        return Err(error);
    }
    let new = new.identity();
    {
        let mut st = shared.state.lock().expect("agent state");
        st.rotation.renewed_ms = Some(now_ms_u64());
        st.rotation.previous_fingerprint = Some(previous.clone());
        st.rotation.foreign_ms = None;
        st.rotation.foreign_reason = None;
        st.rotation.unreadable_ms = None;
    }
    shared.save();
    {
        shared.rotation.lock().taken.clear();
    }
    tracing::warn!(
        %previous,
        fingerprint = %super::fingerprint::machine_fingerprint(&new),
        "renewed this device's identity key: restarting its link with it"
    );
    (shared.restart)();
    Ok(())
}

/// Where this device stands with renewing its identity key (`GET /api/cloud`
/// `link.rotation`, `droppen agent status`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// `idle`; `staged` (a new key waits for the renewal to commit);
    /// `renewed` (within the last day); `refused` (the hub refuses the key in
    /// use as renewed but showed no renewal: it retries, nothing else
    /// changes); `foreign` (its own chain gave its id keys it does not hold:
    /// the link stopped, and it may be added again under a new identity);
    /// `unreadable` (renewed, and a staged key it may have been renewed to
    /// does not read: the link stopped until the file is put right).
    pub state: String,
    /// The code to type on the admin device (`XXXX-XXXX`), while a
    /// high-assurance renewal waits.
    pub code: Option<String>,
    /// Until when the code is shown (ms).
    pub code_expires_ms: Option<u64>,
    /// When this device last took a renewed key (ms).
    pub renewed_ms: Option<u64>,
    /// The fingerprint it had before.
    pub previous_fingerprint: Option<String>,
    /// Why: `renewed_elsewhere` for `foreign`, `rotated` for `refused`,
    /// `staged_key_unreadable` for `unreadable`.
    pub reason: Option<String>,
}

impl AgentFiles {
    /// [`Status`] from this instance's files: the staged seed beside the key in
    /// use, and `st` (none when not enrolled). Reads only; nothing is made or
    /// forgotten here (another process — `agent status` — may call it).
    pub(crate) fn rotation_status(&self, st: Option<&AgentState>, now: u64) -> Status {
        let idle = || Status {
            state: "idle".into(),
            ..Status::default()
        };
        let Some(st) = st else { return idle() };
        if st.rotation.foreign_ms.is_some() {
            return Status {
                state: "foreign".into(),
                reason: st.rotation.foreign_reason.clone(),
                ..Status::default()
            };
        }
        if st.rotation.unreadable_ms.is_some() {
            return Status {
                state: "unreadable".into(),
                reason: Some(UNREADABLE_REASON.into()),
                ..Status::default()
            };
        }
        if st.rotation.refused_ms.is_some() {
            return Status {
                state: "refused".into(),
                reason: Some(REFUSED_ROTATED.into()),
                ..Status::default()
            };
        }
        let store = FileSeedStore::for_instance(self);
        let seed = store.load().ok().flatten();
        if let Some(seed) = seed {
            let current = MachineIdentity::from_seed(&seed.seed);
            // This instance's stagings, not the key in use, that a renewal may
            // still take (not expired, or named by the chain).
            let stagings: Vec<StagedSeed> = store
                .stagings()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.uuid == seed.uuid && s.identity().sign_public() != current.sign_public())
                .collect();
            let named = named(st, &stagings).map(|s| s.nonce);
            // Only one the hub took (or the chain names): one it never answered
            // is kept in case, not shown — nor its code.
            let waiting: Vec<&StagedSeed> = stagings
                .iter()
                .filter(|s| (s.accepted_ms.is_some() && now <= expiry(s)) || Some(s.nonce) == named)
                .collect();
            if !waiting.is_empty() {
                // The code of the newest high-assurance renewal, for ten minutes.
                let code = waiting
                    .iter()
                    .filter(|s| s.assurance == Assurance::OnDevice && now < s.created_ms.saturating_add(CODE_FOR_MS))
                    .max_by_key(|s| s.created_ms)
                    .map(|s| {
                        (
                            chain::rotate_sas(&proof(&st.account, &st.machine, s, &current, &s.identity())),
                            s.created_ms.saturating_add(CODE_FOR_MS),
                        )
                    });
                return Status {
                    state: "staged".into(),
                    code_expires_ms: code.as_ref().map(|(_, until)| *until),
                    code: code.map(|(code, _)| code),
                    ..Status::default()
                };
            }
        }
        match st.rotation.renewed_ms {
            Some(at) if now.saturating_sub(at) < RENEWED_SHOWN_MS => Status {
                state: "renewed".into(),
                renewed_ms: Some(at),
                previous_fingerprint: st.rotation.previous_fingerprint.clone(),
                ..Status::default()
            },
            _ => idle(),
        }
    }
}

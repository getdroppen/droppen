//! ACP session lifecycle: starting, sending, queued message actions, permission
//! replies, archiving and unarchiving, and cold-start driver attachment.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_acp::conn;
use droppen_acp::launch::StartedAcp;
use droppen_acp::option_cache::Offered;
use droppen_acp::runtime::Transcript;
use droppen_acp::store::{archive_file, unarchive_file};
use droppen_provider::common::{new_uuid, session_workdir, QueueOutcome};
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, Placement, SendOptions, Sent, SpawnGate, SpawnPermit, StalePicks};
use droppen_sessions::Source;
use tokio::sync::mpsc;

use crate::agents::{AcpAgent, AcpAgentRegistry};
use crate::driver::{Delivery, Driver, Handle, Message, State};
use crate::picks::{check_options, has_cold_picks, message, ColdPickOutcome, Offer};
use crate::sessions::{read_header, store as acp_store, Record, Translator};
use crate::spawn;
use crate::{AcpRuns, Open, Recorded, Starting};

/// Per-session serializer and invalidation tracker for offline ACP transcript
/// operations (`permission_picked`, `archive_acp`, and `unarchive_acp`).
///
/// Lock ordering: always acquire `SpawnGate` (when needed) before any
/// per-session [`OfflineTicket::lock`], and never hold the inner map mutex
/// across `.await`.
#[derive(Default)]
pub(crate) struct OfflinePermissions {
    inner: Arc<Mutex<OfflinePermissionsInner>>,
}

#[derive(Default)]
struct OfflinePermissionsInner {
    next_seq: u64,
    sessions: HashMap<String, SessionOfflineState>,
}

struct SessionOfflineState {
    op_lock: Arc<tokio::sync::Mutex<()>>,
    seq: u64,
    active: usize,
}

/// Reservation for one offline transcript operation on a session.
/// Dropping it decrements the active counter and prunes idle map entries.
pub(crate) struct OfflineTicket {
    inner: Arc<Mutex<OfflinePermissionsInner>>,
    id: String,
    op_lock: Arc<tokio::sync::Mutex<()>>,
    seq: u64,
}

impl OfflinePermissions {
    /// Issue a new ticket for session `id`, advancing its sequence number so
    /// any earlier queued offline permission write for `id` becomes stale.
    pub(crate) fn begin(&self, id: &str) -> OfflineTicket {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_seq = inner.next_seq.wrapping_add(1);
        let seq = inner.next_seq;
        let state = inner.sessions.entry(id.to_owned()).or_insert_with(|| SessionOfflineState {
            op_lock: Arc::new(tokio::sync::Mutex::new(())),
            seq,
            active: 0,
        });
        state.seq = seq;
        state.active += 1;
        let op_lock = state.op_lock.clone();
        OfflineTicket {
            inner: self.inner.clone(),
            id: id.to_owned(),
            op_lock,
            seq,
        }
    }
}

impl OfflineTicket {
    fn id(&self) -> &str {
        &self.id
    }

    async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.op_lock.lock().await
    }

    /// Whether no newer permission pick, archive, or unarchive has been issued
    /// for this session since this ticket was created.
    fn is_current(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.sessions.get(&self.id).is_some_and(|state| state.seq == self.seq)
    }
}

impl Drop for OfflineTicket {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = inner.sessions.get_mut(&self.id) {
            state.active = state.active.saturating_sub(1);
            if state.active == 0 {
                inner.sessions.remove(&self.id);
            }
        }
    }
}

/// Test-only one-shot synchronization gates for offline permission race tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct OfflineTestHooks {
    pause_start: Mutex<Option<PauseGate>>,
    pause_open: Mutex<Option<PauseGate>>,
    archive_wait: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[cfg(test)]
struct PauseGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
    done: tokio::sync::oneshot::Sender<()>,
}

#[cfg(test)]
pub(crate) struct PauseControl {
    pub(crate) entered: tokio::sync::oneshot::Receiver<()>,
    pub(crate) release: tokio::sync::oneshot::Sender<()>,
    pub(crate) done: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(test)]
pub(crate) struct DoneOnDrop(Option<tokio::sync::oneshot::Sender<()>>);

#[cfg(test)]
impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
impl PauseGate {
    fn pair() -> (Self, PauseControl) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        (
            Self {
                entered: entered_tx,
                release: release_rx,
                done: done_tx,
            },
            PauseControl {
                entered: entered_rx,
                release: release_tx,
                done: done_rx,
            },
        )
    }

    async fn wait(self) -> DoneOnDrop {
        let _ = self.entered.send(());
        let _ = self.release.await;
        DoneOnDrop(Some(self.done))
    }
}

#[cfg(test)]
impl OfflineTestHooks {
    pub(crate) fn pause_next_start(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self.pause_start.lock().expect("pause_start poisoned") = Some(gate);
        control
    }

    pub(crate) fn pause_next_open(&self) -> PauseControl {
        let (gate, control) = PauseGate::pair();
        *self.pause_open.lock().expect("pause_open poisoned") = Some(gate);
        control
    }

    pub(crate) fn watch_next_archive_wait(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        *self.archive_wait.lock().expect("archive_wait poisoned") = Some(tx);
        rx
    }

    pub(crate) async fn wait_start(&self) -> Option<DoneOnDrop> {
        let gate = self.pause_start.lock().expect("pause_start poisoned").take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    async fn wait_open(&self) -> Option<DoneOnDrop> {
        let gate = self.pause_open.lock().expect("pause_open poisoned").take();
        match gate {
            Some(gate) => Some(gate.wait().await),
            None => None,
        }
    }

    fn notify_archive_wait(&self) {
        let tx = self.archive_wait.lock().expect("archive_wait poisoned").take();
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
    }
}

impl AcpRuns {
    /// Start a new session on the configured agent `agent` in `cwd`, with its
    /// first message; this server's id for it is returned.
    ///
    /// The spawn gate, which every Claude, Codex and ACP send takes, is held to
    /// read the agent and put the session's handle in the map with the message
    /// on its way, and not while the agent starts or the driver takes the
    /// message: a slow agent, or one that never answers, holds up no other
    /// send.
    pub(crate) async fn acp_start(
        self: &Arc<Self>,
        gate: &SpawnGate,
        agent: &str,
        cwd: &str,
        text: &str,
        options: &SendOptions,
    ) -> Result<String, InjectError> {
        let message = message(text, options);
        let _ = self.learn_offer(agent, None, &message, None).await?;
        // The agent is read under the gate, which its removal holds too
        // ([`AcpRuns::remove_acp_agent`]).
        let mut permit = gate.permit().await;
        let agent = AcpAgentRegistry::of(&self.host.paths)
            .get(agent)
            .ok_or_else(|| InjectError::message(format!("no ACP agent \"{agent}\" is configured; add it in Settings")))?;
        check_options(&agent, options)?;
        // Checked before anything starts, against what the agent last offered:
        // a refused pick must not leave a new, empty session behind.
        let last = self.offered(&agent.id);
        let known = last.is_some();
        let Offered {
            options: offered,
            available_models: available,
            modes,
            ..
        } = last.unwrap_or_default();
        let offer = Offer {
            agent: &agent,
            offered: &offered,
            available_models: &available,
            modes: modes.as_ref(),
            known,
        };
        self.check_picks(offer, &message)?;
        let name = agent.name.clone();
        let id = new_uuid();
        let (starting, delivery) = self.acp_starting(&agent, &id, message);
        #[cfg(test)]
        self.host.step("agent placeholder", Source::Acp, Some(&id));
        permit.ungate();
        let open = self.acp_open(&permit, &agent, &id, None, Some(cwd), &[]).await?;
        self.acp_attach(starting, agent, &id, open);
        delivery.taken(&name).await?;
        Ok(id)
    }

    /// Hand a message to the session `id`, starting its own agent if needed:
    /// the one its transcript is kept under, whatever else is configured now.
    /// Under the gate as [`AcpRuns::acp_start`] is.
    ///
    /// A session its agent reopens is reopened on a task of its own
    /// ([`AcpRuns::acp_reopen`]): reloading it can take longer than the
    /// request waits, and one given up on leaves the reopen going, with the
    /// message on its way.
    pub(crate) async fn acp_send(self: &Arc<Self>, gate: &SpawnGate, id: &str, text: &str, options: &SendOptions) -> Result<Sent, InjectError> {
        let (agent_id, file) = acp_store(&self.host.paths)
            .locate_agent(id)
            .await
            .ok_or_else(|| InjectError::message("ACP session not found"))?;
        let base_message = message(text, options);
        let apply_stored = self
            .learn_offer(&agent_id, Some(id), &base_message, Some((&options.picks, options.chat)))
            .await?;
        for attempt in 0..5 {
            let mut message = base_message.clone();
            let mut permit = gate.permit().await;
            let agent = AcpAgentRegistry::of(&self.host.paths)
                .get(&agent_id)
                .ok_or_else(|| InjectError::message(crate::agents::removed(&agent_id)))?;
            check_options(&agent, options)?;
            let current = self.acp_handle(id).filter(Handle::alive);
            // Its configuration changed while it had work: that work ends on the
            // process it started on, and nothing more is given to it. One with
            // nothing left is on its way out, and a new one is started.
            if current.as_ref().is_some_and(|handle| handle.retiring() && handle.busy()) {
                return Err(InjectError::message(format!(
                    "{} restarts with its new settings after this turn; send again then",
                    agent.name
                )));
            }
            let running = current.filter(Handle::takes_messages);
            // Checked before anything starts, against the session's own options
            // when a process runs it that knows them, and what the agent last
            // offered otherwise — a process still starting has none yet; a model's
            // own ladder is the agent's either way.
            let last = self.offered(&agent.id);
            let (offered, available, modes, known) = match running.as_ref().filter(|handle| handle.knows_options()) {
                Some(handle) => {
                    let own = handle.available_models();
                    let available = if own.is_empty() {
                        last.map(|last| last.available_models).unwrap_or_default()
                    } else {
                        own
                    };
                    (handle.options(), available, handle.modes(), true)
                }
                None => {
                    let known = last.is_some();
                    let last = last.unwrap_or_default();
                    (last.options, last.available_models, last.modes, known)
                }
            };
            let offer = Offer {
                agent: &agent,
                offered: &offered,
                available_models: &available,
                modes: modes.as_ref(),
                known,
            };
            let name = agent.name.clone();
            if let Some(handle) = running {
                self.check_picks(offer, &message)?;
                let delivery = handle.deliver(message, options.placement());
                permit.ungate();
                match (delivery.taken_raw().await, handle.failure()) {
                    (Ok(sent), _) => return Ok(sent),
                    // It went to a process that could not be started: what
                    // stopped that stops this message too, and a start of its
                    // own would only end the same way.
                    (Err(_), Some(error)) => return Err(error),
                    (Err(_), None)
                        if attempt < 4
                            && !self
                                .acp_handle(id)
                                .is_some_and(|cur| cur.shares(&handle.shared()) && !cur.leaving() && !cur.retiring()) =>
                    {
                        // R3-B: Warm driver retired cleanly on idle before
                        // receiving this message (including mid-`leave_if_idle`
                        // before Step 3 removes the handle, or when a sibling
                        // send already replaced it); yield briefly if still
                        // removing its handle, then retry.
                        if self.acp_handle(id).is_some_and(|cur| cur.shares(&handle.shared()) && cur.leaving()) {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        continue;
                    }
                    (Err(_), None) => {
                        return Err(InjectError::message(format!("{name} exited before it took the message")));
                    }
                }
            }
            // Cold reopen: restore persisted picks (including explicitly stored
            // Turbo and advertised dangerous modes), validating each against
            // the target model's own ladder and surfacing any skipped pick as a
            // user-visible transcript notice (#770 N7).
            let mut outcome = ColdPickOutcome::default();
            if apply_stored {
                outcome = offer.apply_cold_picks(&options.picks, options.chat, &mut message);
            } else {
                // Probe failed on a stored-only send: surface a notice for the
                // unverified stored picks and start with the agent's defaults.
                if has_cold_picks(&options.picks, options.chat) {
                    outcome.notices.push(format!(
                        "Could not verify saved settings for {} on resume; starting with the agent's defaults.",
                        agent.name
                    ));
                }
            }
            self.check_picks(offer, &message)?;
            let (starting, delivery) = self.acp_starting(&agent, id, message);
            #[cfg(test)]
            self.host.step("agent placeholder", Source::Acp, Some(id));
            // Not this request's to end: an agent that reloads a session
            // replays its whole history first, and a request given up on that
            // took the agent with it would end every retry the same way, at
            // the same point. The placeholder keeps a second start away
            // meanwhile, and takes the messages sent to the session.
            let handle = starting.handle.clone();
            let stale = outcome.stale(&options.picks);
            tokio::spawn(self.clone().acp_reopen(permit.detach(), starting, agent, file, outcome.notices, stale));
            return delivery.taken(&name).await.map_err(|exited| handle.failure().unwrap_or(exited));
        }
        Err(InjectError::message("ACP agent exited before it took the message"))
    }

    /// Put the handle of the session `id`, whose agent is about to start, in
    /// the map, with `message` on its way to it: the session reads as starting
    /// meanwhile, with its last turn as the handle it replaces left it, and
    /// its feed and the list are told at once rather than at their next poll.
    /// Under the spawn gate.
    fn acp_starting(self: &Arc<Self>, agent: &AcpAgent, id: &str, message: Message) -> (Starting, Delivery) {
        let (tx, rx) = mpsc::unbounded_channel();
        let key = self.host.key_of(Source::Acp, id);
        let mut servers = self.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
        let handle = Handle::new(tx, &agent.id, servers.get(&key));
        // The first message of a process about to start: nothing is queued
        // ahead of it, and nothing is in flight to stop.
        let delivery = handle.deliver(message, Placement::default());
        let replaced = servers.insert(key, handle.clone());
        drop(servers);
        self.host.announce(Source::Acp, id);
        let starting = Starting {
            runs: self.clone(),
            id: id.to_string(),
            handle,
            rx: Some(rx),
            replaced,
        };
        (starting, delivery)
    }

    pub(crate) async fn acp_queue_action(&self, id: &str, qid: &str, steer: bool) -> QueueOutcome {
        match self.acp_handle(id).filter(Handle::alive) {
            Some(handle) => handle.queue_action(qid, steer).await,
            None => QueueOutcome::NoResident,
        }
    }

    pub(crate) async fn acp_respond_permission(&self, id: &str, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        match self.acp_handle(id).filter(Handle::alive) {
            Some(handle) => handle.respond_permission(request_id, reply, by).await,
            None => PermissionOutcome::NoResident,
        }
    }

    /// Put an ACP session away: its transcript leaves the list, and the
    /// agent's own record of it is left alone. A session of an agent that was
    /// removed can be put away too.
    ///
    /// Refused while a turn is running or a message is waiting, as the other
    /// archives are: the user is told rather than the work being dropped.
    pub(crate) async fn archive_acp(&self, gate: &SpawnGate, id: &str) -> Result<(), String> {
        let (agent_id, from) = acp_store(&self.host.paths)
            .locate_agent(id)
            .await
            .ok_or_else(|| "cannot archive the ACP session: it is gone".to_string())?;
        let name = AcpAgentRegistry::of(&self.host.paths)
            .get(&agent_id)
            .map_or(agent_id.clone(), |agent| agent.name);
        let busy = || format!("{name} is running or has queued messages; stop it and clear the queue before archiving");
        // The stop is asked for under the gate and waited for outside it, as a
        // send is; the move is made under it again, with nothing running.
        let permit = gate.permit().await;
        let stopping = match self.acp_handle(id).filter(Handle::alive) {
            Some(handle) if handle.busy() => return Err(busy()),
            Some(handle) => handle.request_stop(),
            None => None,
        };
        drop(permit);
        #[cfg(test)]
        self.host.step("agent stopping", Source::Acp, Some(id));
        if let Some(stopping) = stopping {
            // No answer: the driver is gone, which is stopped too.
            if !stopping.await.unwrap_or(true) {
                return Err(busy());
            }
        }
        let _permit = gate.permit().await;
        if self.acp_handle(id).is_some_and(|handle| handle.alive()) {
            // A message started it again meanwhile.
            return Err(busy());
        }
        // Advance the session sequence and serialize behind any in-flight
        // offline permission write before clearing dangerous mode and moving
        // the transcript. Queued-but-unstarted writes observe the newer
        // sequence and exit without touching disk.
        let offline_ticket = self.offline_permissions.begin(id);
        #[cfg(test)]
        self.offline_test_hooks.notify_archive_wait();
        let _offline_guard = offline_ticket.lock().await;
        self.acp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.host.key_of(Source::Acp, id));
        self.mcp_noticed.clear(id);
        // M5: archiving clears dangerous permission modes (Turbo, `yolo`, etc.)
        // from both the transcript and stored composer picks while preserving
        // safe selections (`plan`, `accept-edits`, `default`, `model`, `effort`).
        self.clear_offline_dangerous_permission_at(&from).await;
        if let Some(picks) = self.host.picks.get() {
            picks.clear_permission(Source::Acp, id);
        }
        let moved = from.with_file_name("archived").join(format!("{id}.jsonl"));
        archive_file(&from, &moved)
            .await
            .map_err(|error| format!("cannot archive the ACP session: {error}"))?;
        Ok(())
    }

    /// Restore an archived ACP transcript back into its agent directory so it
    /// returns to the active session list.
    pub(crate) async fn unarchive_acp(&self, gate: &SpawnGate, id: &str) -> Result<(), String> {
        let _permit = gate.permit().await;
        let offline_ticket = self.offline_permissions.begin(id);
        let _offline_guard = offline_ticket.lock().await;
        let transcripts = acp_store(&self.host.paths);
        let (agent_id, archived_file) = transcripts
            .locate_agent_archived(id)
            .await
            .ok_or_else(|| "ACP session is not archived".to_string())?;
        let dest = transcripts.dir().join(&agent_id).join(format!("{id}.jsonl"));
        if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
            return Err("ACP session is already active".to_string());
        }
        unarchive_file(&archived_file, &dest)
            .await
            .map_err(|error| format!("cannot unarchive the ACP session: {error}"))?;
        Ok(())
    }

    /// Clear a dangerous permission mode (`turbo`, `yolo`, etc.) from an
    /// archived ACP transcript while preserving safe permission selections.
    async fn clear_offline_dangerous_permission_at(&self, file: &Path) -> bool {
        let Some(choice) = crate::sessions::read_cli_choice(file).await else {
            return false;
        };
        if !choice
            .permission
            .0
            .as_deref()
            .is_some_and(droppen_provider::models::is_dangerous_permission)
        {
            return false;
        }
        self.record_offline_permission_change_at(file, None).await
    }

    /// If session `id`'s transcript currently records a different permission
    /// mode while no process is running, append an updated `config` record so
    /// the UI reflects the change immediately.
    #[cfg(test)]
    pub(super) async fn record_offline_permission_change(&self, id: &str, next_permission: Option<&str>) {
        let ticket = self.offline_permissions.begin(id);
        self.apply_offline_permission_change(ticket, next_permission).await;
    }

    /// Apply a queued offline permission change under `ticket`'s per-session
    /// lock, skipping stale writes superseded by a newer pick, an archive or
    /// unarchive, a live process, or an updated stored preference.
    pub(super) async fn apply_offline_permission_change(&self, ticket: OfflineTicket, next_permission: Option<&str>) {
        let changed = {
            let _guard = ticket.lock().await;
            if !ticket.is_current() {
                return;
            }
            let id = ticket.id();
            if self.acp_handle(id).is_some_and(|handle| handle.alive()) {
                return;
            }
            if let (Some(expected), Some(picks)) = (next_permission, self.host.picks.get()) {
                if picks
                    .current_permission(Source::Acp, id)
                    .is_some_and(|stored| stored.as_deref() != Some(expected))
                {
                    return;
                }
            }
            let Some((_, file)) = acp_store(&self.host.paths).locate_agent(id).await else {
                return;
            };
            self.record_offline_permission_change_at(&file, next_permission).await
        };
        if changed {
            self.host.poke_feed(Source::Acp, ticket.id());
        }
    }

    async fn record_offline_permission_change_at(&self, file: &Path, next_permission: Option<&str>) -> bool {
        let Some(choice) = crate::sessions::read_cli_choice(file).await else {
            return false;
        };
        let prev = choice.permission.0.as_deref();
        if prev == next_permission {
            return false;
        }
        #[cfg(test)]
        let _done = self.offline_test_hooks.wait_open().await;
        let Ok(mut transcript) = Transcript::open_existing(file).await else {
            return false;
        };
        transcript
            .append(&[Record::Config {
                model: choice.model.0.as_deref(),
                effort: choice.effort.0.as_deref(),
                permission: next_permission,
            }
            .stamped()])
            .await;
        true
    }

    /// Reopen the session `starting` holds a place for, recorded in `file`,
    /// where it ran (`session/load`), and give it its driver; `notices` say
    /// what the saved picks it reopens with left out, and `stale` is those
    /// picks as they were read, cleared once it is open if still stored so.
    /// On a task of its own, under a permit that no longer holds the gate
    /// ([`AcpRuns::acp_send`]). A reopen that fails says why on the
    /// placeholder before dropping it, so that each message waiting for it is
    /// told ([`Handle::fail`]); one that panics says that it stopped.
    async fn acp_reopen(
        self: Arc<Self>,
        permit: SpawnPermit<'static>,
        starting: Starting,
        agent: AcpAgent,
        file: PathBuf,
        notices: Vec<String>,
        stale: StalePicks,
    ) {
        // Dropped before `starting` should this unwind, so the placeholder
        // says what became of it before its messages go.
        let unwinding = Unwinding {
            handle: Some(starting.handle.clone()),
            name: agent.name.clone(),
        };
        let id = starting.id.clone();
        // Written by this server when the session was created; a header
        // without the agent's id is from before this server minted its own,
        // when the two were the same.
        let header = read_header(&file).await.unwrap_or_default();
        let recorded = Recorded {
            file,
            agent_session: header.agent_session_id.unwrap_or_else(|| id.clone()),
            cwd: header.cwd,
        };
        match self.acp_open(&permit, &agent, &id, Some(recorded), None, &notices).await {
            Ok(open) => {
                if !stale.is_empty() {
                    if let Some(picks) = self.host.picks.get() {
                        picks.clear_stale_picks(Source::Acp, &id, &stale);
                    }
                }
                self.acp_attach(starting, agent, &id, open);
                unwinding.attached();
            }
            // Said first: `starting`, dropped after it, drops the messages.
            Err(error) => starting.handle.fail(error),
        }
    }

    /// Start `agent` for the session `id` and open it: a new one in `cwd`, or
    /// the `recorded` one, reopened where it ran with `session/load`. Not under
    /// the spawn gate: this is what can take as long as [`crate::START_TIMEOUT`].
    async fn acp_open(
        &self,
        permit: &SpawnPermit<'_>,
        agent: &AcpAgent,
        id: &str,
        recorded: Option<Recorded>,
        cwd: Option<&str>,
        notices: &[String],
    ) -> Result<Open, InjectError> {
        // A session that exists ran somewhere; that is where it is reopened,
        // whatever directory the request names.
        let workdir = session_workdir(&self.host.paths, recorded.as_ref().and_then(|recorded| recorded.cwd.as_deref()).or(cwd));
        let reopen = recorded.as_ref().map(|recorded| recorded.agent_session.as_str());
        let (started, opened) = self.start_and_open(permit, agent, id, &workdir, reopen).await?;
        let file = match recorded {
            Some(recorded) => recorded.file,
            None => {
                // A new session's options say what a fresh one starts on — the
                // defaults the composer offers. A reopened one's say what *it*
                // was switched to, which is nobody else's default.
                self.remember_acp_options(&agent.id, &opened.options, &opened.available_models, opened.modes.as_ref());
                let dir = acp_store(&self.host.paths)
                    .agent_dir(&agent.id)
                    .ok_or_else(|| InjectError::Internal(format!("unusable agent id {}", agent.id)))?;
                tokio::fs::create_dir_all(&dir)
                    .await
                    .map_err(|error| InjectError::Internal(error.to_string()))?;
                dir.join(format!("{id}.jsonl"))
            }
        };

        let fresh = tokio::fs::metadata(&file).await.map(|metadata| metadata.len() == 0).unwrap_or(true);
        let mut transcript = Transcript::open(&file).await.map_err(|error| InjectError::Internal(error.to_string()))?;
        if fresh {
            transcript
                .append(&[Record::Session {
                    id,
                    agent: &agent.id,
                    agent_session_id: &opened.id,
                    cwd: &workdir.to_string_lossy(),
                }
                .stamped()])
                .await;
        }
        // The agent's own history, for a transcript this server does not have:
        // the session is one the agent kept and this server lost, or never
        // wrote down.
        transcript.append_replay_if_empty(&opened.replay).await;
        let mut said = Vec::new();
        for notice in notices {
            let clean = self.redact_acp(agent, notice);
            said.push(Record::Notice { message: &clean }.stamped());
        }
        if let Some(notice) = self.mcp_notices(id, &opened.dropped) {
            said.push(Record::McpNotice(&notice).stamped());
        }
        transcript.append(&said).await;
        Ok(Open {
            agent_session: opened.id,
            started,
            transcript,
            options: opened.options,
            available_models: opened.available_models,
            modes: opened.modes,
            workdir,
            lease: opened.lease,
        })
    }

    /// Start `agent` for the session `id`, and open it: a new one in `workdir`,
    /// or `reopen`, reloaded.
    async fn start_and_open(
        &self,
        permit: &SpawnPermit<'_>,
        agent: &AcpAgent,
        id: &str,
        workdir: &Path,
        reopen: Option<&str>,
    ) -> Result<(StartedAcp, conn::Opened), InjectError> {
        let started = spawn::start(agent, workdir, &self.host.paths, permit).await?;
        #[cfg(test)]
        self.host.step("agent started", Source::Acp, Some(id));
        let request = self.open_request(id, agent, workdir, reopen).await;
        let restart = || spawn::start(agent, workdir, &self.host.paths, permit);
        self.open_in(agent, started, request, restart).await
    }

    /// Give the session `id`'s started agent its driver, on the handle
    /// `starting` put in the map. The messages on their way are in its channel
    /// already, so the driver takes them first; one whose agent was edited
    /// meanwhile is retiring, and ends once it has run them.
    pub(super) fn acp_attach(self: &Arc<Self>, mut starting: Starting, agent: AcpAgent, id: &str, open: Open) {
        let rx = starting.rx.take().expect("a session is attached once");
        let (in_flight, retire) = starting.handle.counters();
        let Open {
            agent_session,
            started: StartedAcp {
                process,
                stderr,
                client,
                conn,
            },
            transcript,
            options,
            available_models,
            modes,
            workdir,
            lease,
        } = open;
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        client.attach_permissions(perm_tx);
        let driver = Driver {
            runs: self.clone(),
            agent,
            id: id.to_string(),
            agent_session,
            process,
            conn,
            client,
            stderr,
            transcript,
            translator: Translator::default(),
            state: State::opened(options, modes, starting.handle.injection()).with_models(available_models),
            shared: starting.handle.shared(),
            rx,
            perm_rx,
            pending_permissions: droppen_acp::permissions::PermissionQueue::default(),
            in_flight,
            retire,
            interrupted: false,
            interrupt_since: None,
            recorded_choice: None,
            workdir,
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(false),
            mcp_lease: lease,
            mcp_refresh: starting.handle.mcp_refresh(),
        };
        tokio::spawn(driver.run());
    }
}

/// Tells the messages waiting for a reopen that it stopped, should the reopen
/// unwind before the session's driver has them ([`AcpRuns::acp_reopen`]): as
/// a reopen that fails does, so that each of them is told the same.
struct Unwinding {
    handle: Option<Handle>,
    name: String,
}

impl Unwinding {
    /// The driver has the messages: nothing is left to tell.
    fn attached(mut self) {
        self.handle = None;
    }
}

impl Drop for Unwinding {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.fail(InjectError::Internal(format!("the start of {} stopped unexpectedly", self.name)));
        }
    }
}

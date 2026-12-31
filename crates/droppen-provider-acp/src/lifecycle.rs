//! ACP session lifecycle: starting, sending, queued message actions, permission
//! replies, archiving and unarchiving, and cold-start driver attachment.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use droppen_acp::conn;
use droppen_acp::launch::StartedAcp;
use droppen_acp::option_cache::Offered;
use droppen_acp::runtime::Transcript;
use droppen_acp::store::{archive_file, is_same_hard_linked_file, unarchive_file};
use droppen_provider::common::{new_uuid, session_workdir, QueueOutcome};
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, Placement, SendOptions, Sent, SpawnGate, SpawnPermit, StalePicks};
use droppen_sessions::Source;
use tokio::sync::mpsc;

use crate::agents::{AcpAgent, AcpAgentRegistry};
use crate::driver::{Delivery, Driver, Handle, Message, State};
use crate::picks::{check_options, has_cold_picks, message, ColdPickOutcome, Offer};
use crate::sessions::{read_header, store as acp_store, Record, Translator};
mod offline;

pub(crate) use offline::{OfflinePermissions, OfflineTicket};
#[cfg(test)]
pub(crate) use offline::{OfflineTestHooks, PauseControl};

use crate::spawn;
use crate::{AcpRuns, Open, Recorded, Starting};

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
        self.acp_attach(starting, agent, &id, open, None);
        delivery.taken(&name).await?;
        Ok(id)
    }

    /// Locate the active transcript for ACP session `id`, returning a clear
    /// archived refusal when the session has been moved into `archived/`.
    async fn locate_active_acp(&self, id: &str) -> Result<(String, PathBuf), InjectError> {
        let transcripts = acp_store(&self.host.paths);
        if let Some(found) = transcripts.locate_agent(id).await {
            return Ok(found);
        }
        if transcripts.locate_agent_archived(id).await.is_some() {
            return Err(InjectError::message("ACP session is archived; unarchive it before sending a message"));
        }
        Err(InjectError::message("ACP session not found"))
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
        let (agent_id, _) = self.locate_active_acp(id).await?;
        let base_message = message(text, options);
        let apply_stored = self
            .learn_offer(&agent_id, Some(id), &base_message, Some((&options.picks, options.chat)))
            .await?;
        #[cfg(test)]
        let _send_before_gate_done = self.offline_test_hooks.wait_send_before_gate().await;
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
            // Re-verify under the spawn gate that the transcript is still
            // active (and not archived while `learn_offer` ran or between
            // retries) before inserting a placeholder and spawning `acp_reopen`.
            let (_, file) = self.locate_active_acp(id).await?;
            let outcome = Self::resolve_cold_picks(offer, apply_stored, options, &mut message);
            self.check_picks(offer, &message)?;
            let cold_qid = message.id.clone();
            self.host.pending().record(&cold_qid, Source::Acp, id, &message.text);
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
            tokio::spawn(self.clone().acp_reopen(permit.detach(), starting, agent, file, outcome.notices, stale, cold_qid));
            return delivery.taken(&name).await.map_err(|exited| handle.failure().unwrap_or(exited));
        }
        Err(InjectError::message("ACP agent exited before it took the message"))
    }

    /// Resolve stored composer picks for a cold ACP reopen, surfacing notices
    /// when saved picks cannot be verified or must be skipped.
    fn resolve_cold_picks(offer: Offer<'_>, apply_stored: bool, options: &SendOptions, message: &mut Message) -> ColdPickOutcome {
        if apply_stored {
            return offer.apply_cold_picks(&options.picks, options.chat, message);
        }
        let mut outcome = ColdPickOutcome::default();
        if has_cold_picks(&options.picks, options.chat) {
            outcome.notices.push(format!(
                "Could not verify saved settings for {} on resume; starting with the agent's defaults.",
                offer.agent.name
            ));
        }
        outcome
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
        // Serialize behind any in-flight offline permission write before
        // clearing dangerous mode and moving the transcript so a write in
        // progress finishes first and any dangerous mode it wrote is cleared.
        let offline_ticket = self.offline_permissions.begin(id);
        #[cfg(test)]
        self.offline_test_hooks.notify_archive_wait();
        let _offline_guard = offline_ticket.lock().await;
        let moved = from.with_file_name("archived").join(format!("{id}.jsonl"));
        match tokio::fs::try_exists(&from).await {
            Ok(true) => {}
            Ok(false) => return Err("cannot archive the ACP session: it is gone".to_string()),
            Err(error) => return Err(format!("cannot archive the ACP session: {error}")),
        }
        match tokio::fs::try_exists(&moved).await {
            Ok(true) if !is_same_hard_linked_file(&from, &moved).await => {
                return Err("cannot archive the ACP session: an archived transcript for this session already exists".to_string());
            }
            Ok(_) => {}
            Err(error) => return Err(format!("cannot archive the ACP session: {error}")),
        }
        self.acp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.host.key_of(Source::Acp, id));
        self.mcp_noticed.clear(id);
        // Archiving clears dangerous permission modes (Turbo, `yolo`, etc.)
        // from both the transcript and stored composer picks while preserving
        // safe selections (`plan`, `accept-edits`, `default`, `model`, `effort`).
        Transcript::clear_dangerous_permission(&from).await;
        if let Some(picks) = self.host.picks.get() {
            picks.clear_permission(Source::Acp, id);
        }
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
        match tokio::fs::try_exists(&dest).await {
            Ok(true) if !is_same_hard_linked_file(&archived_file, &dest).await => {
                return Err("ACP session is already active".to_string());
            }
            Ok(_) => {}
            Err(error) => return Err(format!("cannot unarchive the ACP session: {error}")),
        }
        // Clear any dangerous permission from the archived transcript (including
        // legacy archives) and stored picks before moving the file back to active,
        // so a refused unarchive never drops an active session's pick and a new
        // pick made immediately after unarchive is preserved.
        Transcript::clear_dangerous_permission(&archived_file).await;
        if let Some(picks) = self.host.picks.get() {
            picks.clear_permission(Source::Acp, id);
        }
        unarchive_file(&archived_file, &dest).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                "ACP session is already active".to_string()
            } else {
                format!("cannot unarchive the ACP session: {error}")
            }
        })?;
        Ok(())
    }

    /// Apply a queued offline permission change under `ticket`'s per-session
    /// lock, skipping stale writes when a process is now running or the stored
    /// permission preference no longer matches `permission`.
    pub(super) async fn apply_offline_permission_change(&self, ticket: OfflineTicket, permission: &str) {
        let changed = {
            let _guard = ticket.lock().await;
            let id = ticket.id();
            if self.acp_handle(id).is_some_and(|handle| handle.alive()) {
                return;
            }
            if self
                .host
                .picks
                .get()
                .is_some_and(|picks| !picks.matches_permission(Source::Acp, id, permission))
            {
                return;
            }
            let Some((_, file)) = acp_store(&self.host.paths).locate_agent(id).await else {
                return;
            };
            self.record_offline_permission_change_at(&file, Some(permission)).await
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
        let _done_open = self.offline_test_hooks.wait_open().await;
        let Ok(mut transcript) = Transcript::open_existing(file).await else {
            return false;
        };
        #[cfg(test)]
        let _done_append = self.offline_test_hooks.wait_append().await;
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
        cold_qid: String,
    ) {
        // Dropped before `starting` should this unwind, so the placeholder
        // says what became of it before its messages go.
        let unwinding = Unwinding {
            handle: Some(starting.handle.clone()),
            name: agent.name.clone(),
        };
        let id = starting.id.clone();
        if let Err(error) = tokio::fs::metadata(&file).await.map_err(Self::recorded_transcript_error) {
            self.host.note_receipt(Source::Acp, &id, &cold_qid, droppen_sessions::delivery::ReceiptStatus::Failed);
            starting.handle.fail(error);
            unwinding.attached();
            return;
        }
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
                self.acp_attach(starting, agent, &id, open, Some(cold_qid));
                unwinding.attached();
            }
            // Said first: `starting`, dropped after it, drops the messages.
            Err(error) => {
                self.host.note_receipt(Source::Acp, &id, &cold_qid, droppen_sessions::delivery::ReceiptStatus::Failed);
                starting.handle.fail(error);
            }
        }
    }

    fn recorded_transcript_error(error: std::io::Error) -> InjectError {
        if error.kind() == std::io::ErrorKind::NotFound {
            InjectError::message("ACP session transcript is missing")
        } else {
            InjectError::Internal(error.to_string())
        }
    }

    async fn open_recorded_transcript(&self, file: &Path) -> Result<(bool, Transcript), InjectError> {
        #[cfg(test)]
        let _reopen_transcript_done = self.offline_test_hooks.wait_reopen_before_transcript().await;
        let metadata = tokio::fs::metadata(file).await.map_err(Self::recorded_transcript_error)?;
        let transcript = Transcript::open_existing(file).await.map_err(Self::recorded_transcript_error)?;
        Ok((metadata.len() == 0, transcript))
    }

    async fn open_new_transcript(&self, agent: &AcpAgent, id: &str) -> Result<(bool, Transcript), InjectError> {
        let dir = acp_store(&self.host.paths)
            .agent_dir(&agent.id)
            .ok_or_else(|| InjectError::Internal(format!("unusable agent id {}", agent.id)))?;
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|error| InjectError::Internal(error.to_string()))?;
        let file = dir.join(format!("{id}.jsonl"));
        let fresh = tokio::fs::metadata(&file).await.map(|metadata| metadata.len() == 0).unwrap_or(true);
        let transcript = Transcript::open(&file)
            .await
            .map_err(|error| InjectError::Internal(error.to_string()))?;
        Ok((fresh, transcript))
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
        let opened_transcript = match recorded {
            Some(recorded) => self.open_recorded_transcript(&recorded.file).await,
            None => {
                // A new session's options say what a fresh one starts on — the
                // defaults the composer offers. A reopened one's say what *it*
                // was switched to, which is nobody else's default.
                self.remember_acp_options(&agent.id, &opened.options, &opened.available_models, opened.modes.as_ref());
                self.open_new_transcript(agent, id).await
            }
        };
        let (fresh, mut transcript) = match opened_transcript {
            Ok(pair) => pair,
            Err(error) => {
                started.end().await;
                return Err(error);
            }
        };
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
    pub(super) fn acp_attach(self: &Arc<Self>, mut starting: Starting, agent: AcpAgent, id: &str, open: Open, cold_qid: Option<String>) {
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
            cold_qid,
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

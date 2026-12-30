//! Adopting a resident this server did not start: [`ClaudeCodeRuns::attached`] and the backlog it inherits from the journal.

use super::*;

impl ClaudeCodeRuns {
    /// Take over a resident this server did not start.
    ///
    /// The other half of [`ClaudeCodeRuns::start_resident`], for a boot that
    /// found a live `claude` in the journal. Everything the driver needs is
    /// rebuilt from what survived: the link from the shim socket, the settings
    /// from the record, the session's state from the replay the attach triggers.
    ///
    /// The claim is the caller's to have taken — adoption takes it before
    /// dialling, because a socket that does not answer still leaves a process
    /// running that nobody else may talk to.
    pub(crate) fn attached(self: &Arc<Self>, record: &runs::RunRecord<ClaudeRun>, sidecars: Sidecars, link: Link, lease: SessionLease) {
        // A record from before the fingerprint was written down says *unknown*,
        // and is carried through as unknown rather than as the default. The
        // default is "no flags at all", which is a real and very specific
        // description — one that nothing but a flagless message fits — so
        // reading it out of a record that says nothing is not caution, it is a
        // wrong answer that then throws the session's whole backlog away. See
        // [`Fingerprint::accepted_by`] for what unknown does instead, and
        // [`Driver::take_settings`] for how long it lasts.
        let live = record.payload.fingerprint.clone();
        let Inherited { delivered_ahead, queue } = inherited_queue(&record.session_id, &record.payload.queued, live.as_ref());
        let outstanding = delivered_ahead.len() + queue.len();
        // The ones that did not survive are the tail past the kept prefix: a
        // client that named one is told it failed rather than left waiting.
        for lost in record.payload.queued.iter().skip(outstanding) {
            self.host
                .note_receipt(Source::Claude, &record.session_id, &lost.id, ReceiptStatus::Failed);
        }
        let shared = Arc::new(Mutex::new(ResidentState {
            // Not `Working`, whatever the replay is about to say: nothing may be
            // written to the process until an `init` has gone past, and until
            // then this is a launch like any other.
            phase: Phase::Starting,
            stalled: false,
            queued: outstanding,
            queued_messages: delivered_ahead
                .iter()
                .map(|pending| pending.preview(true))
                .chain(queue.iter().map(|pending| pending.preview(false)))
                .collect(),
            background: 0,
            tasks: Vec::new(),
            awaiting_background: false,
            turn_started_at: Some(iso8601(SystemTime::now())),
            question: None,
            permission: None,
            model: live.as_ref().and_then(Fingerprint::running_name).map(str::to_owned),
            turbo: None,
            permission_mode: live.as_ref().and_then(|live| live.running_permission(None)),
            requested_permission_mode: live.as_ref().and_then(Fingerprint::requested_permission),
            scheduled: Some(0),
        }));
        let (tx, rx) = mpsc::unbounded_channel();
        self.residents.lock().expect("residents poisoned").insert(
            record.session_id.clone(),
            Handle {
                tx: tx.clone(),
                shared: shared.clone(),
            },
        );
        // Published here rather than left to the driver, for the reason
        // [`InjectionRegistry::adopt_all`] runs before the listener at all: the
        // first request after a restart must not be told that a session with a
        // turn in flight has nothing running. What the replay says is a round
        // trip to a shim away, and the composer would be open for all of it. So
        // the pessimistic half goes in now and the driver corrects it — the same
        // bargain [`ClaudeCodeRuns::start_resident`] makes for a cold CLI.
        if record.payload.turn_at.is_some() || outstanding > 0 {
            self.host
                .publish_run(Source::Claude, &record.session_id, running_turn(&record.session_id));
        }
        // A shim that has written nothing has nothing to replay, which is the
        // everyday shape of a resident spawned and restarted-past before it said
        // a word. Such a driver starts live, exactly like a fresh spawn.
        let replaying = link.total() > 0;
        let archived_at_attach = crate::sessions::claude::archive::is_claude_archived(&self.host.paths, &record.session_id);
        let is_chat = live.as_ref().is_some_and(|fp| fp.chat);
        let (mcp_lease, mcp_refresh) = if archived_at_attach {
            (None, false)
        } else {
            self.rehydrate_claude_mcp_lease(&record.session_id, sidecars.id(), is_chat)
        };
        let driver = Driver {
            runs: self.clone(),
            id: record.session_id.clone(),
            cwd: record.cwd.as_deref().map(PathBuf::from),
            started_at_wall: scheduled::parse_rfc3339_system_time(&record.started_at),
            sidecars,
            link,
            record: record.run_id.clone(),
            live,
            // Learnt again from the replayed `init`, which is the process'
            // own word; the journal does not keep it.
            cli_permission: None,
            switch: PermissionSwitch::default(),
            recipe: None,
            tx,
            rx,
            shared,
            lease,
            queue,
            delivered_ahead,
            absorb: AbsorbWatch::default(),
            turn: None,
            ready: false,
            heard: Instant::now(),
            replaying,
            replay_open: false,
            replay_marked: false,
            // What the last server knew and the shim could not: whether a prompt
            // had gone in and not yet been answered.
            pending_turn: record.payload.turn_at,
            idle_since: None,
            seq: 0,
            fatal: None,
            background: BackgroundTasks::default(),
            scheduled: ScheduledTasks::default(),
            awaiting_background: false,
            awaiting_since: None,
            deaths: VecDeque::new(),
            rung: 0,
            recovering: false,
            retiring: false,
            retire_reason: None,
            retire_stage: RetireStage::None,
            retire_deadline: None,
            retire_permit: None,
            boot_retire_waiter: None,
            // Adopted processes may already own turn-spawned children from before
            // the server restarted; never treat them as startup children (N3).
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(true),
            retire_cleanup: droppen_provider::ArchiveCleanup::default(),
            retire_child_targets: Vec::new(),
            retire_claude_pid: 0,
            parked_deliveries: Vec::new(),
            retire_waiters: Vec::new(),
            archived_at_attach,
            limit_hint: limits::HintSlot::default(),
            ahead_noted: None,
            // A queue held after a limit stays held across the restart: the
            // alternative is a pump that feeds it straight to the account that
            // refused, and a second decision about the same limit.
            hold: record.payload.hold.clone(),
            asked: Vec::new(),
            pending_permissions: Vec::new(),
            replay_asked: Vec::new(),
            replay_permissions: Vec::new(),
            replay_declines: Vec::new(),
            replay_gapped: false,
            // Empty, whatever the process is in the middle of: see the module
            // docs of `drafts` for why the replay does not rebuild it.
            draft: self.draft_writer(&record.session_id),
            phase_moved: std::sync::atomic::AtomicBool::new(false),
            pending_slash_model: None,
            mcp_lease,
            mcp_refresh,
        };
        // Backfill missing `model`/`effort`/safe `permission` for pre-upgrade
        // residents adopted from `runs.payload.fingerprint`.
        driver.backfill_live_picks();
        tracing::info!(
            session = %record.session_id,
            pid = record.cli_pid,
            shim = ?record.shim,
            turn = ?record.payload.turn_at,
            queued = outstanding,
            steered = driver.delivered_ahead.len(),
            "re-attached to a resident claude that outlived the last server"
        );
        tokio::spawn(driver.run());
    }
}

/// The backlog an attach inherits, split by whether claude already has it.
pub(super) struct Inherited {
    /// Written to the running process' stdin before the last server stopped,
    /// and still sitting in its buffer.
    pub(super) delivered_ahead: VecDeque<Pending>,
    /// Never written anywhere.
    pub(super) queue: VecDeque<Pending>,
}

/// The messages an adopted resident may still be given, out of the ones the
/// record says were waiting.
///
/// Every message this server did not accept itself arrives without an
/// environment — the journal cannot hold one — so the only process it can be
/// delivered to is the one already running. That makes the fingerprint the whole
/// test, and it is applied as a *prefix*: the queue is answered in order, so a
/// message the running process cannot take blocks everything behind it whether
/// it is dropped or kept, and keeping it would only mean a driver that can
/// neither deliver nor restart, waiting for ever.
///
/// # Why a steered message is not simply re-queued
///
/// An attach re-attaches to the *same process*, through the shim socket the
/// journal names. A message that was steered into it went into that process'
/// stdin, and stdin is the process': it survives this server restarting, and
/// the CLI will run it when the turn in front of it ends. Putting it back in
/// the queue would therefore deliver it twice — the exact failure
/// [`Driver::recover`] refuses for a turn that was in flight, for the same
/// reason: the side effects of a prompt run once are not undone by running it
/// again.
///
/// So it goes back where it was, and the only thing that ever re-delivers it is
/// the death of the process holding it — see [`Driver::requeue_delivered`],
/// which runs against a pipe that is provably closed.
///
/// # A `live` nobody wrote down
///
/// Then nothing is vetoed. These messages were accepted by the server that
/// started the process, against the fingerprint it knew and this one does not,
/// and re-judging them with *less* information than the decision was first made
/// with can only be wrong more often. The queue is kept whole and the first
/// message to bring a recipe says what the process is.
pub(super) fn inherited_queue(session: &str, queued: &[Queued], live: Option<&Fingerprint>) -> Inherited {
    let mut inherited = Inherited {
        delivered_ahead: VecDeque::new(),
        queue: VecDeque::new(),
    };
    for (index, message) in queued.iter().enumerate() {
        // …with one exception: a message that differs from the running process
        // in its login alone. That is what an account rotation leaves behind
        // when the server restarts while its continuation waits for background
        // work — the continuation and everything retargeted behind it name the
        // new account — and it is kept for the pump to rebuild a recipe for,
        // from the session's binding. One that does not match the binding is
        // failed out loud there, as before. See [`Driver::recipe_for_binding`].
        let kept_for_rebinding = live.is_some_and(|live| message.fingerprint.fits_but_for_login(live));
        if !message.fingerprint.accepted_by(live) && !kept_for_rebinding {
            tracing::warn!(
                session = %session,
                dropped = queued.len() - index,
                "a message waiting for settings this server cannot reproduce did not survive the restart"
            );
            break;
        }
        let pending = Pending {
            // A record from before the queue was addressable has no id, and a
            // message with no id is one no route could ever name. Minting one
            // keeps the message and gives it a handle.
            id: if message.id.is_empty() { new_uuid() } else { message.id.clone() },
            text: message.text.clone(),
            images: message.images.clone(),
            files: message.files.clone(),
            fingerprint: message.fingerprint.clone(),
            recipe: None,
            rotation_attempt: message.rotation_attempt,
            continuation: message.continuation.clone(),
            // Pre-upgrade journalled continuations lack `inherited_permission`;
            // treat any row carrying `continuation` as inherited as well.
            inherited_permission: message.inherited_permission || message.continuation.is_some(),
        };
        if message.steered {
            inherited.delivered_ahead.push_back(pending);
        } else {
            inherited.queue.push_back(pending);
        }
    }
    inherited
}

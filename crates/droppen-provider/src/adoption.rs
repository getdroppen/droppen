//! What becomes of the runs the previous server left behind: re-attached
//! through their shim, watched by pid, or buried; how such a run is stopped
//! and how its end is written, without signalling a stranger's process; and
//! how a signal is named to the user.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppen_base::procs;
use droppen_base::time::iso8601;
use droppen_sessions::{InjectionRunState, Source};

use crate::host::{InjectionRegistry, ProviderRuns, RunEntry, RunHost, RunState};
use crate::{gate, permissions, questions, runs, shim};

#[cfg(doc)]
use crate::registry::ProviderRegistry;

/// How often an adopted run's pid is probed.
///
/// An adopted run has no `Child` handle to `wait()` on — the process that
/// forked it is gone, and the orphan was reparented to pid 1, which is what
/// reaps it. `kill(pid, 0)` turning `ESRCH` is therefore the only completion
/// signal available, and polling is the only way to read it. Two seconds is
/// well inside what a human reads as "the composer unblocked when it
/// finished", and costs one syscall per live run.
const ADOPTED_POLL: Duration = Duration::from_secs(2);
/// What an adopted run whose CLI was cut short is told.
const RESTART_NOTE: &str = "server restarted during this run";

/// What one boot's adoption pass found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Adopted {
    /// Runs whose CLI is still working, now tracked again.
    pub recovered: usize,
    /// Records whose CLI is gone, cleaned up.
    pub finished: usize,
    /// Records left for a later boot, because another instance holds the
    /// session right now. Pathological, and logged when non-zero.
    pub deferred: usize,
}

impl Adopted {
    /// Whether the pass found nothing at all, which is the ordinary case: a
    /// server that stopped with no run in flight leaves nothing to adopt.
    pub fn is_empty(&self) -> bool {
        self.recovered == 0 && self.finished == 0 && self.deferred == 0
    }
}

/// Conservative fallback filenames inside `<instance>/mcp-configs/` for a
/// journal record whose provider is not registered in this binary.
fn fallback_mcp_config_names(record: &runs::RunRecord) -> Vec<String> {
    let prefix = record.source.as_str();
    let mut names = Vec::new();
    if let Some(shim) = record.shim.as_deref() {
        names.push(format!("{prefix}-{shim}.json"));
    }
    names.push(format!("{prefix}-{}.json", record.session_id));
    names
}

/// What became of one resident record on the way through adoption.
enum Reattached {
    /// Its stdio is back and a driver has it.
    Driving,
    /// The process is alive but unreachable; the claim comes back out to be
    /// held by a pid watcher instead.
    Watching(gate::SessionLease),
    /// There was nothing left to attach to.
    Buried,
}

impl InjectionRegistry {
    /// Re-attach to every run the previous server left behind.
    ///
    /// Must run **after** the instance flock and **before** the listener: a
    /// `GET /api/sessions/...` answered from a half-scanned `runs.json` would
    /// report a live run as absent and unblock the composer, which is the exact
    /// double-spawn this whole mechanism exists to prevent. It is gated on
    /// ownership for the same reason terminal adoption is — a test's throwaway
    /// server runs in-process, and must not claim a real one's runs.
    ///
    /// `by_source` is each source's provider's runs, as the provider registry
    /// holds them ([`ProviderRegistry::adopt_all`]): each run goes to the
    /// provider of the source it names.
    pub(crate) async fn adopt_all(self: &Arc<Self>, gate: &gate::SpawnGate, by_source: &BTreeMap<Source, Arc<dyn ProviderRuns>>) -> Adopted {
        let mut report = Adopted::default();
        // Its claims need no gate because it runs once, before the server
        // listens: no send can race it.
        let Some(boot) = gate.boot() else {
            tracing::warn!("adoption runs once per server; not adopting again");
            return report;
        };
        // Snapshot candidate filenames in `<instance>/mcp-configs/` *before*
        // spawning or re-attaching any drivers, so files created concurrently
        // during adoption (for example by an account-rotation respawn) are
        // never swept as orphans.
        let pre_adoption_mcp_files = self.snapshot_mcp_config_candidates();
        // Per-run MCP config filenames that belong to live/adopted/deferred
        // runs and must survive the startup orphan sweep below.
        let mut live_mcp_files = std::collections::HashSet::<String>::new();
        for record in self.host.journal.read() {
            // Each run is its own CLI's provider's to take back. One whose part
            // that provider cannot read is one this version cannot read, and is
            // left where it is. One of a source no provider is registered for
            // has no one to take it back at all: this server was put together
            // without it.
            let Some(runs) = by_source.get(&record.source).cloned() else {
                tracing::error!(session = %record.session_id, source = %record.source, "no provider is registered for this run's source; that run will not be adopted");
                live_mcp_files.extend(fallback_mcp_config_names(&record));
                continue;
            };
            if !runs.readable(&record) {
                tracing::warn!(session = %record.session_id, source = %record.source, "a run record cannot be read; that run will not be adopted");
                live_mcp_files.extend(runs.mcp_config_names(&record));
                continue;
            }
            if !procs::is_same_process(record.cli_pid, record.pid_token.as_deref()) {
                if runs.holds_state(&record) {
                    runs.dead(record);
                } else {
                    self.bury(&*runs, &record, &boot).await;
                }
                report.finished += 1;
                continue;
            }
            // The dead server's claim died with its descriptor, so this
            // normally succeeds. It failing means some *other* live server is
            // running against the same session — which can only happen if this
            // instance died and another took the session over while it was
            // down. Adopting on top of that would be a second tracker for one
            // session, so the record is left for a later boot instead: the pid
            // check above is what stops it lingering for ever.
            let claim = match boot.claim(record.source, &record.session_id) {
                Ok(claim) => claim,
                Err(gate::ClaimError::Busy { holder }) => {
                    tracing::warn!(
                        session = %record.session_id,
                        source = %record.source,
                        pid = record.cli_pid,
                        ?holder,
                        "another server is already running this session; not adopting"
                    );
                    live_mcp_files.extend(runs.mcp_config_names(&record));
                    report.deferred += 1;
                    continue;
                }
                Err(gate::ClaimError::Io(error)) => {
                    tracing::warn!(%error, session = %record.session_id, "cannot claim a session to adopt it");
                    live_mcp_files.extend(runs.mcp_config_names(&record));
                    report.deferred += 1;
                    continue;
                }
            };
            #[cfg(any(test, feature = "test-support"))]
            self.host.step("adoption claimed", record.source, Some(&record.session_id));
            // A resident is *re-attached to*, not watched: the shim held the
            // process' stdio open across the restart, so this server gets the
            // conversation back rather than just the knowledge that a pid
            // exists. A `codex exec` child has no such thing and is watched.
            if record.resident || runs.holds_state(&record) {
                match self.clone().reattach(&runs, &record, claim, &boot).await {
                    Reattached::Driving => {
                        live_mcp_files.extend(runs.mcp_config_names(&record));
                        report.recovered += 1;
                    }
                    Reattached::Watching(claim) => {
                        live_mcp_files.extend(runs.mcp_config_names(&record));
                        self.clone().resume(runs, record, claim);
                        report.recovered += 1;
                    }
                    Reattached::Buried => report.finished += 1,
                }
                continue;
            }
            live_mcp_files.extend(runs.mcp_config_names(&record));
            self.clone().resume(runs, record, claim);
            report.recovered += 1;
        }
        // A question can only be answered into the turn that asked it, and that
        // turn is a process: one that did not come back with its session can
        // never take the answer. Those are expired here, once every survivor is
        // in the map, and stay answerable as an ordinary message. A survivor's
        // own questions are its driver's to settle when its replay ends.
        let held: std::collections::HashSet<String> = by_source.values().flat_map(|runs| runs.question_holders()).collect();
        let expired = self.host.questions.expire_unheld(&held, questions::now_ms());
        if expired > 0 {
            tracing::info!(
                expired,
                "questions whose process did not survive the restart can no longer be answered in their turn"
            );
        }
        let perm_held: std::collections::HashSet<String> = by_source.values().flat_map(|runs| runs.permission_holders()).collect();
        let cancelled_permissions = self.host.permissions.cancel_unheld(&perm_held, permissions::now_ms());
        if cancelled_permissions > 0 {
            tracing::info!(
                cancelled = cancelled_permissions,
                "permission prompts whose process did not survive the restart were cancelled"
            );
        }
        let swept = self.sweep_orphan_mcp_configs(&pre_adoption_mcp_files, &live_mcp_files);
        if swept > 0 {
            tracing::info!(removed = swept, "swept orphaned MCP config files on startup");
        }
        crate::pending::recover(&self.host, by_source).await;
        report
    }

    /// Snapshot managed `.json` and crash-left `.tmp` filenames currently in
    /// `<instance>/mcp-configs/` before adoption starts.
    pub(crate) fn snapshot_mcp_config_candidates(&self) -> Vec<String> {
        let dir = self.instance.mcp_configs();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let is_managed_json = name.ends_with(".json");
            let is_managed_tmp = name.starts_with('.') && name.ends_with(".tmp");
            if is_managed_json || is_managed_tmp {
                candidates.push(name.to_string());
            }
        }
        candidates
    }

    /// Delete any leftover `.json` or crash-left `.tmp` files from the
    /// pre-adoption snapshot that do not belong to a live/adopted run.
    pub(crate) fn sweep_orphan_mcp_configs(&self, candidates: &[String], live: &std::collections::HashSet<String>) -> usize {
        let dir = self.instance.mcp_configs();
        let mut removed = 0;
        for name in candidates {
            if !live.contains(name.as_str()) && std::fs::remove_file(dir.join(name)).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// Get a resident's stdio back, or work out why that is not possible.
    ///
    /// The three answers are the three states a shim can be in when its server
    /// comes back, and each is a different amount of bad news:
    ///
    /// * the socket answers and claude is alive → the session is *driveable*
    ///   again, exactly as if this server had started it;
    /// * the socket is gone or will not talk, but the pid is still there → the
    ///   process is running and unreachable. The claim is kept and the pid is
    ///   watched, because the one thing that must not happen is a second claude
    ///   against a transcript the first is still writing;
    /// * the shim is minding a corpse, or the pid went while we were asking →
    ///   there is nothing to attach to, and the record is buried.
    async fn reattach(
        self: Arc<Self>,
        runs: &Arc<dyn ProviderRuns>,
        record: &runs::RunRecord,
        claim: gate::SessionLease,
        boot: &gate::Boot<'_>,
    ) -> Reattached {
        let Some(shim_id) = record.shim.as_deref() else {
            // A resident record with no shim named cannot be dialled at all.
            // Only reachable from a record written by a server old enough to
            // predate the field, which is to say never in practice.
            tracing::warn!(session = %record.session_id, "a resident record names no shim; watching its pid instead");
            return Reattached::Watching(claim);
        };
        let sidecars = shim::Sidecars::new(self.host.shim_dir.clone(), shim_id);
        match shim::attach(&sidecars).await {
            Ok(link) => {
                runs.clone().attach(record.clone(), sidecars, link, claim);
                Reattached::Driving
            }
            // A tombstone, or a pid that went during the handshake. The process
            // is over; what is left is to say how it ended, which the shim wrote
            // down before it closed the stream.
            Err(shim::LinkError::Corpse(why)) => {
                tracing::info!(session = %record.session_id, %why, "the resident named by this record is already dead");
                drop(claim);
                self.bury_resident(&**runs, record, &sidecars, boot).await;
                Reattached::Buried
            }
            Err(error) => {
                if !procs::is_same_process(record.cli_pid, record.pid_token.as_deref()) {
                    tracing::info!(session = %record.session_id, %error, "the resident named by this record has gone");
                    drop(claim);
                    self.bury_resident(&**runs, record, &sidecars, boot).await;
                    return Reattached::Buried;
                }
                // The socket is unreachable and the process is not. Everything
                // the shim was for is lost — the turn's end, its output, the
                // ability to send anything at all — but the session stays
                // claimed, which is the half that must not wait: an untracked
                // resident reads as a session with nothing in flight, so the
                // composer opens and the next message starts a second claude
                // against the transcript the first one is still writing.
                tracing::warn!(
                    session = %record.session_id,
                    pid = record.cli_pid,
                    shim = %shim_id,
                    %error,
                    "cannot re-attach to a resident that is still running; holding its session and watching the pid"
                );
                Reattached::Watching(claim)
            }
        }
    }

    /// Clean up after a resident that did not survive, tombstone and all.
    ///
    /// The generic [`InjectionRegistry::bury`] asks the transcript whether the
    /// turn was cut short, because for a `--print` child that is the only
    /// evidence there is. A resident leaves better: the shim's job on the way
    /// out is to write down how claude ended, and that note is worth more than
    /// an inference — so it is used where it exists and the sidecars are swept
    /// up behind it.
    async fn bury_resident(&self, runs: &dyn ProviderRuns, record: &runs::RunRecord, sidecars: &shim::Sidecars, boot: &gate::Boot<'_>) {
        if runs.holds_state(record) {
            runs.dead(record.clone());
            return;
        }
        if let Some(exit) = sidecars.read_tombstone() {
            tracing::info!(session = %record.session_id, ?exit, "the resident's shim recorded how it ended");
        }
        self.bury(runs, record, boot).await;
        let _ = std::fs::remove_file(sidecars.exit());
        let _ = std::fs::remove_file(sidecars.stderr());
    }

    /// Put an inherited run back in the map and start watching its pid.
    pub(crate) fn resume(self: Arc<Self>, runs: Arc<dyn ProviderRuns>, record: runs::RunRecord, claim: gate::SessionLease) {
        let (finished_tx, _) = tokio::sync::watch::channel(false);
        let run = Arc::new(RunEntry {
            state: Mutex::new(RunState {
                state: InjectionRunState::Running,
                error: None,
                interrupted: false,
                // The original timestamp, so an adopted run does not claim to
                // have started when the server restarted.
                started_at: record.started_at.clone(),
                finished_at: None,
                pid: Some(record.cli_pid),
                // Carried out of the record so that every later signal can make
                // the same check adoption just made, rather than trusting a
                // number whose meaning expires the moment the CLI exits.
                pid_token: record.pid_token.clone(),
                // The pipes died with the process that opened them. There is no
                // way to recover what was already written, and no way to read
                // what comes next: the CLI's stdout now goes nowhere.
                // The old clock is unrecoverable — `Instant` has no meaning
                // across processes — so the run is given a full idle grace
                // period from now. Erring towards patience: killing a healthy
                // run is worse than noticing a stuck one late.
                last_progress: Instant::now(),
                idle_killed: false,
                current_id: record.session_id.clone(),
                run_id: record.run_id.clone(),
                lock: Some(claim),
            }),
            finished: finished_tx,
        });
        self.host
            .runs
            .lock()
            .expect("injections poisoned")
            .insert(self.host.key_of(record.source, &record.session_id), run.clone());
        tracing::info!(
            session = %record.session_id,
            source = %record.source,
            pid = record.cli_pid,
            "adopted a run that outlived the last server"
        );
        tokio::spawn(watch_adopted(run, record, self, runs));
    }

    /// Deal with a record whose CLI is gone.
    ///
    /// The record's mere presence says the run had not finished when the last
    /// server wrote the file, but not how it ended: the CLI may have run to
    /// completion after the server died, or been killed along with it. Only the
    /// transcript can tell the two apart, so that is what is asked — and only
    /// when it says the turn was cut short does anything surface, because a
    /// spurious failure on every restart would be worse than silence.
    async fn bury(&self, runs: &dyn ProviderRuns, record: &runs::RunRecord, boot: &gate::Boot<'_>) {
        self.host.journal.remove(&record.run_id);
        // Taken and immediately dropped: a lock file whose run is over is
        // debris, and leaving it would keep the session claimed by nobody.
        boot.sweep(record.source, &record.session_id);
        #[cfg(any(test, feature = "test-support"))]
        self.host.step("buried", record.source, Some(&record.session_id));
        if !runs.was_cut_short(record).await {
            tracing::info!(session = %record.session_id, "a run finished while the server was down");
            return;
        }

        let key = self.host.key_of(record.source, &record.session_id);
        {
            let runs = self.host.runs.lock().expect("injections poisoned");
            // A run started since boot outranks a note about a dead one.
            if runs.contains_key(&key) {
                return;
            }
        }
        let (finished_tx, _) = tokio::sync::watch::channel(true);
        let run = Arc::new(RunEntry {
            state: Mutex::new(RunState {
                // The existing failure path, with a softer reason than usual —
                // rather than a new state the web app would have to learn.
                state: InjectionRunState::Failed,
                error: Some(RESTART_NOTE.to_string()),
                interrupted: false,
                started_at: record.started_at.clone(),
                finished_at: Some(iso8601(std::time::SystemTime::now())),
                pid: None,
                pid_token: None,
                last_progress: Instant::now(),
                idle_killed: false,
                current_id: record.session_id.clone(),
                run_id: record.run_id.clone(),
                lock: None,
            }),
            finished: finished_tx,
        });
        self.host.runs.lock().expect("injections poisoned").insert(key, run);
        tracing::info!(session = %record.session_id, source = %record.source, "a run was cut short by a restart");
    }
}

impl RunHost {
    /// Stop a run in the runs map, which no resident drives: a one-shot run
    /// adopted from the previous server. `false` when nothing is running.
    ///
    /// For such a run there is no turn to end short of the process, and the
    /// old rule applies: a pid that no longer names the run it was recorded for
    /// is *not* signalled, and the run is closed out as finished instead — see
    /// [`vanished`] for why that is the only safe direction.
    pub fn interrupt_legacy(&self, runs: &dyn ProviderRuns, id: &str) -> bool {
        let source = runs.source();
        // The handle is cloned out so the map lock is released first: the
        // fail-closed path below rewrites `runs.json` and unlinks a claim, and
        // neither belongs under a lock every route contends on.
        let run = self.runs.lock().expect("injections poisoned").get(&self.key_of(source, id)).cloned();
        let Some(run) = run else { return false };
        let mut state = run.state.lock().expect("run state poisoned");
        if state.state != InjectionRunState::Running {
            return false;
        }
        let Some(pid) = state.pid else { return false };
        if !procs::is_same_process(pid, state.pid_token.as_deref()) {
            tracing::info!(pid, session = %id, source = %source, "the run's pid is no longer its CLI; ending it instead of signalling");
            vanished(&mut state, runs.cli_name(), self.idle_timeout);
            let claim = release(self, &mut state);
            drop(state);
            drop(claim);
            let _ = run.finished.send(true);
            return false;
        }
        state.interrupted = true;
        drop(state);
        signal(pid, libc::SIGTERM);
        true
    }
}

/// Watch an adopted run's pid until it exits, re-arming the idle watchdog.
///
/// Unlike a newly spawned child, an adopted process has no `Child` handle:
/// completion is a poll rather than a `wait`, and the idle watchdog has only
/// the transcript's mtime to go on — the "the CLI printed something" half of
/// progress is gone with the pipes.
///
/// A resident claude reaches here too, until it can be re-attached through its
/// shim, and the watchdog is skipped for it. Not as a caution: a resident is the
/// *session*, so "quiet for twenty minutes" is what a session between messages
/// looks like, and signalling one would end every conversation on the machine
/// that nobody happened to be talking to. See `claude_code::resident::Driver::watchdog` for
/// why a live resident is only ever marked, never reaped.
async fn watch_adopted(run: Arc<RunEntry>, record: runs::RunRecord, registry: Arc<InjectionRegistry>, runs: Arc<dyn ProviderRuns>) {
    let mut since_watchdog = Instant::now();
    loop {
        tokio::time::sleep(ADOPTED_POLL).await;

        if !procs::is_same_process(record.cli_pid, record.pid_token.as_deref()) {
            break;
        }
        if !(record.resident || runs.holds_state(&record)) && since_watchdog.elapsed() >= registry.host.watchdog_interval {
            since_watchdog = Instant::now();
            if let Some(pid) = check_idle(&run, &*runs, registry.host.idle_timeout).await {
                // Checked again rather than relying on the check at the top of
                // the loop: `check_idle` reads the transcript's mtime, and a pid
                // can stop being this run across that await.
                if !procs::is_same_process(pid, record.pid_token.as_deref()) {
                    tracing::info!(pid, session = %record.session_id, "the idle watchdog's pid is no longer its CLI; not signalling");
                    // Nothing was ended by remote-hand, so the run must not go
                    // on to say it was. The loop's own exit condition — the pid
                    // is gone — is what has actually happened.
                    run.state.lock().expect("run state poisoned").idle_killed = false;
                    break;
                }
                signal(pid, libc::SIGTERM);
            }
        }
    }

    let mut state = run.state.lock().expect("run state poisoned");
    vanished(&mut state, runs.cli_name(), registry.host.idle_timeout);
    let holds_state = runs.holds_state(&record);
    let claim = if holds_state {
        state.lock.take()
    } else {
        release(&registry.host, &mut state)
    };
    drop(state);
    drop(claim);
    if holds_state {
        runs.dead(record);
    }
    let _ = run.finished.send(true);
}

/// Signal one process, having already established that it is the right one.
///
/// Every caller owes that proof: [`procs::is_same_process`] must agree that the pid is still
///   the process its record named — the check
///   [`RunHost::interrupt_legacy`] and [`watch_adopted`] make immediately
///   before calling this.
///
/// Reaching here without one of those is how a Stop button ends a stranger's
/// build, so the check belongs at the call site where the provenance is known,
/// not behind a flag passed down to here.
pub(crate) fn signal(pid: u32, sig: libc::c_int) {
    // SAFETY: a signal to a single pid whose identity the caller has just
    // established; the worst outcome is an `ESRCH`, which is ignored.
    unsafe { libc::kill(pid as libc::pid_t, sig) };
}

/// Give up everything a finished run was holding: its record, and its claim.
///
/// The order matters in one direction — the record goes before the claim,
/// because a claim released first would let another instance start a run this
/// server is still advertising as in flight.
///
/// The claim is handed back rather than dropped here so the caller can release
/// the state lock before its unlink runs.
#[must_use = "the claim is released when this is dropped, which should happen outside the state lock"]
fn release(registry: &RunHost, state: &mut RunState) -> Option<gate::SessionLease> {
    registry.journal.remove(&state.run_id);
    state.lock.take()
}

/// Write the ending of a run whose pid stopped being its CLI.
///
/// Two places reach this, and they must not word the same fact differently or
/// the state would flicker between them: [`watch_adopted`]'s poll, which is how
/// an inherited run normally ends, and [`RunHost::interrupt_legacy`] when the
/// pid fails the identity guard.
///
/// Failing closed there is the asymmetry the whole pid-reuse guard rests on. A
/// signal cannot be taken back: `SIGTERM` to a recycled pid ends a stranger's
/// process, and no later check undoes it. Declining to signal a run that has in
/// fact already ended costs nothing at all — the run is over either way, and
/// saying so here is the truth rather than a guess.
fn vanished(state: &mut RunState, cli: &str, idle_timeout: Duration) {
    state.pid = None;
    state.finished_at = Some(iso8601(std::time::SystemTime::now()));
    // There is no exit status to read: the process that could have reaped this
    // child is gone, and pid 1 got the code. So the run is reported as having
    // ended, which is the one thing actually known, and the transcript says
    // what it achieved. Calling it a failure would paint every successful
    // adopted run red.
    if state.interrupted {
        state.state = InjectionRunState::Failed;
        state.error = Some("interrupted from Droppen".to_string());
    } else if state.idle_killed {
        state.state = InjectionRunState::Failed;
        state.error = Some(format!(
            "{} stopped making progress for {} minutes, so Droppen ended it",
            cli,
            (idle_timeout.as_secs_f64() / 60.0).round() as u64
        ));
    } else {
        state.state = InjectionRunState::Ok;
    }
}

/// Node reports signals by name (`SIGTERM`), and the message is user-facing.
pub fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".to_string(),
        libc::SIGKILL => "SIGKILL".to_string(),
        libc::SIGINT => "SIGINT".to_string(),
        libc::SIGHUP => "SIGHUP".to_string(),
        libc::SIGSEGV => "SIGSEGV".to_string(),
        other => format!("signal {other}"),
    }
}

/// Whether the run has gone quiet for too long; returns the pid to end.
///
/// Progress is either CLI output (codex exec --json streams events) or growth of
/// the session transcript, which both CLIs write continuously — that is what
/// the live feed renders.
async fn check_idle(run: &RunEntry, runs: &dyn ProviderRuns, idle_timeout: Duration) -> Option<u32> {
    let current_id = run.state.lock().expect("run state poisoned").current_id.clone();
    let transcript_progress = runs.last_write(&current_id).await;

    let mut state = run.state.lock().expect("run state poisoned");
    if let Some(progress) = transcript_progress {
        if progress > state.last_progress {
            state.last_progress = progress;
        }
    }
    if state.last_progress.elapsed() < idle_timeout {
        return None;
    }
    state.idle_killed = true;
    state.pid
}

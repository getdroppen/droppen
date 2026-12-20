//! A live claude's permission mode switched in place (`set_permission_mode`),
//! where that is known to take, instead of restarting the process for it.
//!
//! A claude process is started with its permission mode on its command line,
//! and a changed mode used to reach a running session only through a new
//! process — which ends whatever the old one was minding in the background.
//! The CLI can also be asked to change mode in place, and for a known set of
//! CLI versions and modes that was measured to behave exactly like a cold
//! start in the target mode: the same tools ask, the same are refused, the
//! same run. Outside that set it is not tried and the restart stays — see
//! [`PermissionSwitch::refusal`].
//!
//! The answer is never waited for. [`Driver::run`] is one `select!`, and
//! holding it on an answer would hold the `result`, the cards and the
//! background-task events behind it. So a switch sent is a state,
//! [`PendingSwitch`], and the queue delivers nothing while one is outstanding
//! (see [`Driver::pump`]). It ends one of three ways:
//!
//! * **committed** — the answer to the latest request says `success` with the
//!   target mode, *and* a later `system:status` (or `system:init`) reports the
//!   target. Only then do `live`, the recipe a recovery respawns from, the
//!   journal and the mirror say the new mode. One signal alone is not enough:
//!   the CLI answers `success` to requests it then does not honour, and a mode
//!   shown as in force that is not is the one failure this must not have.
//! * **failed** — an error answer (`auto_mode_*`, `bypass_not_launched`, …),
//!   an answer naming another mode, a report of another mode after the answer,
//!   or nothing within [`SWITCH_TIMEOUT`]. That target is not tried again on
//!   this process, and a message waiting for it takes the restart path it
//!   always took.
//! * **superseded** — a newer switch replaced it, and its answer is ignored
//!   when it comes: only the latest request's answer is read.

use super::*;

/// How long a switch waits for its answer and the report after it before the
/// restart path is taken instead.
///
/// A process that is up answers in a few milliseconds, mid-turn included; the
/// one slow case — a CLI still starting, which answers once it has — is never
/// asked, because nothing is switched before `system:init`.
pub(super) const SWITCH_TIMEOUT: Duration = Duration::from_secs(2);

/// The CLI versions the in-place switch was measured on, and every one
/// between them: the first and the last, both inclusive. A version outside
/// them, or one the process has not named yet, takes the restart.
const SWITCH_VERSIONS: [(u32, u32, u32); 2] = [(2, 1, 312), (2, 1, 353)];

/// The modes a process may be switched into in place.
///
/// Never `bypassPermissions`: the CLI refuses it to a process not started with
/// it, and widening every process to allow it is not wanted, so a switch into
/// it is a restart. Nor `default`, which was not measured.
const SWITCH_TARGETS: [&str; 4] = ["acceptEdits", "auto", "plan", "dontAsk"];

/// The modes a process may be switched out of in place: the ones measured.
/// `default` was not, and neither was anything a later CLI adds.
const SWITCH_ORIGINS: [&str; 5] = ["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"];

/// Why a permission mode is not switched in place, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The process has not said `system:init` yet, is still being read back
    /// after a restart, or is being retired.
    NotListening,
    /// What the process was started with is not known, so neither is whether
    /// permission is all a message would change.
    UnknownProcess,
    /// An instant chat, which runs with no permission mode at all.
    Chat,
    /// The process has not named its CLI version since this server took it
    /// over, or named one outside [`SWITCH_VERSIONS`].
    Version,
    /// A target outside [`SWITCH_TARGETS`].
    Target,
    /// The process runs in, or is being switched to, a mode outside
    /// [`SWITCH_ORIGINS`].
    Origin,
    /// `bypassPermissions` to `plan`: answered `success`, but the process then
    /// asks about every tool where a cold start in `plan` hands them to the
    /// classifier.
    BypassToPlan,
    /// This process has already failed to switch to the target.
    FailedBefore,
}

/// A switch sent and not yet settled.
#[derive(Debug)]
struct PendingSwitch {
    /// The `request_id` it went out under: the only answer read.
    request_id: String,
    /// The mode asked for.
    target: String,
    /// Whether the answer said `success` with `target`, so that the next
    /// report of the mode in force decides it.
    answered: bool,
}

/// How a switch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Settled {
    /// Both signals said the target is in force.
    Committed(String),
    /// It did not take, or nothing said whether it did.
    Failed {
        /// The mode asked for, which this process is not asked for again.
        target: String,
        /// What went wrong, for the log.
        why: String,
    },
}

/// What a driver knows about switching its process' permission mode in place.
///
/// All of it is about one process, and none of it outlives that process: a
/// replacement starts from [`PermissionSwitch::default`].
#[derive(Debug, Default)]
pub(super) struct PermissionSwitch {
    /// `claude_code_version` as this process' latest `system:init` named it.
    /// Not journalled, so a driver that took over a running process learns it
    /// at the process' next `init` and switches nothing in place until then.
    version: Option<String>,
    /// The switch outstanding, if any.
    pending: Option<PendingSwitch>,
    /// Targets this process failed to switch to.
    failed: Vec<String>,
}

impl PermissionSwitch {
    /// Take the version a `system:init` names. One that names none leaves the
    /// last word standing: it is the same process.
    pub(super) fn note_version(&mut self, version: Option<String>) {
        if version.is_some() {
            self.version = version;
        }
    }

    /// The mode the outstanding switch asks for.
    pub(super) fn pending_target(&self) -> Option<&str> {
        self.pending.as_ref().map(|pending| pending.target.as_str())
    }

    /// Whether a switch is outstanding, during which nothing is delivered.
    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Why this process may not be switched from `running` to `target` in
    /// place, or `None` when it may.
    ///
    /// `running` is the mode the process reports itself in. The CLI takes
    /// requests in order, so a switch sent while another is outstanding starts
    /// from either mode, and both have to be a measured starting point.
    pub(super) fn refusal(&self, running: Option<&str>, target: &str) -> Option<Refusal> {
        if !self.version.as_deref().is_some_and(version_measured) {
            return Some(Refusal::Version);
        }
        if !SWITCH_TARGETS.contains(&target) {
            return Some(Refusal::Target);
        }
        if self.failed.iter().any(|failed| failed == target) {
            return Some(Refusal::FailedBefore);
        }
        let Some(running) = running else {
            return Some(Refusal::Origin);
        };
        for from in std::iter::once(running).chain(self.pending_target()) {
            if !SWITCH_ORIGINS.contains(&from) {
                return Some(Refusal::Origin);
            }
            if from == "bypassPermissions" && target == "plan" {
                return Some(Refusal::BypassToPlan);
            }
        }
        None
    }

    /// A switch to `target` went out as `request_id`; any earlier one is
    /// superseded, and its answer will not be read.
    pub(super) fn begin(&mut self, request_id: String, target: &str) {
        self.pending = Some(PendingSwitch {
            request_id,
            target: target.to_owned(),
            answered: false,
        });
    }

    /// Read claude's answer to a control request: `None` unless it settles the
    /// outstanding switch, which an answer to any other request — an older
    /// switch, an interrupt — never does, and a good answer does not either:
    /// that waits for the report after it.
    pub(super) fn answer(&mut self, answer: &ControlAnswer) -> Option<Settled> {
        let pending = self.pending.as_mut().filter(|pending| pending.request_id == answer.request_id)?;
        if !answer.success {
            let code = answer.error_code.as_deref().unwrap_or("none");
            let detail = answer.error.as_deref().unwrap_or("no detail");
            return self.fail(format!("claude refused it ({code}): {detail}"));
        }
        if answer.mode.as_deref() != Some(pending.target.as_str()) {
            let named = answer.mode.as_deref().unwrap_or("none");
            return self.fail(format!("claude answered with mode {named}"));
        }
        pending.answered = true;
        None
    }

    /// Read a mode the process reported itself in (`system:status` or
    /// `system:init`). Before the answer it decides nothing: it may be an
    /// older switch's report. After it, it is the second signal.
    pub(super) fn report(&mut self, mode: &str) -> Option<Settled> {
        let pending = self.pending.as_ref().filter(|pending| pending.answered)?;
        if mode != pending.target {
            return self.fail(format!("claude reported mode {mode} after accepting it"));
        }
        let target = self.pending.take()?.target;
        Some(Settled::Committed(target))
    }

    /// The timer armed for `request_id` ran out: a failure if that switch is
    /// still the outstanding one, nothing if it was settled or superseded.
    pub(super) fn timed_out(&mut self, request_id: &str) -> Option<Settled> {
        let pending = self.pending.as_ref().filter(|pending| pending.request_id == request_id)?;
        let what = if pending.answered { "the report" } else { "the answer" };
        self.fail(format!("{what} did not arrive within {SWITCH_TIMEOUT:?}"))
    }

    fn fail(&mut self, why: String) -> Option<Settled> {
        let target = self.pending.take()?.target;
        self.failed.push(target.clone());
        Some(Settled::Failed { target, why })
    }
}

/// Whether `version` (`2.1.353`) lies between the first and the last of
/// [`SWITCH_VERSIONS`], inclusive. Anything not three plain numbers is not.
fn version_measured(version: &str) -> bool {
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    let parsed = match (parts.next().flatten(), parts.next().flatten(), parts.next().flatten(), parts.next()) {
        (Some(major), Some(minor), Some(patch), None) => (major, minor, patch),
        _ => return false,
    };
    let [first, last] = SWITCH_VERSIONS;
    (first..=last).contains(&parsed)
}

impl Driver {
    /// The session's permission mode was picked as `target`: switch the
    /// process to it now, when that is allowed. Otherwise nothing happens
    /// here, and the next message carries the mode down the restart path.
    pub(super) async fn on_permission_picked(&mut self, target: &str) {
        let in_force = self.live.as_ref().is_some_and(|live| live.permission.as_deref() == Some(target))
            && self.running_permission().as_deref() == Some(target);
        match self.switch.pending_target() {
            Some(pending) if pending == target => return,
            None if in_force => return,
            _ => {}
        }
        self.try_switch(target).await;
    }

    /// Whether the message wanting `wanted` waits for an in-place switch
    /// rather than a restart: it differs from the process in its permission
    /// mode alone, and the switch to it was allowed and sent.
    pub(super) async fn switch_for(&mut self, wanted: &Fingerprint) -> bool {
        let fits = self.live.as_ref().is_some_and(|live| wanted.fits_but_for_permission(live));
        match wanted.permission.clone() {
            Some(target) if fits => self.try_switch(&target).await,
            _ => false,
        }
    }

    /// Send a switch to `target` if it is allowed: whether it went out.
    async fn try_switch(&mut self, target: &str) -> bool {
        let running = self.running_permission();
        if let Some(why) = self.switch_refusal(running.as_deref(), target) {
            tracing::info!(session = %self.id, from = ?running, to = target, ?why, "not switching claude's permission mode in place");
            return false;
        }
        let request_id = format!("mode-{}", new_uuid());
        let line = StdinLine::ControlRequest {
            request_id: request_id.clone(),
            request: ControlRequest::SetPermissionMode { mode: target },
        }
        .line();
        if let Err(error) = self.link.send_line(&line).await {
            tracing::warn!(session = %self.id, %error, "cannot ask claude to switch its permission mode");
            return false;
        }
        tracing::info!(session = %self.id, from = ?running, to = target, "switching claude's permission mode in place");
        self.switch.begin(request_id.clone(), target);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SWITCH_TIMEOUT).await;
            let _ = tx.send(Cmd::SwitchTimedOut { request_id });
        });
        true
    }

    /// [`PermissionSwitch::refusal`], after what only the driver knows.
    fn switch_refusal(&self, running: Option<&str>, target: &str) -> Option<Refusal> {
        if !self.ready || self.replaying || self.retiring {
            return Some(Refusal::NotListening);
        }
        match &self.live {
            None => Some(Refusal::UnknownProcess),
            Some(live) if live.chat => Some(Refusal::Chat),
            Some(_) => self.switch.refusal(running, target),
        }
    }

    /// Read claude's answer to one of this driver's control requests.
    pub(super) async fn on_control_answer(&mut self, answer: &ControlAnswer) {
        if let Some(settled) = self.switch.answer(answer) {
            self.settle_switch(settled).await;
        }
    }

    /// Read a mode the process reported itself in, after
    /// [`Driver::note_cli_permission`] has.
    pub(super) async fn on_mode_report(&mut self, mode: &str) {
        if let Some(settled) = self.switch.report(mode) {
            self.settle_switch(settled).await;
        }
    }

    /// The timer of the switch sent as `request_id` ran out.
    pub(super) async fn on_switch_timeout(&mut self, request_id: &str) {
        if let Some(settled) = self.switch.timed_out(request_id) {
            self.settle_switch(settled).await;
        }
    }

    /// Act on a settled switch, then let the queue move: a message held for
    /// it is delivered, or takes the restart path.
    async fn settle_switch(&mut self, settled: Settled) {
        match settled {
            Settled::Committed(target) => self.commit_switch(target),
            Settled::Failed { target, why } => {
                tracing::warn!(session = %self.id, to = %target, %why, "claude's permission mode was not switched in place; it takes a restart instead");
            }
        }
        self.pump().await;
    }

    /// Say everywhere that the process now runs in `target`: what it is
    /// compared against, the recipe a recovery respawns from — which would
    /// otherwise start it in the old mode — the journal the next server reads,
    /// and the mirror.
    fn commit_switch(&mut self, target: String) {
        tracing::info!(session = %self.id, to = %target, "claude switched its permission mode in place");
        if let Some(recipe) = &self.recipe {
            self.recipe = Some(super::spawn::with_permission_mode(recipe, &target));
        }
        if let Some(live) = self.live.as_mut() {
            live.permission = Some(target);
        }
        self.note_fingerprint();
        self.publish();
    }
}

impl ClaudeCodeRuns {
    /// Tell session `id`'s resident its permission mode was picked as
    /// `permission`; see [`Driver::on_permission_picked`]. Nothing when no
    /// resident holds the session: the next message starts one in the mode
    /// it carries.
    pub(crate) fn permission_picked(&self, id: &str, permission: &str) {
        if let Some(handle) = self.residents.lock().expect("residents poisoned").get(id) {
            let _ = handle.tx.send(Cmd::PermissionPicked {
                permission: permission.to_owned(),
            });
        }
    }
}

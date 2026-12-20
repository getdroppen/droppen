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
//! background-task events behind it. So a switch sent is a state
//! ([`SwitchState`]), and the queue delivers nothing while one is outstanding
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
//!
//! A failure can leave the process in a mode `live` does not name: a request
//! answered late, or one superseded by a request that was then refused, may
//! have taken after all. Such a process is *adrift* ([`SwitchState::Adrift`]):
//! no message that names a permission mode goes to it any more, because it
//! could run there in a looser mode than it asked for, and the next one
//! restarts it in exactly its own mode. See [`Driver::takes`].
//!
//! Once a switch has superseded another, nothing said about the earlier one
//! is waited for, so no failure after it is taken to have moved nothing: a
//! refusal, an answer naming another mode, a contradicting report or a
//! timeout each leave the process adrift ([`Earlier::Superseded`]). Nor is a
//! process switched back to a mode a superseded request asked for while that
//! request's report may still come, because the two reports would read the
//! same.
//!
//! Until a switch commits, the mirror goes on saying the mode the process
//! reported before it went out, whatever the process reports meanwhile; on an
//! adrift process it says that mode until the process is replaced. See
//! [`Driver::shown_permission`].
//!
//! None of this is journalled. A server that takes a process over cannot tell
//! one an earlier server switched, or left adrift, from one it never touched,
//! so a process it did not switch is trusted only while what it reports agrees
//! with the mode the journal names ([`PermissionSwitch::vouches`]); and one
//! whose output was partly lost, only once it reports its mode again
//! ([`SwitchState::Unheard`]).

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

/// The one mode a process was measured reporting, of its own accord, in place
/// of the one it was started in: `auto`, under a model that has no auto mode,
/// runs as `default`.
const LAUNCH_DOWNGRADE: (&str, &str) = ("auto", "default");

/// What every switch's `request_id` starts with: how its answer is told from
/// an interrupt's when it is read back.
const SWITCH_REQUEST: &str = "mode-";

/// Whether `answer` answers a permission switch rather than an interrupt.
pub(super) fn answers_a_switch(answer: &ControlAnswer) -> bool {
    answer.request_id.starts_with(SWITCH_REQUEST)
}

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
    /// An earlier switch left the process' mode unknown.
    Adrift,
    /// Output that may have said the process' mode was lost, and it has not
    /// said it since.
    Unheard,
    /// The process has not named its CLI version since this server took it
    /// over, or named one outside [`SWITCH_VERSIONS`].
    Version,
    /// A target outside [`SWITCH_TARGETS`].
    Target,
    /// The process runs in, or is being switched to, a mode outside
    /// [`SWITCH_ORIGINS`], or has not reported one.
    Origin,
    /// `bypassPermissions` to `plan`: answered `success`, but the process then
    /// asks about every tool where a cold start in `plan` hands them to the
    /// classifier.
    BypassToPlan,
    /// This process has already failed to switch to the target.
    FailedBefore,
    /// A switch the outstanding one superseded asked for the target, and its
    /// report may still come: one would read as this switch's own.
    AskedBefore,
}

/// Where switching one process' permission mode in place stands.
///
/// `before`, wherever it appears, is the mode the process reported before the
/// switch went out: what the mirror goes on showing until one commits.
#[derive(Debug, Default)]
enum SwitchState {
    /// Never asked to switch by this driver: its mode is what it was started
    /// in, or what it has said since. A process taken over from an earlier
    /// server may have been switched by that one, which did not write it down.
    #[default]
    Untouched,
    /// Asked before, and every switch settled with its mode known: `live`
    /// names that mode, as long as the process does not say otherwise.
    Known,
    /// Part of the process' output was lost, and what it said of its mode may
    /// have been in it; it has reported none since. Left at its next report.
    Unheard,
    /// Sent as `request_id`; its answer not read yet.
    AwaitingAnswer {
        request_id: String,
        target: String,
        before: String,
        earlier: Earlier,
    },
    /// Answered `success` with `target`; the report of it not read yet.
    AwaitingReport {
        request_id: String,
        target: String,
        before: String,
        earlier: Earlier,
    },
    /// A switch failed in a way that leaves the process' mode unknown. Nothing
    /// is switched on it again, and no message that names a mode goes to it.
    Adrift { before: String },
}

/// What went out before the switch outstanding and was not seen through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Earlier {
    /// Nothing: the process' mode was known when the switch went out.
    #[default]
    Clear,
    /// Switches it superseded, to these modes, whose answers are not read:
    /// any of them may have taken, and its report may still come.
    Superseded(Vec<String>),
}

impl Earlier {
    /// This, and a switch to `target` superseded on top of it.
    fn and(self, target: String) -> Self {
        match self {
            Earlier::Clear => Earlier::Superseded(vec![target]),
            Earlier::Superseded(mut targets) => {
                targets.push(target);
                Earlier::Superseded(targets)
            }
        }
    }

    /// Whether a superseded switch asked for `target`.
    fn asked(&self, target: &str) -> bool {
        matches!(self, Earlier::Superseded(targets) if targets.iter().any(|asked| asked == target))
    }
}

/// What a session picked beside a permission mode: the model and effort its
/// next message will carry, `None` where it has no opinion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PickedBeside {
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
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
    /// The switch outstanding, or what the last one left behind.
    state: SwitchState,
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
        match &self.state {
            SwitchState::AwaitingAnswer { target, .. } | SwitchState::AwaitingReport { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Whether a switch is outstanding, during which nothing is delivered.
    pub(super) fn is_pending(&self) -> bool {
        self.pending_target().is_some()
    }

    /// Whether a failed switch left the process' mode unknown.
    pub(super) fn is_adrift(&self) -> bool {
        matches!(self.state, SwitchState::Adrift { .. })
    }

    /// The mode the mirror shows in place of the process' latest word: the
    /// one from before the switch outstanding, or before the one that left
    /// the process adrift. `None` when the process' own word stands.
    pub(super) fn shown(&self) -> Option<&str> {
        match &self.state {
            SwitchState::AwaitingAnswer { before, .. }
            | SwitchState::AwaitingReport { before, .. }
            | SwitchState::Adrift { before } => Some(before),
            SwitchState::Untouched | SwitchState::Known | SwitchState::Unheard => None,
        }
    }

    /// What the switch outstanding superseded; `None` when nothing is
    /// outstanding.
    fn earlier(&self) -> Option<&Earlier> {
        match &self.state {
            SwitchState::AwaitingAnswer { earlier, .. } | SwitchState::AwaitingReport { earlier, .. } => Some(earlier),
            _ => None,
        }
    }

    /// Whether `live` — the mode the process was started in or last switched
    /// to — names the mode it runs in, given what it last reported.
    ///
    /// For a process this driver never switched, while its word agrees with
    /// `live`: it is the same mode, or the one downgrade the CLI was measured
    /// making of its own accord — `auto`, for a model without it, reported as
    /// `default`, which asks about more — or nothing has been said either
    /// way. Any other word may be a switch an earlier server made and never
    /// wrote down. For one this driver switched, only while its word is
    /// `live`'s. Never while a switch is outstanding, once one left the process
    /// adrift, or while its output lost its latest word.
    pub(super) fn vouches(&self, reported: Option<&str>, live: Option<&str>) -> bool {
        match self.state {
            SwitchState::Untouched => match (reported, live) {
                (Some(reported), Some(live)) => reported == live || (live, reported) == LAUNCH_DOWNGRADE,
                _ => true,
            },
            SwitchState::Known => reported == live,
            SwitchState::Unheard | SwitchState::AwaitingAnswer { .. } | SwitchState::AwaitingReport { .. } | SwitchState::Adrift { .. } => false,
        }
    }

    /// Why `live` does not vouch for the process' mode, for the person whose
    /// message wanted `wanted` while it last reported `reported`.
    pub(super) fn doubt(&self, wanted: &str, reported: Option<&str>) -> String {
        match (&self.state, reported) {
            (SwitchState::Untouched | SwitchState::Known, Some(reported)) => {
                format!("permission mode {wanted}, while this process reports {reported}")
            }
            (SwitchState::Untouched | SwitchState::Known | SwitchState::Unheard, _) => {
                format!("permission mode {wanted}, which this process has not reported since part of its output was lost")
            }
            _ => format!("permission mode {wanted}, which a switch that did not settle may have taken this process out of"),
        }
    }

    /// Part of the process' output was lost. Whatever it said of its mode in
    /// there is not known, so its word is not taken until it speaks again; a
    /// switch outstanding is settled by its own timer, and an adrift process
    /// stays adrift.
    pub(super) fn lost_output(&mut self) {
        if matches!(self.state, SwitchState::Untouched | SwitchState::Known) {
            self.state = SwitchState::Unheard;
        }
    }

    /// The process reported its mode, which after lost output is its latest
    /// word again.
    pub(super) fn heard(&mut self) {
        if matches!(self.state, SwitchState::Unheard) {
            self.state = SwitchState::Untouched;
        }
    }

    /// Why this process may not be switched from `running` to `target` in
    /// place, or `None` when it may.
    ///
    /// `running` is the mode the process reports itself in. The CLI takes
    /// requests in order, so a switch sent while another is outstanding starts
    /// from either mode, and both have to be a measured starting point. (A
    /// mode a superseded switch asked for is a measured target, and so one.)
    pub(super) fn refusal(&self, running: Option<&str>, target: &str) -> Option<Refusal> {
        match self.state {
            SwitchState::Adrift { .. } => return Some(Refusal::Adrift),
            SwitchState::Unheard => return Some(Refusal::Unheard),
            _ => {}
        }
        if !self.version.as_deref().is_some_and(version_measured) {
            return Some(Refusal::Version);
        }
        if !SWITCH_TARGETS.contains(&target) {
            return Some(Refusal::Target);
        }
        if self.failed.iter().any(|failed| failed == target) {
            return Some(Refusal::FailedBefore);
        }
        if self.earlier().is_some_and(|earlier| earlier.asked(target)) {
            return Some(Refusal::AskedBefore);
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

    /// A switch to `target` went out as `request_id`, from a process that
    /// reported `running`; any earlier one is superseded, and its answer will
    /// not be read. Only after [`PermissionSwitch::refusal`] said `None`.
    pub(super) fn begin(&mut self, request_id: String, target: &str, running: &str) {
        let before = self.shown().unwrap_or(running).to_owned();
        let earlier = match std::mem::take(&mut self.state) {
            SwitchState::AwaitingAnswer {
                target: superseded, earlier, ..
            }
            | SwitchState::AwaitingReport {
                target: superseded, earlier, ..
            } => earlier.and(superseded),
            _ => Earlier::Clear,
        };
        self.state = SwitchState::AwaitingAnswer {
            request_id,
            target: target.to_owned(),
            before,
            earlier,
        };
    }

    /// Read claude's answer to a control request, `reported` being the mode
    /// the process last reported: `None` unless it settles the outstanding
    /// switch, which an answer to any other request — an older switch, an
    /// interrupt — never does, and a good answer does not either: that waits
    /// for the report after it.
    pub(super) fn answer(&mut self, answer: &ControlAnswer, reported: Option<&str>) -> Option<Settled> {
        let SwitchState::AwaitingAnswer {
            request_id,
            target,
            before,
            earlier,
        } = &self.state
        else {
            return None;
        };
        if *request_id != answer.request_id {
            return None;
        }
        let (target, before, earlier) = (target.clone(), before.clone(), earlier.clone());
        match &answer.outcome {
            ControlOutcome::Success { mode } if mode.as_deref() == Some(target.as_str()) => {
                self.state = SwitchState::AwaitingReport {
                    request_id: answer.request_id.clone(),
                    target,
                    before,
                    earlier,
                };
                None
            }
            ControlOutcome::Success { mode } => {
                let named = mode.as_deref().unwrap_or("none");
                self.fail(target, format!("claude answered with mode {named}"), SwitchState::Adrift { before })
            }
            ControlOutcome::Error { code, message } => {
                let why = format!(
                    "claude refused it ({}): {}",
                    code.as_deref().unwrap_or("none"),
                    message.as_deref().unwrap_or("no detail")
                );
                // A refusal moves nothing, and leaves the mode known when
                // nothing else can have: no request it superseded, whose
                // report may come after this answer, and the process still
                // saying the mode it said before.
                let then = match earlier {
                    Earlier::Clear if reported == Some(before.as_str()) => SwitchState::Known,
                    _ => SwitchState::Adrift { before },
                };
                self.fail(target, why, then)
            }
        }
    }

    /// Read a mode the process reported itself in (`system:status` or
    /// `system:init`). Before the answer it decides nothing: it may be an
    /// older switch's report. After it, it is the second signal.
    pub(super) fn report(&mut self, mode: &str) -> Option<Settled> {
        let SwitchState::AwaitingReport { target, before, .. } = &self.state else {
            return None;
        };
        let (target, before) = (target.clone(), before.clone());
        if mode != target {
            return self.fail(
                target,
                format!("claude reported mode {mode} after accepting it"),
                SwitchState::Adrift { before },
            );
        }
        self.state = SwitchState::Known;
        Some(Settled::Committed(target))
    }

    /// The timer armed for `request_id` ran out: a failure if that switch is
    /// still the outstanding one, nothing if it was settled or superseded.
    /// Whatever the process does with the request later is not known now, so
    /// it is adrift.
    pub(super) fn timed_out(&mut self, request_id: &str) -> Option<Settled> {
        let (target, before, what) = match &self.state {
            SwitchState::AwaitingAnswer {
                request_id: sent,
                target,
                before,
                ..
            } if sent == request_id => (target, before, "the answer"),
            SwitchState::AwaitingReport {
                request_id: sent,
                target,
                before,
                ..
            } if sent == request_id => (target, before, "the report"),
            _ => return None,
        };
        let (target, before) = (target.clone(), before.clone());
        self.fail(target, format!("{what} did not arrive within {SWITCH_TIMEOUT:?}"), SwitchState::Adrift { before })
    }

    /// The switch to `target` failed for `why`, leaving the process `then`.
    fn fail(&mut self, target: String, why: String, then: SwitchState) -> Option<Settled> {
        self.state = then;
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
    /// The session's permission mode was picked as `target`, `beside` the
    /// model and effort it has picked: switch the process to it now, when
    /// that is allowed. Otherwise nothing happens here, and the next message
    /// carries the mode down the restart path.
    pub(super) async fn on_permission_picked(&mut self, target: &str, beside: &PickedBeside) {
        let in_force = self.live.as_ref().is_some_and(|live| live.permission.as_deref() == Some(target))
            && self.cli_permission.as_deref() == Some(target);
        match self.switch.pending_target() {
            Some(pending) if pending == target => return,
            None if in_force => return,
            _ => {}
        }
        if !self.runs_as_picked(beside) {
            tracing::info!(session = %self.id, to = target, ?beside, "not switching claude's permission mode in place: the session's next message wants another model or effort, and restarts it anyway");
            return;
        }
        self.try_switch(target).await;
    }

    /// Whether the process runs the model and effort picked `beside` a mode,
    /// so that the mode is all the session's next message would change.
    fn runs_as_picked(&self, beside: &PickedBeside) -> bool {
        self.live.as_ref().is_some_and(|live| {
            Fingerprint {
                model: beside.model.clone(),
                effort: beside.effort.clone(),
                ..live.clone()
            }
            .satisfied_by(live)
        })
    }

    /// Whether a message wanting `wanted` can go to the live process as it
    /// runs: [`Fingerprint::accepted_by`], where `live` still names the mode
    /// the process is in.
    ///
    /// A message that names a permission mode is not given to a process whose
    /// mode `live` no longer vouches for — see [`PermissionSwitch::vouches`] —
    /// because the process may be in a looser one. It takes the restart
    /// instead, which starts a process in exactly its mode.
    pub(super) fn takes(&self, wanted: &Fingerprint) -> bool {
        wanted.accepted_by(self.live.as_ref()) && self.vouched_for(wanted)
    }

    /// Whether the process' mode is known well enough for a message wanting
    /// `wanted`: always for one that names no mode, which asks for the
    /// session as it stands.
    pub(super) fn vouched_for(&self, wanted: &Fingerprint) -> bool {
        let live = self.live.as_ref().and_then(|live| live.permission.as_deref());
        wanted.permission.is_none() || self.switch.vouches(self.cli_permission.as_deref(), live)
    }

    /// What keeps a message wanting `wanted` from the live process, in words
    /// the person who sent it will recognise: the settings that differ, or —
    /// where none does — the doubt about the process' mode (see
    /// [`Driver::takes`]). Only for a message the process does not take.
    pub(super) fn differences_from_live(&self, wanted: &Fingerprint) -> String {
        match &self.live {
            Some(live) if wanted.satisfied_by(live) => self
                .switch
                .doubt(wanted.permission.as_deref().unwrap_or("none"), self.cli_permission.as_deref()),
            Some(live) => wanted.differences(live),
            None => "different settings".to_string(),
        }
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
    ///
    /// From the mode the process reported, and only that: what it was started
    /// with is not where it is, and a process that has not said is not
    /// switched.
    async fn try_switch(&mut self, target: &str) -> bool {
        let running = self.cli_permission.clone();
        let from = match (self.switch_refusal(running.as_deref(), target), running) {
            (None, Some(from)) => from,
            (why, running) => {
                tracing::info!(session = %self.id, from = ?running, to = target, ?why, "not switching claude's permission mode in place");
                return false;
            }
        };
        let request_id = format!("{SWITCH_REQUEST}{}", new_uuid());
        let line = StdinLine::ControlRequest {
            request_id: request_id.clone(),
            request: ControlRequest::SetPermissionMode { mode: target },
        }
        .line();
        if let Err(error) = self.link.send_line(&line).await {
            tracing::warn!(session = %self.id, %error, "cannot ask claude to switch its permission mode");
            return false;
        }
        tracing::info!(session = %self.id, from = %from, to = target, "switching claude's permission mode in place");
        self.switch.begin(request_id.clone(), target, &from);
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
        if let Some(settled) = self.switch.answer(answer, self.cli_permission.as_deref()) {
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
                let adrift = self.switch.is_adrift();
                tracing::warn!(session = %self.id, to = %target, %why, adrift, "claude's permission mode was not switched in place; it takes a restart instead");
            }
        }
        self.pump().await;
    }

    /// Say everywhere at once that the process now runs in `target`: what it
    /// is compared against, the recipe a recovery respawns from — which would
    /// otherwise start it in the old mode — the journal the next server reads,
    /// and the mirror, which has gone on saying the old mode until now.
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
        self.runs.host.poke_feed(Source::Claude, &self.id);
    }
}

impl ClaudeCodeRuns {
    /// Tell session `id`'s resident its permission mode was picked, as
    /// `choice` says; see [`Driver::on_permission_picked`]. Nothing when no
    /// resident holds the session: the next message starts one in the mode
    /// it carries.
    pub(crate) fn permission_picked(&self, id: &str, choice: droppen_provider::PickedChoice<'_>) {
        if let Some(handle) = self.residents.lock().expect("residents poisoned").get(id) {
            let _ = handle.tx.send(Cmd::PermissionPicked {
                permission: choice.permission.to_owned(),
                beside: PickedBeside {
                    model: choice.model.map(str::to_owned),
                    effort: choice.effort.map(str::to_owned),
                },
            });
        }
    }
}

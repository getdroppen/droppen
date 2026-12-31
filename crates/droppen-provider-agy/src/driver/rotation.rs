//! Rate-limit hold queue and automatic / ahead-of-limit account rotation for
//! Antigravity (`agy`) session drivers.

use droppen_accounts::rest;
use droppen_accounts::rotation;
use droppen_accounts::store::AccountProvider;
use droppen_acp::transcript::{recent_handoff_context, Record};
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::rotation::{
    build_hold_decision, build_switch_decision, evaluate_hold, record_decision_and_alert, AheadSwitch, Choice, Hold, HoldCheck, LimitHit,
    RotationScope, SwitchPlan,
};
use droppen_provider::{LivePermission, LivePermissionPolicy};
use droppen_sessions::account::{AccountRef, RotationOutcome, RotationTrigger};
use droppen_sessions::Source;

use crate::login::agy_model_family;

use super::{Driver, Message};

const HANDOFF_CONTEXT_CHARS: usize = 6_000;

/// Outcome of attempting automatic account rotation after a rate-limit error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RotationAction {
    /// Successfully switched accounts and respawned a fresh `agy acp` process.
    Switched,
    /// No alternate account was available; entered rate-limit hold on the live process.
    Held,
    /// Rotation did not apply or cannot hold (e.g. EOF with no candidate or fatal error).
    NotHandled,
}

/// Rate-limit hold and ahead-of-limit rotation bookkeeping.
#[derive(Default)]
pub(super) struct RotationState {
    pub(super) hold: Option<Hold>,
    ahead_noted: Option<String>,
    /// What the last turn that hit a limit was asked to do, in the order it
    /// was asked, for the continuation that finishes it on another account.
    requests: Vec<String>,
}

impl RotationState {
    /// Keep what a turn was asked: `opening`, then what was steered into it.
    /// One that opened on a continuation was asked what that goes on with.
    pub(super) fn keep_requests(&mut self, opening: &Message, steered: &[Message]) {
        if !opening.is_continuation {
            self.requests.clear();
        }
        let asked = std::iter::once(opening).filter(|m| !m.is_continuation).chain(steered);
        self.requests
            .extend(asked.map(|m| m.text.trim().to_owned()).filter(|text| !text.is_empty()));
    }

    /// A turn answered: none of them is left to finish.
    pub(super) fn forget_requests(&mut self) {
        self.requests.clear();
    }

    /// The part of a continuation that repeats those requests.
    fn requests_to_complete(&self) -> String {
        match self.requests.as_slice() {
            [] => String::new(),
            [only] => format!("\n\nLast user request to complete:\n{only}"),
            several => {
                let mut said = "\n\nLast user requests to complete, in the order they were sent (a later one may change an earlier one):".to_owned();
                for (at, request) in several.iter().enumerate() {
                    said.push_str(&format!("\n\n{}. {request}", at + 1));
                }
                said
            }
        }
    }
}

impl Driver {
    pub(super) async fn try_rotate_after_limit(
        &mut self,
        verdict: &droppen_accounts::limits::Verdict,
        current_model: Option<&str>,
        switches: u8,
        failed_msg: Option<&Message>,
        allow_hold: bool,
    ) -> RotationAction {
        let Some(from_id) = self.account_id.clone() else {
            return RotationAction::NotHandled;
        };
        // Already holding against this account: suppress duplicate hold decisions,
        // keeping only a later reset time if reported.
        if let Some(hold) = self.rotation.hold.as_mut().filter(|hold| hold.account == from_id) {
            if verdict.until_ms.is_some_and(|until| hold.until_ms.is_none_or(|held| until > held)) {
                hold.until_ms = verdict.until_ms;
            }
            return RotationAction::NotHandled;
        }
        let family = agy_model_family(current_model);
        let scope = RotationScope {
            host: &self.host,
            provider: AccountProvider::Agy,
            session_id: &self.session_id,
            from_id: &from_id,
            family,
        };
        let Some((from_ref, hit, choice)) = scope.plan_after_limit(verdict, switches, rest::now_ms()).await else {
            return RotationAction::NotHandled;
        };
        let outcome = match choice {
            Choice::Switch(to_ref) => {
                if self
                    .execute_account_switch(
                        SwitchPlan {
                            from: &from_ref,
                            to: &to_ref,
                            hit: &hit,
                            trigger: RotationTrigger::Limit,
                            ahead: None,
                        },
                        switches,
                        failed_msg,
                    )
                    .await
                {
                    return RotationAction::Switched;
                }
                if self.fatal.is_some() {
                    return RotationAction::NotHandled;
                }
                RotationOutcome::NoCandidate
            }
            Choice::Nowhere(outcome) => outcome,
        };
        if !allow_hold {
            return RotationAction::NotHandled;
        }
        self.enter_hold(from_ref, &hit, switches, outcome).await;
        RotationAction::Held
    }

    pub(super) async fn maybe_rotate_ahead(&mut self, current_model: Option<&str>) {
        let Some(from_id) = self.account_id.clone() else { return };
        let Some(threshold) = rotation::ahead_threshold_from_env() else { return };
        if self.rotation.hold.is_some() || self.runtime.client.has_running_terminals() {
            return;
        }
        let family = agy_model_family(current_model);
        let scope = RotationScope {
            host: &self.host,
            provider: AccountProvider::Agy,
            session_id: &self.session_id,
            from_id: &from_id,
            family,
        };
        let (from_ref, to_ref, near) = match scope
            .plan_ahead_switch(threshold, false, &mut self.rotation.ahead_noted, rest::now_ms())
            .await
        {
            Some(AheadSwitch::Move(from_ref, to_ref, near)) => (from_ref, to_ref, near),
            // Nowhere to go: said in the session, not only in the log, so a
            // user whose account is running out does not find out when it
            // has; once a window, not at every quiet point after.
            Some(AheadSwitch::Stuck(from_ref, near)) => {
                if self.host.stuck_notices.first(&self.session_id, &from_ref.id, &near, rest::now_ms()) {
                    let until = rotation::until_text_local(near.resets_at_ms);
                    let notice = rotation::ahead_stuck_notice(&from_ref.label, &near, until.as_deref());
                    self.append_records(&[Record::Notice { message: &notice }.stamped()]).await;
                    self.host.poke_feed(Source::Agy, &self.session_id);
                }
                return;
            }
            None => return,
        };
        let hit = LimitHit::new(near.class, &near.scope, near.resets_at_ms);
        let _ = self
            .execute_account_switch(
                SwitchPlan {
                    from: &from_ref,
                    to: &to_ref,
                    hit: &hit,
                    trigger: RotationTrigger::Ahead,
                    ahead: Some(&near),
                },
                0,
                None,
            )
            .await;
    }

    async fn execute_account_switch(&mut self, plan: SwitchPlan<'_>, switches: u8, failed_msg: Option<&Message>) -> bool {
        if let Err(error) = self
            .host
            .accounts
            .bind_session_account(&self.session_id, Some(&plan.to.id), AccountProvider::Agy)
            .await
        {
            tracing::warn!(session = %self.session_id, %error, "cannot rebind AGY session during rotation");
            return false;
        }
        let live_mode = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_permission();
        let target_turbo = match self.host.live_permission(
            Source::Agy,
            &self.session_id,
            None,
            live_mode.as_deref(),
            LivePermissionPolicy::ApplyNonWidening,
        ) {
            LivePermission::Stored(stored) => stored == TURBO_PERMISSION,
            LivePermission::KeepLive | LivePermission::Explicit(_) => self.turbo,
        };
        if let Err(error) = self.respawn(Some(plan.to.id.clone()), target_turbo, true, false).await {
            tracing::warn!(session = %self.session_id, %error, "cannot respawn AGY process on target account");
            let _ = self
                .host
                .accounts
                .bind_session_account(&self.session_id, Some(&plan.from.id), AccountProvider::Agy)
                .await;
            return false;
        }

        let (decision, notice_text) = build_switch_decision(&self.session_id, plan, 0);
        self.append_records(&[Record::Notice { message: &notice_text }.stamped()]).await;
        record_decision_and_alert(&self.host, Source::Agy, &decision, &notice_text);

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.turn_started_at = None;
            for queued in &mut guard.queue {
                queued.account = Some(plan.to.id.clone());
            }
        }
        self.host.poke_feed(Source::Agy, &self.session_id);

        // For a limit hit, push a continuation carrying recent context so the
        // new account finishes the interrupted turn seamlessly.
        if plan.trigger == RotationTrigger::Limit {
            let mut prompt = rotation::continuation_prompt(&plan.from.label, &plan.to.label, &plan.hit.reason, plan.hit.until.as_deref(), &[]);
            if let Some(recap) = recent_handoff_context(self.transcript.path(), HANDOFF_CONTEXT_CHARS).await {
                prompt.push_str("\n\nRecent conversation context before account switch:\n");
                prompt.push_str(&recap);
            }
            if failed_msg.is_some() {
                prompt.push_str(&self.rotation.requests_to_complete());
            }
            let cont = Message {
                id: droppen_provider::common::new_uuid(),
                text: prompt,
                images: Vec::new(),
                files: Vec::new(),
                model: failed_msg.and_then(|m| m.model.clone()),
                effort: failed_msg.and_then(|m| m.effort.clone()),
                // Preserve the interrupted turn's mode for `KeepLive` (e.g.
                // explicit `plan` with no stored pick), while marking
                // `explicit_permission: false` so a stored pick governs it.
                permission: failed_msg.and_then(|m| m.permission.clone()),
                explicit_permission: false,
                account: Some(plan.to.id.clone()),
                pinned_account: false,
                switches: switches.saturating_add(1),
                is_continuation: true,
            };
            self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.push_front(cont);
            self.pump().await;
        }
        true
    }

    async fn enter_hold(&mut self, from: AccountRef, hit: &LimitHit, switches: u8, outcome: RotationOutcome) {
        self.rotation.hold = Some(Hold::from_limit(&from, hit, switches));
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.turn_started_at = None;
            guard.holding = true;
        }
        self.host.poke_feed(Source::Agy, &self.session_id);
        let (decision, notice) = build_hold_decision(&self.session_id, &from, hit, outcome);
        self.append_records(&[Record::Notice { message: &notice }.stamped()]).await;
        record_decision_and_alert(&self.host, Source::Agy, &decision, &notice);
    }

    pub(super) async fn try_release_hold(&mut self) {
        let Some(hold) = self.rotation.hold.clone() else { return };
        let current_model = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model();
        let family = agy_model_family(current_model.as_deref());
        match evaluate_hold(
            &self.host,
            AccountProvider::Agy,
            &self.session_id,
            self.account_id.as_deref(),
            &hold,
            family,
            rest::now_ms(),
        )
        .await
        {
            HoldCheck::StillHolding => {}
            HoldCheck::AccountChanged => {
                self.rotation.hold = None;
                self.set_holding(false);
                self.pump().await;
            }
            HoldCheck::Lift => {
                self.rotation.hold = None;
                self.set_holding(false);
                if hold.continue_failed {
                    let cont = Message {
                        id: droppen_provider::common::new_uuid(),
                        text: rotation::resumed_prompt(&hold.label),
                        images: Vec::new(),
                        files: Vec::new(),
                        model: None,
                        effort: None,
                        permission: None,
                        explicit_permission: false,
                        account: Some(hold.account.clone()),
                        pinned_account: false,
                        switches: hold.switches,
                        is_continuation: true,
                    };
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.push_front(cont);
                }
                self.pump().await;
            }
            HoldCheck::Switch(to_ref, hit) => {
                let from_ref = AccountRef {
                    id: hold.account.clone(),
                    label: hold.label.clone(),
                };
                self.rotation.hold = None;
                self.set_holding(false);
                if !self
                    .execute_account_switch(
                        SwitchPlan {
                            from: &from_ref,
                            to: &to_ref,
                            hit: &hit,
                            trigger: RotationTrigger::Limit,
                            ahead: None,
                        },
                        hold.switches,
                        None,
                    )
                    .await
                    && self.fatal.is_none()
                {
                    self.rotation.hold = Some(hold);
                    self.set_holding(true);
                }
            }
        }
    }

    pub(super) fn set_holding(&self, holding: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).holding = holding;
    }
}

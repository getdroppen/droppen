//! Shared account rotation planning, hold evaluation, and decision recording
//! for multi-account providers (`droppen-provider-claude-code`,
//! `droppen-provider-agy`).

use droppen_accounts::limits::Verdict;
use droppen_accounts::quota::UsageLogin;
use droppen_accounts::rest;
use droppen_accounts::rotation::{self, AheadGuards, AheadPlan, Decision, Near, Plan};
use droppen_accounts::store::AccountProvider;
use droppen_sessions::account::{AccountRef, LimitClass, RotationOutcome, RotationTrigger};
use droppen_sessions::Source;

use crate::RunHost;

/// A queue held after an account hit a rate limit with no candidate available.
///
/// Serialized verbatim on Claude's run journal (`ClaudeRun::hold`) and held
/// in-memory by Antigravity drivers so both providers share identical hold
/// semantics.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hold {
    /// The account that refused.
    pub account: String,
    /// Its display label, for the continuation prompt when the hold lifts.
    pub label: String,
    /// The limit class (`session`, `weekly`, ...).
    pub class: LimitClass,
    /// The limit scope (`all`, family name, ...).
    pub scope: String,
    /// When the limit lifts (epoch milliseconds), if known.
    pub until_ms: Option<i64>,
    /// How many switches the failed message's chain has had, for the cap.
    pub switches: u8,
    /// Whether the failed message still needs a continuation prompt on lift.
    pub continue_failed: bool,
}

impl Hold {
    /// Construct a new hold entry after a limit hit with no available switch target.
    pub fn from_limit(from: &AccountRef, hit: &LimitHit, switches: u8) -> Self {
        Self {
            account: from.id.clone(),
            label: from.label.clone(),
            class: hit.class,
            scope: hit.scope.clone(),
            until_ms: hit.until_ms,
            switches,
            continue_failed: true,
        }
    }
}

/// Build a [`Decision`] and user-visible notice for an account switch (reactive or ahead-of-limit).
#[allow(clippy::too_many_arguments)]
pub fn build_switch_decision(
    session_id: &str,
    from: &AccountRef,
    to: &AccountRef,
    hit: &LimitHit,
    interrupted_tasks: u32,
    trigger: RotationTrigger,
    ahead: Option<&Near>,
) -> (Decision, String) {
    let decision = Decision {
        session_id: session_id.to_string(),
        at_ms: rest::now_ms(),
        from: from.clone(),
        to: to.clone(),
        class: hit.class,
        scope: hit.scope.clone(),
        until_ms: hit.until_ms,
        interrupted_tasks,
        outcome: RotationOutcome::Switched,
        trigger,
        used_percent: ahead.map(|near| near.used_percent),
    };
    let notice = match ahead {
        Some(near) => rotation::ahead_notice(&from.label, &to.label, near, hit.until.as_deref()),
        None => rotation::notice(
            RotationOutcome::Switched,
            &from.label,
            &to.label,
            &hit.reason,
            hit.until.as_deref(),
        ),
    };
    (decision, notice)
}

/// Build a [`Decision`] and user-visible notice for holding a queue after a limit hit.
pub fn build_hold_decision(
    session_id: &str,
    from: &AccountRef,
    hit: &LimitHit,
    outcome: RotationOutcome,
) -> (Decision, String) {
    let decision = Decision {
        session_id: session_id.to_string(),
        at_ms: rest::now_ms(),
        from: from.clone(),
        to: from.clone(),
        class: hit.class,
        scope: hit.scope.clone(),
        until_ms: hit.until_ms,
        interrupted_tasks: 0,
        outcome,
        trigger: RotationTrigger::Limit,
        used_percent: None,
    };
    let notice = rotation::notice(outcome, &from.label, &from.label, &hit.reason, hit.until.as_deref());
    (decision, notice)
}

/// A limit that triggered a rotation, worded once for logs, alerts, and
/// continuation prompts.
#[derive(Debug, Clone)]
pub struct LimitHit {
    /// The limit class.
    pub class: LimitClass,
    /// The limit scope.
    pub scope: String,
    /// When the limit lifts (epoch milliseconds), if known.
    pub until_ms: Option<i64>,
    /// Human-readable reason from [`rotation::reason`].
    pub reason: String,
    /// Human-readable local reset time from [`rotation::until_text_local`].
    pub until: Option<String>,
}

impl LimitHit {
    /// Build a worded limit hit from its class, scope, and optional reset time.
    pub fn new(class: LimitClass, scope: &str, until_ms: Option<i64>) -> Self {
        Self {
            class,
            scope: scope.to_string(),
            until_ms,
            reason: rotation::reason(class, scope),
            until: rotation::until_text_local(until_ms),
        }
    }
}

/// [`rotation::Plan`] with its target account resolved to an [`AccountRef`].
pub enum Choice {
    /// Switch to the named pool account.
    Switch(AccountRef),
    /// Hold the queue (`NoCandidate` or `CapReached`).
    Nowhere(RotationOutcome),
}

/// Choose the next account for `session_id` limited on `from_id`.
pub async fn choose_account(
    host: &RunHost,
    provider: AccountProvider,
    session_id: &str,
    from_id: &str,
    family: Option<&str>,
    switches: u8,
    now_ms: i64,
) -> Choice {
    let bound = host.accounts.session_account_id_for(session_id, provider).await;
    let pool = rotation::pool_of(&host.accounts, &host.quota, provider).await;
    match rotation::choose(&pool, from_id, bound.as_deref(), family, switches, now_ms) {
        Plan::Switch(id) => Choice::Switch(rotation::account_ref(&pool, &id)),
        Plan::NoCandidate => Choice::Nowhere(RotationOutcome::NoCandidate),
        Plan::CapReached => Choice::Nowhere(RotationOutcome::CapReached),
    }
}

/// Evaluate whether a limit `verdict` on `from_id` triggers a rotation, and if
/// so return `(from_ref, hit, choice)`.
#[allow(clippy::too_many_arguments)]
pub async fn plan_after_limit(
    host: &RunHost,
    provider: AccountProvider,
    session_id: &str,
    from_id: &str,
    verdict: &Verdict,
    family: Option<&str>,
    switches: u8,
    now_ms: i64,
) -> Option<(AccountRef, LimitHit, Choice)> {
    let from = host.accounts.get(from_id).await;
    let bound = host.accounts.session_account_id_for(session_id, provider).await;
    let rebound = bound.as_deref().is_some_and(|b| b != from_id);
    if !rotation::triggers(host.accounts.logins(), verdict.class, from.as_ref(), rebound) {
        return None;
    }
    let from = from?;
    let until_ms = host
        .accounts
        .limit_log()
        .rest_until(from_id, &verdict.scope, now_ms)
        .flatten()
        .or(verdict.until_ms);
    let hit = LimitHit::new(verdict.class, &verdict.scope, until_ms);
    let from_ref = AccountRef {
        id: from.id,
        label: from.label,
    };
    let choice = choose_account(host, provider, session_id, &from_ref.id, family, switches, now_ms).await;
    Some((from_ref, hit, choice))
}

/// Result of checking a held session's status at a quiet point.
pub enum HoldCheck {
    /// Still resting with no candidate account available.
    StillHolding,
    /// The live process is already on a different account than the hold.
    AccountChanged,
    /// The held account's rest has lapsed or been cleared.
    Lift,
    /// Another pool account freed up and can take the session.
    Switch(AccountRef, LimitHit),
}

/// Evaluate whether `hold` should stay held, clear because the process moved,
/// lift on the same account, or switch to a newly available pool account.
pub async fn evaluate_hold(
    host: &RunHost,
    provider: AccountProvider,
    session_id: &str,
    live_account: Option<&str>,
    hold: &Hold,
    family: Option<&str>,
    now_ms: i64,
) -> HoldCheck {
    if live_account != Some(hold.account.as_str()) {
        return HoldCheck::AccountChanged;
    }
    let lapsed = hold.until_ms.is_some_and(|until| now_ms >= until);
    let resting = host
        .accounts
        .limit_log()
        .rest_until(&hold.account, &hold.scope, now_ms)
        .is_some();
    if lapsed || !resting {
        return HoldCheck::Lift;
    }
    match choose_account(host, provider, session_id, &hold.account, family, hold.switches, now_ms).await {
        Choice::Switch(to) => HoldCheck::Switch(to, LimitHit::new(hold.class, &hold.scope, hold.until_ms)),
        Choice::Nowhere(_) => HoldCheck::StillHolding,
    }
}

/// Evaluate whether `session_id` should proactively rotate off `from_id` ahead
/// of an approaching quota limit.
///
/// Performs the cheap single-account `near_window` check first, verifies the
/// session is still bound to `from_id`, consults both `last_ahead_ms` and
/// `bound_by_hand_ms` from the rotation log, and deduplicates `NoCandidate`
/// info logs via `ahead_noted`.
#[allow(clippy::too_many_arguments)]
pub async fn plan_ahead_switch(
    host: &RunHost,
    provider: AccountProvider,
    session_id: &str,
    from_id: &str,
    family: Option<&str>,
    threshold: f64,
    background: bool,
    ahead_noted: &mut Option<String>,
    now_ms: i64,
) -> Option<(AccountRef, AccountRef, Near)> {
    let own: Vec<rotation::Window> = host
        .quota
        .cached(&UsageLogin::Account(from_id.to_string()))
        .windows
        .iter()
        .map(rotation::Window::from_quota)
        .collect();
    rotation::near_window(&own, family, threshold, now_ms)?;

    let bound = host.accounts.session_account_id_for(session_id, provider).await;
    if bound.as_deref() != Some(from_id) {
        return None;
    }
    let log = host.accounts.rotation_log();
    let guards = AheadGuards {
        background,
        last_ahead_ms: log.last_ahead_ms(session_id),
        bound_by_hand_ms: log.bound_by_hand_ms(session_id),
    };
    let pool = rotation::pool_of(&host.accounts, &host.quota, provider).await;
    match rotation::plan_ahead(&pool, from_id, family, threshold, guards, now_ms) {
        AheadPlan::Stay => None,
        AheadPlan::Defer(near, why) => {
            tracing::debug!(
                session = %session_id,
                account = %from_id,
                window = %near.label,
                used = near.used_percent,
                ?why,
                "a window of this session's account is about to run out; not moving it yet"
            );
            None
        }
        AheadPlan::NoCandidate(near) => {
            let crossing = format!("{from_id} {} {}", near.label, near.resets_at_ms.unwrap_or_default());
            if ahead_noted.as_deref() != Some(crossing.as_str()) {
                tracing::info!(
                    session = %session_id,
                    account = %from_id,
                    window = %near.label,
                    used = near.used_percent,
                    threshold,
                    "a window of this session's account is about to run out and no pool account is known to have room; staying"
                );
                *ahead_noted = Some(crossing);
            }
            None
        }
        AheadPlan::Switch(to, near) => Some((rotation::account_ref(&pool, from_id), rotation::account_ref(&pool, &to), near)),
    }
}

/// Persist `decision` to the rotation log, emit a structured log entry, and
/// fan out a rotation alert (returning the recorded row id, if persisted).
pub fn record_decision_and_alert(host: &RunHost, source: Source, decision: &Decision, notice: &str) -> Option<i64> {
    let id = match host.accounts.rotation_log().record(decision) {
        Ok(id) => Some(id),
        Err(error) => {
            tracing::warn!(session = %decision.session_id, %error, "cannot record an account rotation");
            None
        }
    };
    tracing::info!(
        session = %decision.session_id,
        from = %decision.from.id,
        to = %decision.to.id,
        class = decision.class.as_str(),
        scope = %decision.scope,
        until = decision.until_ms.map(rest::iso_ms).as_deref().unwrap_or("-"),
        interrupted = decision.interrupted_tasks,
        outcome = decision.outcome.as_str(),
        trigger = decision.trigger.as_str(),
        used = ?decision.used_percent,
        "decided an account rotation"
    );
    let ahead_burst = decision.trigger == droppen_sessions::account::RotationTrigger::Ahead
        && !crate::first_ahead_push(&decision.from.id, &decision.to.id, std::time::Instant::now());
    if !ahead_burst {
        if let Some(alerts) = host.alerts.get() {
            alerts.rotation(
                host.paths.clone(),
                source,
                decision.session_id.clone(),
                decision.outcome,
                decision.trigger,
                notice.to_string(),
            );
        }
    }
    host.announce(source, &decision.session_id);
    id
}

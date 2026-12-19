//! Shared account rotation planning, hold evaluation, and decision recording
//! for multi-account providers (`droppen-provider-claude-code`,
//! `droppen-provider-agy`).

use droppen_accounts::limits::Verdict;
use droppen_accounts::quota::UsageLogin;
use droppen_accounts::rest;
use droppen_accounts::rotation::{self, AheadGuards, AheadPlan, Decision, Near, Plan};
use droppen_accounts::store::{AccountKind, AccountProvider};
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

/// Accounts, limit context, and trigger describing a planned account switch.
#[derive(Debug, Clone, Copy)]
pub struct SwitchPlan<'a> {
    /// Account the session is leaving.
    pub from: &'a AccountRef,
    /// Account the session is moving to.
    pub to: &'a AccountRef,
    /// Limit that caused or motivated the switch.
    pub hit: &'a LimitHit,
    /// Whether the switch was reactive (`Limit`) or proactive (`Ahead`).
    pub trigger: RotationTrigger,
    /// Approaching quota window for proactive switches, or `None` for reactive ones.
    pub ahead: Option<&'a Near>,
}

/// Build a [`Decision`] and user-visible notice for an account switch (reactive or ahead-of-limit).
pub fn build_switch_decision(session_id: &str, plan: SwitchPlan<'_>, interrupted_tasks: u32) -> (Decision, String) {
    let decision = Decision {
        session_id: session_id.to_string(),
        at_ms: rest::now_ms(),
        from: plan.from.clone(),
        to: plan.to.clone(),
        class: plan.hit.class,
        scope: plan.hit.scope.clone(),
        until_ms: plan.hit.until_ms,
        interrupted_tasks,
        outcome: RotationOutcome::Switched,
        trigger: plan.trigger,
        used_percent: plan.ahead.map(|near| near.used_percent),
    };
    let notice = match plan.ahead {
        Some(near) => rotation::ahead_notice(&plan.from.label, &plan.to.label, near, plan.hit.until.as_deref()),
        None => rotation::notice(
            RotationOutcome::Switched,
            &plan.from.label,
            &plan.to.label,
            &plan.hit.reason,
            plan.hit.until.as_deref(),
        ),
    };
    (decision, notice)
}

/// Build a [`Decision`] and user-visible notice for holding a queue after a limit hit.
pub fn build_hold_decision(session_id: &str, from: &AccountRef, hit: &LimitHit, outcome: RotationOutcome) -> (Decision, String) {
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

/// Build the mid-session rotation pool for `provider`.
///
/// Claude sessions cannot move mid-conversation between the user's `~/.claude`
/// (`AccountKind::Local`) and the instance's managed `CLAUDE_CONFIG_DIR` root,
/// so `Local` accounts are filtered out of Claude mid-session rotation (they
/// still participate in new-session placement). Antigravity keeps transcripts
/// under Droppen's own directory and rotates `Local` seamlessly mid-session.
async fn mid_session_pool(host: &RunHost, provider: AccountProvider) -> Vec<rotation::PoolAccount> {
    let mut pool = rotation::pool_of(&host.accounts, &host.quota, provider).await;
    if provider == AccountProvider::Claude {
        pool.retain(|account| account.kind != AccountKind::Local);
    }
    pool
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
    let pool = mid_session_pool(host, provider).await;
    match rotation::PoolView::new(&pool, family, now_ms).choose(from_id, bound.as_deref(), switches) {
        Plan::Switch(id) => Choice::Switch(rotation::account_ref(&pool, &id)),
        Plan::NoCandidate => Choice::Nowhere(RotationOutcome::NoCandidate),
        Plan::CapReached => Choice::Nowhere(RotationOutcome::CapReached),
    }
}

/// Shared session and account context for planning a mid-session rotation.
#[derive(Clone, Copy)]
pub struct RotationScope<'a> {
    /// Shared provider host carrying accounts, quota cache, and logs.
    pub host: &'a RunHost,
    /// Provider whose account pool is being consulted.
    pub provider: AccountProvider,
    /// Identifier of the session being evaluated.
    pub session_id: &'a str,
    /// Account identifier the session is currently running on.
    pub from_id: &'a str,
    /// Model family used to scope per-family limits and quota windows, if known.
    pub family: Option<&'a str>,
}

impl<'a> RotationScope<'a> {
    /// Evaluate whether a limit `verdict` on `from_id` triggers a rotation, and if
    /// so return `(from_ref, hit, choice)`.
    pub async fn plan_after_limit(&self, verdict: &Verdict, switches: u8, now_ms: i64) -> Option<(AccountRef, LimitHit, Choice)> {
        let from = self.host.accounts.get(self.from_id).await;
        if self.provider == AccountProvider::Claude && from.as_ref().is_some_and(|a| a.kind == AccountKind::Local) {
            return None;
        }
        let bound = self.host.accounts.session_account_id_for(self.session_id, self.provider).await;
        let rebound = bound.as_deref().is_some_and(|b| b != self.from_id);
        if !rotation::triggers(self.host.accounts.logins(), verdict.class, from.as_ref(), rebound) {
            return None;
        }
        let from = from?;
        let until_ms = self
            .host
            .accounts
            .limit_log()
            .rest_until(self.from_id, &verdict.scope, now_ms)
            .flatten()
            .or(verdict.until_ms);
        let hit = LimitHit::new(verdict.class, &verdict.scope, until_ms);
        let from_ref = AccountRef {
            id: from.id,
            label: from.label,
        };
        let choice = choose_account(self.host, self.provider, self.session_id, &from_ref.id, self.family, switches, now_ms).await;
        Some((from_ref, hit, choice))
    }

    /// Evaluate whether `session_id` should proactively rotate off `from_id` ahead
    /// of an approaching quota limit.
    ///
    /// Performs the cheap single-account `near_window` check first, verifies the
    /// session is still bound to `from_id`, consults both `last_ahead_ms` and
    /// `bound_by_hand_ms` from the rotation log, and deduplicates `NoCandidate`
    /// info logs via `ahead_noted`.
    pub async fn plan_ahead_switch(&self, threshold: f64, is_background: bool, ahead_noted: &mut Option<String>, now_ms: i64) -> Option<AheadSwitch> {
        let own: Vec<rotation::Window> = self
            .host
            .quota
            .cached(&UsageLogin::Account(self.from_id.to_string()))
            .windows
            .iter()
            .map(rotation::Window::from_quota)
            .collect();
        rotation::near_window(&own, self.family, threshold, now_ms)?;

        if self.provider == AccountProvider::Claude
            && self
                .host
                .accounts
                .get(self.from_id)
                .await
                .is_some_and(|account| account.kind == AccountKind::Local)
        {
            return None;
        }
        let bound = self.host.accounts.session_account_id_for(self.session_id, self.provider).await;
        if bound.as_deref() != Some(self.from_id) {
            return None;
        }
        let log = self.host.accounts.rotation_log();
        let guards = AheadGuards {
            background: is_background,
            last_ahead_ms: log.last_ahead_ms(self.session_id),
            bound_by_hand_ms: log.bound_by_hand_ms(self.session_id),
        };
        let pool = mid_session_pool(self.host, self.provider).await;
        match rotation::PoolView::new(&pool, self.family, now_ms).plan_ahead(self.from_id, threshold, guards) {
            AheadPlan::Stay => None,
            AheadPlan::Defer(near, why) => {
                tracing::debug!(
                    session = %self.session_id,
                    account = %self.from_id,
                    window = %near.label,
                    used = near.used_percent,
                    ?why,
                    "a window of this session's account is about to run out; not moving it yet"
                );
                None
            }
            AheadPlan::NoCandidate(near) => {
                let crossing = format!("{} {} {}", self.from_id, near.label, near.resets_at_ms.unwrap_or_default());
                if ahead_noted.as_deref() != Some(crossing.as_str()) {
                    tracing::info!(
                        session = %self.session_id,
                        account = %self.from_id,
                        window = %near.label,
                        used = near.used_percent,
                        threshold,
                        "a window of this session's account is about to run out and no pool account is known to have room; staying"
                    );
                    *ahead_noted = Some(crossing);
                }
                Some(AheadSwitch::Stuck(rotation::account_ref(&pool, self.from_id), near))
            }
            AheadPlan::Switch(to, near) => Some(AheadSwitch::Move(
                rotation::account_ref(&pool, self.from_id),
                rotation::account_ref(&pool, &to),
                near,
            )),
        }
    }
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
    let resting = host.accounts.limit_log().rest_until(&hold.account, &hold.scope, now_ms).is_some();
    if lapsed || !resting {
        return HoldCheck::Lift;
    }
    match choose_account(host, provider, session_id, &hold.account, family, hold.switches, now_ms).await {
        Choice::Switch(to) => HoldCheck::Switch(to, LimitHit::new(hold.class, &hold.scope, hold.until_ms)),
        Choice::Nowhere(_) => HoldCheck::StillHolding,
    }
}

/// What [`RotationScope::plan_ahead_switch`] decided, when there is something to do.
pub enum AheadSwitch {
    /// Move the session from the first account to the second ahead of `Near`.
    Move(AccountRef, AccountRef, Near),
    /// A window of the session's account is about to run out and no pool
    /// account is known to have room: the session stays, and its user is to
    /// be told, once a window ([`StuckNotices`]).
    Stuck(AccountRef, Near),
}

/// Two readings of a window whose resets are this close are of one window:
/// a probe's reset time drifts by seconds, the next window's is hours on.
const SAME_WINDOW_MS: i64 = 15 * 60 * 1000;

/// The most windows [`StuckNotices`] remembers telling of.
const STUCK_NOTICES_MAX: usize = 4096;

/// What each session was told of its account's windows about to run out with
/// nowhere to move ahead to ([`AheadSwitch::Stuck`]), so it is told once a
/// window, not at every quiet point after: by session, account and window,
/// with when that window resets. On the [`RunHost`], so a session that exits
/// when idle and starts again for its next message is still the one told;
/// only a provider that tells its sessions asks.
#[derive(Default)]
pub struct StuckNotices {
    told: std::sync::Mutex<std::collections::HashMap<(String, String, String), Told>>,
}

/// One window a session was told of.
#[derive(Debug, Clone, Copy)]
struct Told {
    /// When the window resets, as last read.
    resets_at_ms: Option<i64>,
    /// When the session was told.
    at_ms: i64,
}

impl StuckNotices {
    /// Whether session `session_id` is yet to be told that `near`, a window of
    /// account `account_id`'s, is about to run out with nowhere to move to.
    /// Once it is, it has been: until that window resets, or the record is
    /// full and its turn to go comes, windows that reset already first.
    pub fn first(&self, session_id: &str, account_id: &str, near: &Near, now_ms: i64) -> bool {
        let key = (session_id.to_string(), account_id.to_string(), near.label.clone());
        let mut told = self.told.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(said) = told.get_mut(&key).filter(|said| same_window(said.resets_at_ms, near.resets_at_ms)) {
            said.resets_at_ms = near.resets_at_ms;
            return false;
        }
        if told.len() >= STUCK_NOTICES_MAX && !told.contains_key(&key) {
            told.retain(|_, said| said.resets_at_ms.is_none_or(|at| at > now_ms));
            if told.len() >= STUCK_NOTICES_MAX {
                if let Some(oldest) = told.iter().min_by_key(|(_, said)| said.at_ms).map(|(key, _)| key.clone()) {
                    told.remove(&oldest);
                }
            }
        }
        told.insert(
            key,
            Told {
                resets_at_ms: near.resets_at_ms,
                at_ms: now_ms,
            },
        );
        true
    }
}

/// Whether two readings' resets are of one window ([`SAME_WINDOW_MS`]).
fn same_window(said: Option<i64>, now: Option<i64>) -> bool {
    match (said, now) {
        (Some(said), Some(now)) => said.abs_diff(now) <= SAME_WINDOW_MS.unsigned_abs(),
        (None, None) => true,
        _ => false,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use droppen_accounts::login::Logins;
    use droppen_accounts::quota::QuotaCache;
    use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
    use droppen_instance::instance::InstanceDirs;
    use droppen_instance::paths::Paths;

    use crate::{InjectionRegistry, SpawnDecoration};

    struct NoopDecoration;
    impl SpawnDecoration for NoopDecoration {
        fn decorate<'a>(
            &'a self,
            _source: Source,
            _id: &'a str,
            _env: &'a mut droppen_base::process_env::Env,
        ) -> futures_util::future::BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    struct RotatingLogin(Arc<dyn droppen_accounts::login::Login>);
    impl droppen_accounts::login::Login for RotatingLogin {
        fn spawn_env(
            &self,
            kind: AccountKind,
            secret: &str,
            env: &[droppen_base::env_block::EnvVar],
        ) -> Result<droppen_accounts::store::AccountLaunch, droppen_accounts::store::AccountError> {
            self.0.spawn_env(kind, secret, env)
        }
        fn verify<'a>(
            &'a self,
            paths: &'a Paths,
            launch: &'a droppen_accounts::store::AccountLaunch,
            secrets: &'a [&'a str],
        ) -> futures_util::future::BoxFuture<'a, droppen_accounts::verify::Verdict> {
            self.0.verify(paths, launch, secrets)
        }
        fn rotates(&self) -> bool {
            true
        }
    }

    fn test_host() -> (tempfile::TempDir, Arc<RunHost>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        let instance = InstanceDirs::new(&paths.data_dir(), "default").expect("instance dirs");
        let stand_ins = Logins::stand_ins();
        let logins = Logins {
            claude: Arc::new(RotatingLogin(stand_ins.claude)),
            codex: stand_ins.codex,
            agy: Arc::new(RotatingLogin(stand_ins.agy)),
        };
        let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
        let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
        let reg = InjectionRegistry::new(paths, &instance, accounts, quota, Arc::new(NoopDecoration));
        (dir, reg.host.clone())
    }

    /// Create Claude Local + Managed A + resting Managed B, returning `(local_id, managed_a_id)`.
    async fn setup_claude_accounts(host: &RunHost, verdict: &Verdict, now: i64) -> (String, String) {
        let claude_local = host
            .accounts
            .create("Claude Local", AccountProvider::Claude, Credential::Local)
            .await
            .expect("claude local");
        let claude_a = host
            .accounts
            .create("Claude A", AccountProvider::Claude, Credential::Oauth("sk-ant-a".into()))
            .await
            .expect("claude a");
        let claude_b = host
            .accounts
            .create("Claude B", AccountProvider::Claude, Credential::Oauth("sk-ant-b".into()))
            .await
            .expect("claude b");

        // Rest Claude B so only Claude Local would remain as a candidate for Claude A.
        host.accounts
            .limit_log()
            .record(
                &rest::Observation {
                    account_id: claude_b.id.clone(),
                    session_id: Some("s0".into()),
                    source: "claude:result",
                    model: None,
                    verdict: verdict.clone(),
                    reason: "limit".into(),
                    raw: "limit".into(),
                    may_rest: true,
                },
                now,
            )
            .expect("record rest");

        (claude_local.id, claude_a.id)
    }

    /// Claude mid-session rotation hard-filters `AccountKind::Local` (neither
    /// rotating off `Local` nor onto `Local`), whereas Antigravity `Local`
    /// participates seamlessly in mid-session rotation in both directions.
    #[tokio::test]
    async fn claude_mid_session_rotation_excludes_local_while_agy_rotates_seamlessly() {
        let (_dir, host) = test_host();
        let now = 1_800_000_000_000i64;
        let verdict = Verdict {
            class: droppen_sessions::account::LimitClass::Session,
            scope: "all".into(),
            until_ms: Some(now + 3_600_000),
        };

        // --- Claude: Local + Managed A + resting Managed B ---
        let (claude_local_id, claude_a_id) = setup_claude_accounts(&host, &verdict, now).await;

        // 1. From Claude Local: MUST NOT rotate off Local (returns None).
        host.accounts
            .bind_session_account("s-claude-local", Some(&claude_local_id), AccountProvider::Claude)
            .await
            .expect("bind local");
        assert!(
            RotationScope {
                host: &host,
                provider: AccountProvider::Claude,
                session_id: "s-claude-local",
                from_id: &claude_local_id,
                family: None,
            }
            .plan_after_limit(&verdict, 0, now)
            .await
            .is_none(),
            "Claude Local must never mid-session rotate off Local"
        );

        // 2. From Claude A (with B resting and Local healthy): MUST NOT rotate onto Local.
        host.accounts
            .bind_session_account("s-claude-a", Some(&claude_a_id), AccountProvider::Claude)
            .await
            .expect("bind a");
        let (_, _, choice_a) = RotationScope {
            host: &host,
            provider: AccountProvider::Claude,
            session_id: "s-claude-a",
            from_id: &claude_a_id,
            family: None,
        }
        .plan_after_limit(&verdict, 0, now)
        .await
        .expect("plan for managed session");
        assert!(
            matches!(choice_a, Choice::Nowhere(_)),
            "Claude managed session must never mid-session rotate onto Local"
        );

        // --- AGY: Local + NativeLogin ---
        let agy_local = host
            .accounts
            .create("AGY Local", AccountProvider::Agy, Credential::Local)
            .await
            .expect("agy local");
        let agy_native = host
            .accounts
            .create("AGY Work", AccountProvider::Agy, Credential::NativeLogin)
            .await
            .expect("agy native");

        // 3. AGY Local -> AGY NativeLogin rotates seamlessly.
        host.accounts
            .bind_session_account("s-agy-1", Some(&agy_local.id), AccountProvider::Agy)
            .await
            .expect("bind agy local");
        let (_, _, agy_from_local) = RotationScope {
            host: &host,
            provider: AccountProvider::Agy,
            session_id: "s-agy-1",
            from_id: &agy_local.id,
            family: None,
        }
        .plan_after_limit(&verdict, 0, now)
        .await
        .expect("agy plan from local");
        assert!(
            matches!(agy_from_local, Choice::Switch(ref to) if to.id == agy_native.id),
            "AGY Local must rotate seamlessly to NativeLogin"
        );

        // 4. AGY NativeLogin -> AGY Local rotates seamlessly.
        host.accounts
            .bind_session_account("s-agy-2", Some(&agy_native.id), AccountProvider::Agy)
            .await
            .expect("bind agy native");
        let (_, _, agy_to_local) = RotationScope {
            host: &host,
            provider: AccountProvider::Agy,
            session_id: "s-agy-2",
            from_id: &agy_native.id,
            family: None,
        }
        .plan_after_limit(&verdict, 0, now)
        .await
        .expect("agy plan to local");
        assert!(
            matches!(agy_to_local, Choice::Switch(ref to) if to.id == agy_local.id),
            "AGY NativeLogin must rotate seamlessly to Local"
        );
    }
}

#[cfg(test)]
mod stuck_tests;

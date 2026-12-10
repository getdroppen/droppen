//! Start-time account and model placement for sessions that do not name an account, plus rotation pool assembly.

use std::sync::Arc;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use super::policy::{ahead_threshold_from_env, candidates, default_for_new_session, rest_covers, PoolAccount, Window};
use crate::login::Login;
use crate::quota::readings::UsageLogin;
use crate::quota::QuotaCache;
use crate::rest;
use crate::store::{AccountKind, AccountProvider, AccountsStore};
use droppen_http::openapi_ext::Nullable;
use droppen_sessions::account::AccountRef;

// ------------------------------------------------------------ a start nobody pointed

/// Why a start that names no account runs where it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum StartReason {
    /// The configured default.
    Default,
    /// Another account in the pool: the configured default is resting, signed
    /// out, or about to run out on what the start asks for.
    Rotated,
    /// Selected automatically from the provider's accounts (no default set).
    Auto,
    /// No accounts are configured for this provider.
    NoAccount,
    /// Legacy transitional variant kept for older clients.
    Local,
    /// Legacy transitional variant kept for older clients.
    LocalChosen,
    /// Legacy transitional variant kept for older clients.
    Fallback,
    /// Legacy transitional variant kept for older clients.
    LocalSignedOut,
}

/// `GET /api/accounts/start`: the login a start that names no account runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AccountStart {
    /// The stored account; `null` is the machine's own login.
    pub account_id: Nullable<String>,
    /// Why that one.
    pub reason: StartReason,
    /// The model to send, when the start lets this answer choose it
    /// (`chooseModel`) and the choice decides where it runs: one of this
    /// login's own models that the rule places on this login. `null` when the
    /// start names its model, or when any model lands on the same login — a
    /// composer then takes the head of the login's list, as it always has.
    pub model: Nullable<String>,
    /// Whether a start that names no account, sent with `model` (or with the
    /// model the query named), lands on `accountId` by this same rule. `false`
    /// only when no login's own models land on it: a start that wants this pair
    /// then has to name the account.
    pub placed: bool,
}

/// The families a start's model can name, and none, as [`StartInputs::model_matters`] asks about them.
const START_FAMILIES: [Option<&str>; 7] = [
    None,
    Some("fable"),
    Some("opus"),
    Some("sonnet"),
    Some("haiku"),
    Some("gemini"),
    Some("3p"),
];

/// What [`start_choice`] reads, gathered once — everything but the model — so
/// one answer can ask it about several models.
#[derive(Clone)]
pub struct StartInputs {
    /// The CLI's login, which says whether its sessions move and which family
    /// a model is.
    pub login: Arc<dyn Login>,
    /// Its configured default account (including a `Local` account, if chosen).
    pub default: Option<String>,
    /// Its accounts, as the choice sees them.
    pub pool: Vec<PoolAccount>,
    /// `DROPPEN_ROTATE_AHEAD_PERCENT`.
    pub ahead: Option<f64>,
    /// Now, epoch milliseconds.
    pub now_ms: i64,
}

impl StartInputs {
    /// Everything the rule reads for `provider`, from the store and the readings.
    pub async fn gather(accounts: &AccountsStore, quota: &QuotaCache, provider: AccountProvider) -> StartInputs {
        StartInputs {
            login: accounts.logins().of(provider).clone(),
            default: accounts.default_account_id(provider).await,
            pool: pool_of(accounts, quota, provider).await,
            ahead: ahead_threshold_from_env(),
            now_ms: rest::now_ms(),
        }
    }

    /// Where a start asking for `model` (none: the CLI's own default) runs.
    pub fn place(&self, model: Option<&str>) -> AccountStart {
        // A model that names no family meets every rest.
        self.place_family(self.login.model_family(model))
    }

    fn place_family(&self, family: Option<&str>) -> AccountStart {
        start_choice(
            self.login.as_ref(),
            self.default.as_deref(),
            &self.pool,
            family,
            self.ahead,
            self.now_ms,
        )
    }

    /// Whether the model a start asks for can change the login it runs on.
    pub fn model_matters(&self) -> bool {
        let first = self.place_family(None).account_id;
        START_FAMILIES[1..].iter().any(|family| self.place_family(*family).account_id != first)
    }

    /// The logins to try, in the order a start reaches them, for a start that
    /// will ask for a model of the login it lands on: the configured default,
    /// then the pool ranked by headroom, then the rest of the pool, then any
    /// remaining stored accounts.
    pub fn start_order(&self) -> Vec<Option<String>> {
        let mut order: Vec<Option<String>> = Vec::new();
        let mut push = |login: Option<String>| {
            if !order.contains(&login) {
                order.push(login);
            }
        };
        if let Some(default) = &self.default {
            push(Some(default.clone()));
        }
        for id in candidates(&self.pool, self.default.as_deref().unwrap_or(""), None, self.now_ms) {
            push(Some(id));
        }
        for account in self.pool.iter().filter(|account| account.in_pool) {
            push(Some(account.id.clone()));
        }
        for account in &self.pool {
            push(Some(account.id.clone()));
        }
        order
    }

    /// The first of `login`'s own models, in its list's order, that this rule
    /// places on `login` itself — the list's head unless that head is resting
    /// there (or about to run out), then the next model it can still run.
    pub fn own_model<'m>(&self, login: Option<&str>, models: &'m [String]) -> Option<&'m str> {
        models
            .iter()
            .map(String::as_str)
            .find(|model| self.place(Some(model)).account_id.0.as_deref() == login)
    }

    /// The answer for a start that lets the answer choose its model, given
    /// each login's own list in [`Self::start_order`] (`lists`): the first
    /// login with a model of its own the rule places on it, and that model.
    /// When the model does not matter, no model ([`Self::model_matters`]).
    /// When no login has one, the login a start naming no model gets, with the
    /// head of its list and `placed: false` — a pair only naming the account
    /// reaches, which a start then sends with `accountFrom: "start"`.
    pub fn choose(&self, lists: &[(Option<String>, Vec<String>)]) -> AccountStart {
        if !self.model_matters() {
            return self.place(None);
        }
        for (login, models) in lists {
            if let Some(model) = self.own_model(login.as_deref(), models) {
                let mut start = self.place(Some(model));
                start.model = Nullable(Some(model.to_string()));
                return start;
            }
        }
        let mut start = self.place(None);
        start.model = Nullable(
            lists
                .iter()
                .find(|(login, _)| *login == start.account_id.0)
                .and_then(|(_, models)| models.first().cloned()),
        );
        start.placed = false;
        start
    }

    /// Whether `account`, named by a start with `accountFrom: "start"`, is
    /// still the rule's choice for a pair no model-less start reaches: the
    /// login a start naming no model gets ([`Self::choose`]'s last answer).
    pub fn still_names(&self, account: &str) -> bool {
        self.place(None).account_id.0.as_deref() == Some(account)
    }
}

/// The login a new session that names no account starts on, all rules at once.
///
/// Local-login accounts (`AccountKind::Local`) live inside `pool` alongside
/// every other account — there is no special local-first fallback path:
///
/// 1. Empty `pool`: [`StartReason::NoAccount`] (`account_id: null`).
/// 2. A configured default present in `pool`: kept directly when its CLI does
///    not rotate or the account is out of the pool; otherwise moved off a rest,
///    unhealed `NotLoggedIn`, or near-limit window via [`default_for_new_session`].
/// 3. No default (automatic rotation): best healthy pool candidate via
///    [`candidates`]; if all pool accounts are resting/unavailable, stay within
///    the pool rather than spilling onto an out-of-pool gateway; if no account
///    is in the pool (e.g. Codex or env-only), pick the first usable account.
pub fn start_choice(
    login: &dyn Login,
    default: Option<&str>,
    pool: &[PoolAccount],
    family: Option<&str>,
    ahead: Option<f64>,
    now_ms: i64,
) -> AccountStart {
    let on = |account_id: Option<String>, reason: StartReason| AccountStart {
        account_id: Nullable(account_id),
        reason,
        model: Nullable(None),
        placed: true,
    };
    if pool.is_empty() {
        return AccountStart {
            account_id: Nullable(None),
            reason: StartReason::NoAccount,
            model: Nullable(None),
            placed: false,
        };
    }
    if let Some(default) = default.filter(|id| pool.iter().any(|account| account.id == *id)) {
        let chosen = if login.rotates() {
            default_for_new_session(default, pool, family, ahead, now_ms)
        } else {
            default.to_string()
        };
        let reason = if chosen == default { StartReason::Default } else { StartReason::Rotated };
        return on(Some(chosen), reason);
    }
    if let Some(best) = candidates(pool, "", family, now_ms).into_iter().next() {
        return on(Some(best), StartReason::Auto);
    }
    if pool.iter().any(|account| account.in_pool) {
        let fallback = pool
            .iter()
            .find(|account| account.in_pool && !account.unavailable)
            .or_else(|| pool.iter().find(|account| account.in_pool))
            .map(|account| account.id.clone());
        return on(fallback, StartReason::Auto);
    }
    let fallback = pool
        .iter()
        .find(|account| !account.unavailable && !account.resting.iter().any(|scope| rest_covers(scope, family)))
        .or_else(|| pool.iter().find(|account| !account.unavailable))
        .or_else(|| pool.first())
        .map(|account| account.id.clone());
    on(fallback, StartReason::Auto)
}

/// [`start_choice`] against the store: where a `provider` session asking for
/// `model` starts when nobody named an account — what a chat, a scheduled task
/// and `POST /api/sessions/new` without `accountId` do, and what
/// `GET /api/accounts/start` tells a picker beforehand.
pub async fn start_for(accounts: &AccountsStore, quota: &QuotaCache, provider: AccountProvider, model: Option<&str>) -> AccountStart {
    StartInputs::gather(accounts, quota, provider).await.place(model)
}

/// Every account of the CLI `provider` names, as the choice sees it: pool
/// membership, active rests, and the latest reading of each. An account of a
/// CLI that keeps no reading per login carries no windows
/// ([`Login::reads_per_login`]), so it ranks by the order the accounts are listed.
/// Look up an account's [`AccountRef`] in `pool`, falling back to `id` as the label.
pub fn account_ref(pool: &[PoolAccount], id: &str) -> AccountRef {
    pool.iter()
        .find(|account| account.id == id)
        .map(|account| AccountRef {
            id: account.id.clone(),
            label: account.label.clone(),
        })
        .unwrap_or_else(|| AccountRef {
            id: id.to_owned(),
            label: id.to_owned(),
        })
}

/// Build the rotation pool for `provider` from stored accounts and cached quota readings.
pub async fn pool_of(accounts: &AccountsStore, quota: &QuotaCache, provider: AccountProvider) -> Vec<PoolAccount> {
    let reads = accounts.logins().of(provider).reads_per_login();
    accounts
        .list()
        .await
        .into_iter()
        .filter(|account| account.provider == provider)
        .map(|account| {
            let usage_login = UsageLogin::Account(account.id.clone());
            let windows = if reads {
                quota
                    .cached(&usage_login)
                    .windows
                    .iter()
                    .map(Window::from_quota)
                    .collect()
            } else {
                Vec::new()
            };
            // Local and native-login sessions share their credential with their
            // usage probe, so an unhealed `NotLoggedIn` probe verdict means the
            // login cannot start a session right now. Claude OAuth accounts run
            // sessions on a separate `setup-token` from their `/usage` dir.
            let unavailable = reads
                && matches!(account.kind, AccountKind::Local | AccountKind::NativeLogin)
                && quota.is_unhealed_not_logged_in(&usage_login);
            PoolAccount {
                windows,
                resting: account.rest.iter().map(|rest| rest.scope.clone()).collect(),
                in_pool: account.rotation,
                kind: account.kind,
                label: account.label,
                id: account.id,
                unavailable,
            }
        })
        .collect()
}

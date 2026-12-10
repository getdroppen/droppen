//! Start-time account and model placement for sessions that do not name an account, plus rotation pool assembly.

use std::sync::Arc;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use super::policy::{ahead_threshold_from_env, candidates, default_for_new_session, PoolAccount, Window};
use crate::local_login::{LocalLogin, LocalLoginState};
use crate::login::Login;
use crate::quota::readings::UsageLogin;
use crate::quota::QuotaCache;
use crate::rest;
use crate::store::{AccountProvider, AccountsStore};
use droppen_http::openapi_ext::Nullable;
use droppen_sessions::account::AccountRef;

// ------------------------------------------------------------ a start nobody pointed

/// Why a start that names no account runs where it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum StartReason {
    /// The configured default.
    Default,
    /// Another account in the pool: the configured default is resting, or
    /// about to run out, on what the start asks for.
    Rotated,
    /// The machine's own login: no default, and nothing says it is signed out.
    Local,
    /// The machine's own login, because somebody made it the default.
    LocalChosen,
    /// An account in the pool, standing in for the machine's own login: no
    /// default, and the local login is signed out.
    Fallback,
    /// The machine's own login although it is signed out: no default, and no
    /// account in the pool free to stand in for it. The start fails on its
    /// credential and says how to sign in again.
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
    /// Its configured default account.
    pub default: Option<String>,
    /// Its local login.
    pub local: LocalLogin,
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
            local: accounts.local_logins().of(provider),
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
            &self.local,
            &self.pool,
            family,
            self.ahead,
            self.now_ms,
        )
    }

    /// Whether the model a start asks for can change the login it runs on:
    /// a default resting (or about to run out) on one family and not another, a
    /// signed-out local login whose stand-in depends on the family. The
    /// families asked about are Claude Code's ([`START_FAMILIES`]) whichever
    /// CLI starts, so for codex, whose models name no family, it is `true`
    /// when a stand-in for its signed-out local login rests under one of them,
    /// and the start then reads model lists it has no use for.
    pub fn model_matters(&self) -> bool {
        let first = self.place_family(None).account_id;
        START_FAMILIES[1..].iter().any(|family| self.place_family(*family).account_id != first)
    }

    /// The logins to try, in the order a start reaches them, for a start that
    /// will ask for a model of the login it lands on: the configured default,
    /// or a local login nothing condemns (or somebody chose); then the pool,
    /// ranked as a start naming no model would rank it, then the rest of the
    /// pool; then the local login.
    pub fn start_order(&self) -> Vec<Option<String>> {
        let mut order: Vec<Option<String>> = Vec::new();
        let mut push = |login: Option<String>| {
            if !order.contains(&login) {
                order.push(login);
            }
        };
        match &self.default {
            Some(default) => push(Some(default.clone())),
            None if self.local.is_default || self.local.state != LocalLoginState::SignedOut => push(None),
            None => {}
        }
        for id in candidates(&self.pool, self.default.as_deref().unwrap_or(""), None, self.now_ms) {
            push(Some(id));
        }
        for account in self.pool.iter().filter(|account| account.in_pool) {
            push(Some(account.id.clone()));
        }
        push(None);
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
/// 1. A configured default — moved, for claude, off a rest or a window about to
///    run out by [`default_for_new_session`] (codex sessions never move).
/// 2. The machine's own login when somebody chose it as the default.
/// 3. The machine's own login when nothing says it is signed out.
/// 4. Signed out, and nobody chose it: the first of [`candidates`] — an account
///    *in the pool*, not resting under a scope that covers `family`. Never an
///    account out of the pool: an env block or an API key behind a gateway is
///    out of it by default for the module note's reason, and a start billed to
///    one because the user's own login lapsed is not something to do on their
///    behalf.
/// 5. Nothing free in the pool: the local login after all, whose refusal says
///    what to do, rather than an account that would only refuse as well.
pub fn start_choice(
    login: &dyn Login,
    default: Option<&str>,
    local: &LocalLogin,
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
    if let Some(default) = default {
        let chosen = if login.rotates() {
            default_for_new_session(default, pool, family, ahead, now_ms)
        } else {
            default.to_string()
        };
        let reason = if chosen == default { StartReason::Default } else { StartReason::Rotated };
        return on(Some(chosen), reason);
    }
    if local.is_default {
        return on(None, StartReason::LocalChosen);
    }
    if local.state != LocalLoginState::SignedOut {
        return on(None, StartReason::Local);
    }
    match candidates(pool, "", family, now_ms).into_iter().next() {
        Some(stand_in) => on(Some(stand_in), StartReason::Fallback),
        None => on(None, StartReason::LocalSignedOut),
    }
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
        .map(|account| PoolAccount {
            windows: if reads {
                quota
                    .cached(&UsageLogin::Account(account.id.clone()))
                    .windows
                    .iter()
                    .map(Window::from_quota)
                    .collect()
            } else {
                Vec::new()
            },
            resting: account.rest.iter().map(|rest| rest.scope.clone()).collect(),
            in_pool: account.rotation,
            label: account.label,
            id: account.id,
        })
        .collect()
}

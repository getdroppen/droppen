//! What a send did with its message ([`Sent`]), and the host's operations
//! around a send: the login a start runs on, redacting what a CLI printed, the
//! limit log, the notices a session shows, and how often a move ahead between
//! two accounts is pushed.

use std::collections::HashMap;

use droppen_accounts::store::AccountProvider;
use droppen_base::process_env::redact_values_and_secrets;
use droppen_sessions::Source;

use crate::host::RunHost;
use crate::options::{AccountChoice, InjectError, SendOptions};

#[cfg(doc)]
use crate::{common::ResidentState, traits::ExtraSecrets};

/// What a send did with the message.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sent {
    /// The message went in behind a turn that is still running, and will be
    /// delivered when that turn ends.
    ///
    /// Only a resident can say this: a message to a busy session used to be a
    /// refusal, because a second `--print` child against one transcript is two
    /// agents writing over each other. One process taking messages in order has
    /// no such problem, so the composer no longer has to be blocked by a turn.
    pub queued: bool,
    /// Where it waits, 1-based, in the order the session's resident lists its
    /// queue ([`ResidentState::queued_messages`]): what is already in the CLI
    /// first, then what will be taken next. Only for a queued message, and
    /// only from a driver that says.
    pub position: Option<usize>,
    /// A turn in flight was stopped for it ([`SendOptions::interrupt`]).
    pub interrupted: bool,
}

impl RunHost {
    /// An account the start rule named for a pair no model-less start reaches
    /// (`accountFrom: "start"`), checked again now: still the login a start naming
    /// no model gets ([`droppen_accounts::rotation::StartInputs::still_names`]) —
    /// then it, logged as the rule's choice — or, if the rule has moved on since
    /// the page asked, wherever the rule places this start's model now.
    pub async fn rule_account(&self, provider: AccountProvider, named: &str, model: Option<&str>) -> Option<String> {
        let inputs = droppen_accounts::rotation::StartInputs::gather(&self.accounts, &self.quota, provider).await;
        if inputs.still_names(named) {
            tracing::info!(
                provider = provider.label(),
                to = %named,
                model = model.unwrap_or("-"),
                reason = "no login's own models land on that login: the start rule named it",
                "starting the new session on the account the start rule named"
            );
            return Some(named.to_string());
        }
        let fresh = inputs.place(model).account_id.0;
        tracing::info!(
            provider = provider.label(),
            named = %named,
            to = fresh.as_deref().unwrap_or("local login"),
            model = model.unwrap_or("-"),
            reason = "the start rule no longer names that account",
            "placing the new session where the start rule puts it now"
        );
        fresh
    }

    /// Where a start that names no account runs ([`droppen_accounts::rotation::start_for`]),
    /// and a line in the log whenever that is not simply the default or the local
    /// login: which login the start was moved off, which it went to, and why.
    pub async fn start_account(&self, provider: AccountProvider, model: Option<&str>) -> Option<String> {
        use droppen_accounts::rotation::StartReason;
        let start = droppen_accounts::rotation::start_for(&self.accounts, &self.quota, provider, model).await;
        let to = start.account_id.0;
        let provider_name = provider.label();
        let default = match start.reason {
            StartReason::Rotated => self.accounts.default_account_id(provider).await.unwrap_or_default(),
            _ => String::new(),
        };
        match start.reason {
            StartReason::Rotated => tracing::info!(
                provider = provider_name,
                from = %default,
                to = to.as_deref().unwrap_or("-"),
                model = model.unwrap_or("-"),
                reason = "the default account is resting or about to run out",
                "starting the new session on another account in the pool"
            ),
            StartReason::Fallback => tracing::info!(
                provider = provider_name,
                from = "local login",
                to = to.as_deref().unwrap_or("-"),
                model = model.unwrap_or("-"),
                reason = "no default account, and the machine's own login is signed out",
                "starting the new session on an account in the pool instead of the local login"
            ),
            StartReason::LocalSignedOut => tracing::info!(
                provider = provider_name,
                model = model.unwrap_or("-"),
                reason = "no default account, the machine's own login is signed out, and no account in the pool is free",
                "starting the new session on the signed-out local login; its first turn will say how to sign in"
            ),
            StartReason::NoAccount => tracing::info!(
                provider = provider_name,
                model = model.unwrap_or("-"),
                "no accounts configured for provider; refusing to start a new session"
            ),
            StartReason::Default | StartReason::Auto | StartReason::Local | StartReason::LocalChosen => {}
        }
        to
    }

    /// Resolve which stored account a spawn should run under, honoring explicit
    /// [`AccountChoice`], falling back to `bound` for an existing session, and
    /// otherwise to [`Self::start_account`] when `options.use_default_account`
    /// is set. Starting a new session (`options.use_default_account`) when a
    /// provider has no accounts (or requesting `AccountChoice::Local` after the
    /// local account was deleted) returns [`InjectError::NoAccount`].
    pub async fn resolve_account(
        &self,
        provider: AccountProvider,
        options: &SendOptions,
        bound: Option<&str>,
    ) -> Result<Option<String>, InjectError> {
        match &options.account {
            AccountChoice::Local => match self.accounts.local_account_id(provider) {
                Some(id) => Ok(Some(id)),
                None if options.use_default_account => Err(InjectError::NoAccount { provider }),
                None => Ok(None),
            },
            AccountChoice::Account(id) => Ok(Some(id.clone())),
            AccountChoice::Rule(named) => match self.rule_account(provider, named, options.model.as_deref()).await {
                Some(id) => Ok(Some(id)),
                None if options.use_default_account => Err(InjectError::NoAccount { provider }),
                None => Ok(None),
            },
            AccountChoice::Unset => match bound {
                Some(bound) => Ok(Some(bound.to_string())),
                None if options.use_default_account => self
                    .start_account(provider, options.model.as_deref())
                    .await
                    .map(Some)
                    .ok_or(InjectError::NoAccount { provider }),
                None => Ok(None),
            },
        }
    }

    /// A CLI's own words, fit to be stored and shown.
    ///
    /// Both layers, in the order that matters: the exact stored credentials
    /// first, because those are known rather than guessed and two of the three
    /// kinds look like nothing a pattern could find; then the `sk-…` pattern,
    /// which catches a credential this server never stored — the user's own
    /// login out of `~/.claude`, a key somebody pasted into a prompt.
    pub fn redact(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let secrets = self.known_secrets();
        redact_values_and_secrets(text, secrets.iter().map(String::as_str))
    }

    /// Every stored credential value [`Self::redact`] takes out, as of now:
    /// the accounts' and the [`ExtraSecrets`] source's. For a caller that
    /// redacts many pieces of one exchange against a single snapshot.
    pub fn known_secrets(&self) -> Vec<String> {
        let mut secrets = self.accounts.known_secrets();
        if let Some(extra) = self.extra_secrets.get() {
            secrets.extend(extra.secrets());
        }
        secrets
    }

    /// Write a limit a driver saw into this instance's limit log.
    ///
    /// Phase 1 of account rotation, and only that: whatever the driver then
    /// decides (phase 2), nothing here retries, switches or holds. The words
    /// go through both redaction layers here, before anything is stored, and
    /// the log line says what kind of limit it was and until when, never what
    /// the CLI said.
    ///
    /// Synchronous like every state-database write in this server, and only
    /// ever reached on a path where a CLI has already failed.
    pub fn record_limit(&self, mut observation: droppen_accounts::rest::Observation) {
        use droppen_accounts::rest;
        observation.raw = self.redact(&observation.raw);
        observation.reason = if observation.reason.is_empty() {
            droppen_accounts::limits::reason_line(&observation.raw, observation.verdict.class)
        } else {
            self.redact(&observation.reason)
        };
        match self.accounts.limit_log().record(&observation, rest::now_ms()) {
            Ok(recorded) => tracing::info!(
                account = %observation.account_id,
                session = observation.session_id.as_deref().unwrap_or("-"),
                source = observation.source,
                class = observation.verdict.class.as_str(),
                scope = %observation.verdict.scope,
                until = recorded.until_ms.map(rest::iso_ms).as_deref().unwrap_or("-"),
                rested = recorded.rested,
                duplicate = recorded.duplicate,
                "recorded an account limit"
            ),
            Err(error) => tracing::warn!(
                account = %observation.account_id,
                source = observation.source,
                %error,
                "cannot record an account limit"
            ),
        }
    }

    /// A turn on this login went through, so its credential works: end a
    /// refused-credential (`auth`) rest it carries.
    ///
    /// Such a rest has no end of its own. The state of the claude local login
    /// heals by reading (a reading newer than the refusal outweighs it,
    /// [`droppen_accounts::local_login`]), but not its rest, nor a login that
    /// has no readings; codex has no reading of its login, and a stored
    /// account's rest only ended with a new credential. Without
    /// this, one passing refusal would mark a login signed out for good — and a
    /// signed-out local login hands every start that names no account to a
    /// stand-in ([`droppen_accounts::rotation::start_choice`]).
    pub fn credential_accepted(&self, account_id: &str, session_id: &str) {
        use droppen_sessions::account::LimitClass;
        let log = self.accounts.limit_log();
        if log
            .active_observed_ms(account_id, LimitClass::Auth, droppen_accounts::rest::now_ms())
            .is_none()
        {
            return;
        }
        match log.clear_class(account_id, LimitClass::Auth) {
            Ok(_) => tracing::info!(
                account = %account_id,
                session = %session_id,
                "a turn went through on a login resting on a refused credential; the rest is over"
            ),
            Err(error) => tracing::warn!(account = %account_id, %error, "cannot end a refused-credential rest"),
        }
    }

    /// Record a user-visible notice for session `(source, id)` (bounded to 10
    /// unique messages per session) and wake open session feeds so the UI shows
    /// it immediately.
    pub fn record_notice(&self, source: Source, id: &str, message: String) {
        let message = message.trim().to_string();
        if message.is_empty() {
            return;
        }
        let key = droppen_sessions::reference::local_key(source, id);
        {
            let mut map = self.notices.lock().unwrap_or_else(|e| e.into_inner());
            if map.len() >= 1024 && !map.contains_key(&key) {
                map.clear();
            }
            let list = map.entry(key).or_default();
            if !list.iter().any(|existing| existing == &message) {
                if list.len() >= 10 {
                    list.remove(0);
                }
                list.push(message);
            }
        }
        self.poke_feed(source, id);
    }

    /// Return any user-visible notices recorded for session `(source, id)`.
    pub fn session_notices(&self, source: Source, id: &str) -> Vec<String> {
        let key = droppen_sessions::reference::local_key(source, id);
        self.notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Clear all user-visible notices recorded for session `(source, id)` and
    /// wake open session feeds so the UI banner clears immediately (N6).
    pub fn clear_notices(&self, source: Source, id: &str) {
        let key = droppen_sessions::reference::local_key(source, id);
        let removed = {
            let mut map = self.notices.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&key).is_some_and(|list| !list.is_empty())
        };
        if removed {
            self.poke_feed(source, id);
        }
    }

    /// Clear user-visible notices for session `(source, id)` that match
    /// `predicate`, preserving unrelated notices (for example startup-child
    /// retirement notices when saving composer preferences, R3-G).
    pub fn clear_notices_matching<F>(&self, source: Source, id: &str, mut predicate: F)
    where
        F: FnMut(&str) -> bool,
    {
        let key = droppen_sessions::reference::local_key(source, id);
        let removed = {
            let mut map = self.notices.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = map.get_mut(&key) {
                let before = list.len();
                list.retain(|msg| !predicate(msg));
                let changed = list.len() != before;
                if list.is_empty() {
                    map.remove(&key);
                }
                changed
            } else {
                false
            }
        };
        if removed {
            self.poke_feed(source, id);
        }
    }
}

/// How long one push stands for every other move ahead between the same two
/// accounts.
pub(crate) const AHEAD_PUSH_WINDOW: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Whether this move ahead from `from` to `to` is the first one in the current
/// [`AHEAD_PUSH_WINDOW`], and so the one that gets a push.
pub fn first_ahead_push(from: &str, to: &str, now: std::time::Instant) -> bool {
    static LAST: std::sync::OnceLock<std::sync::Mutex<HashMap<(String, String), std::time::Instant>>> = std::sync::OnceLock::new();
    let mut last = LAST.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    last.retain(|_, at| now.saturating_duration_since(*at) < AHEAD_PUSH_WINDOW);
    let key = (from.to_string(), to.to_string());
    if last.contains_key(&key) {
        return false;
    }
    last.insert(key, now);
    true
}

//! Application configuration.
//!
//! gotcha reads `configurations/application.toml` plus the `APP_` environment
//! prefix, with `__` separating nested sections (`APP_SERVER__PORT`). The
//! framework's own bind address lives in the reserved `[server]` section, so:
//!
//! ```toml
//! # configurations/application.toml
//! home_dir = "/Users/me"
//!
//! [server]
//! host = "127.0.0.1"
//! port = 8700
//! ```
//!
//! and `APP_SERVER__PORT=9000` overrides the port. remote-hand's own settings sit
//! at the top level next to `home_dir` — `instance = "staging"`, or
//! `APP_INSTANCE=staging` — rather than in `[server]`, which is the framework's
//! own struct and cannot grow a field of ours.
//!
//! The load is gotcha's [`ConfigBuilder`] with droppen's typed [`Defaults`]
//! underneath every file and environment source. Being typed is what makes
//! `APP_SERVER__PORT` work with no configuration file at all: mofa's environment
//! source can only produce strings, and its merge coerces one into a number only
//! where an earlier source already put a number at that path
//! (`mofa-0.2.0/src/utils.rs:122`), so `server.port`, `server.host` and the
//! numeric auth settings are integers in the defaults and an environment value
//! has something to coerce against. The defaults also carry the contract's
//! `127.0.0.1:8700` in place of gotcha's `3000`; as a real source rather than a
//! post-load fix-up, that cannot confuse "unset" with "deliberately 3000".
//!
//! `HOST` and `PORT` — the names every host and container runtime already sets —
//! sit above the files and below `APP_*`. [`ConfigBuilder`] can add a source
//! below the files (the typed defaults) or above everything (`env`), but has no
//! add-a-source-here method; its [`ConfigState`](gotcha::config::ConfigState) is
//! public, though, so
//! [`LegacyEnv`] inserts its table into the source list between the profile file
//! and the `APP` environment and rebuilds. As a real source it merges, coerces
//! and substitutes exactly as every other one does: a `PORT` that is not a port
//! fails only when nothing later overrides it, any spelling mofa's environment
//! source maps under `APP_` wins over it, and `${VAR}`/path placeholders see it.

use gotcha::config::{ConfigBuilder, ConfigError, ConfigSource};
use gotcha::config::toml::{Table, Value};
use gotcha::{config, ConfigWrapper, ServerConfig};
use serde::{Deserialize, Serialize};

/// remote-hand's own settings, read from the top level of the config file.
#[config]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppConfig {
    /// Home directory to discover sessions under. Defaults to `$HOME`.
    ///
    /// This exists mainly so the integration test can point the server at a
    /// synthetic `~/.claude` tree without touching the real one.
    #[serde(default)]
    pub home_dir: Option<String>,
    /// Which instance this server owns; defaults to `default`.
    ///
    /// Everything adoptable — surviving terminals now, runs and apps later —
    /// lives under `<data>/instances/<instance>/`, and a server takes an
    /// exclusive lock on it at boot (see [`droppen_instance::instance`]). Two servers on
    /// one machine must therefore be given different names, which is what this
    /// is for: `APP_INSTANCE=staging`, or `instance = "staging"` at the top
    /// level of `configurations/application.toml`.
    #[serde(default)]
    pub instance: Option<String>,
    /// Local accounts: see [`AuthSettings`].
    ///
    /// A section of its own at the *top* level — `[auth]`, `APP_AUTH__*` — and
    /// deliberately not a few more fields in `[server]`, which is gotcha's own
    /// struct and cannot grow a field of ours.
    #[serde(default)]
    pub auth: AuthSettings,
    /// Plugins the configuration pins on or off: see [`PluginSettings`].
    #[serde(default)]
    pub plugins: PluginSettings,
    /// Configurable quotas for the local MCP agent bus (`[agents]`, `APP_AGENTS__*`).
    #[serde(default)]
    pub agents: AgentsSettings,
}

/// `[agents]` — configurable limits for the local MCP agent bus (`APP_AGENTS__*`).
///
/// `0` disables a limit (unlimited). Defaults preserve the standard per-caller
/// quotas (10 starts/hour, 15 active spawned sessions, 20 answers/minute), and
/// 60 starts an hour for all schedules together, and 120 scheduled messages an
/// hour to one session.
/// Agent messages are not configured here: they are held to a fixed rate of
/// six a minute from one session to another, and no chain of them is refused
/// for its length.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentsSettings {
    /// Maximum `start_session` launches per caller per hour (`0` = unlimited, default `10`).
    #[serde(default)]
    pub max_starts_per_hour: Option<u32>,
    /// Maximum simultaneously active sessions spawned by one caller (`0` = unlimited, default `15`).
    #[serde(default)]
    pub max_active_spawned: Option<u32>,
    /// Maximum `answer_permission` / `answer_question` calls per caller per minute (`0` = unlimited, default `20`).
    #[serde(default)]
    pub max_answers_per_minute: Option<u32>,
    /// Maximum sessions all schedules together start per hour (`0` = unlimited,
    /// default `60`). Counted apart from `max_starts_per_hour`: a schedule's
    /// starts spend no session's quota, and no session's starts a schedule's.
    /// Schedules made by the scheduled-task routes start as those always have,
    /// outside every limit here.
    #[serde(default)]
    pub max_scheduled_starts_per_hour: Option<u32>,
    /// Maximum messages schedules send to one session per hour, all of them
    /// together (`0` = unlimited, default `120`). Counted by the session they go
    /// to, so one that keeps waking itself takes nothing from the others, and
    /// apart from the starts above.
    #[serde(default)]
    pub max_scheduled_messages_per_hour: Option<u32>,
    /// Legacy combined setting for both the default `waiting` receipt threshold
    /// and the `reportTo` `turn_end` hold cap, in minutes (`0` disables default
    /// `waiting` receipts — subscriptions with an explicit `waitingAfterSeconds`
    /// still fire — while keeping the default hold cap). Still honoured when set
    /// alone; overridden individually by `status_waiting_threshold_minutes` and
    /// `status_turn_end_hold_minutes`.
    #[serde(default, deserialize_with = "lenient_u32")]
    pub status_waiting_minutes: Option<u32>,
    /// Default minutes a session may wait on a permission prompt or a question
    /// before watching sessions without a per-subscription `waitingAfterSeconds`
    /// get a `waiting` status receipt (`0` = off by default; subscriptions with
    /// an explicit `waitingAfterSeconds` still fire, `1..=1440`, default `5`;
    /// falls back to `status_waiting_minutes` if unset).
    #[serde(default, deserialize_with = "lenient_u32")]
    pub status_waiting_threshold_minutes: Option<u32>,
    /// Maximum minutes a `reportTo` `turn_end` receipt is held while waiting for
    /// the session's children to settle (`1..=1440`, `0` falls back to default
    /// `5`; falls back to `status_waiting_minutes` if unset and non-zero).
    #[serde(default, deserialize_with = "lenient_u32")]
    pub status_turn_end_hold_minutes: Option<u32>,
    /// How many automatic steps — status receipts and the agent messages they
    /// lead to — a chain may take with no person in it before Droppen stops
    /// passing receipts on (`0` = only the per-pair rate limit, default `100`).
    #[serde(default)]
    pub status_receipt_max_depth: Option<u32>,
    /// What sessions may do with the schedules of this instance: `manage`
    /// (default), `read` or `off`. Anything else is `off`, and is said in the
    /// log. See [`AgentSchedules`].
    #[serde(default)]
    pub schedules: Option<String>,
    /// Whether sessions may approve for a person: `on` (default) or `off`, or
    /// the boolean for it. Anything else is `off`, and is said in the log. See
    /// [`AgentApprovals`].
    #[serde(default)]
    pub approvals: Option<String>,
}

/// What sessions may do with schedules, over the MCP tools. Schedules that are
/// there run either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentSchedules {
    /// See, make, change, delete and run them.
    #[default]
    Manage,
    /// See them and their runs.
    Read,
    /// Nothing; the tools are not offered.
    Off,
}

impl AgentSchedules {
    /// The word for it in `[agents] schedules`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manage => "manage",
            Self::Read => "read",
            Self::Off => "off",
        }
    }

    /// What `word` says, or `None` when it is none of the three.
    pub fn parse(word: &str) -> Option<Self> {
        [Self::Manage, Self::Read, Self::Off]
            .into_iter()
            .find(|access| word.trim().eq_ignore_ascii_case(access.as_str()))
    }
}

/// Whether sessions may approve for a person, over the MCP tools: answer the
/// permission prompts and the questions of other sessions, and start sessions
/// that skip their CLI's permission checks. What a person answers or starts is
/// not asked here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentApprovals {
    /// They may, one prompt at a time.
    #[default]
    On,
    /// They may not: a person does.
    Off,
}

impl AgentApprovals {
    /// The word for it in `[agents] approvals`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// What `word` says, or `None` when it is neither. A boolean says it too:
    /// that is how a switch is often written.
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "on" | "true" => Some(Self::On),
            "off" | "false" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Default `start_session` hourly cap (`0` = unlimited).
pub const DEFAULT_AGENT_MAX_STARTS_PER_HOUR: u32 = 10;
/// Default active spawned sessions cap (`0` = unlimited).
pub const DEFAULT_AGENT_MAX_ACTIVE_SPAWNED: u32 = 15;
/// Default `answer_*` per-minute cap (`0` = unlimited).
pub const DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE: u32 = 20;
/// Default hourly cap on the sessions schedules start, all of them together (`0` = unlimited).
pub const DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR: u32 = 60;
/// Default hourly cap on the messages schedules send to one session (`0` = unlimited).
pub const DEFAULT_AGENT_MAX_SCHEDULED_MESSAGES_PER_HOUR: u32 = 120;
/// Legacy default minutes for both the `waiting` receipt threshold and the
/// `turn_end` hold cap.
pub const DEFAULT_AGENT_STATUS_WAITING_MINUTES: u32 = 5;
/// Default minutes on a pending prompt before a `waiting` status receipt (`0` = off by default).
pub const DEFAULT_AGENT_STATUS_WAITING_THRESHOLD_MINUTES: u32 = DEFAULT_AGENT_STATUS_WAITING_MINUTES;
/// Default maximum minutes a `reportTo` `turn_end` receipt is held for busy children.
pub const DEFAULT_AGENT_STATUS_TURN_END_HOLD_MINUTES: u32 = DEFAULT_AGENT_STATUS_WAITING_MINUTES;
/// Upper bound in minutes for `status_waiting_threshold_minutes` and
/// `status_turn_end_hold_minutes` (24 hours).
pub const MAX_AGENT_STATUS_MINUTES: u32 = 1440;
/// Default depth an automatic receipt chain may reach (`0` = rate limit only).
pub const DEFAULT_AGENT_STATUS_RECEIPT_MAX_DEPTH: u32 = 100;

impl AgentsSettings {
    /// Configured per-caller hourly `start_session` cap, or `None` when unlimited.
    pub fn max_starts_per_hour(&self) -> Option<usize> {
        let value = self.max_starts_per_hour.unwrap_or(DEFAULT_AGENT_MAX_STARTS_PER_HOUR);
        (value > 0).then_some(value as usize)
    }

    /// Configured per-caller active spawned session cap, or `None` when unlimited.
    pub fn max_active_spawned(&self) -> Option<usize> {
        let value = self.max_active_spawned.unwrap_or(DEFAULT_AGENT_MAX_ACTIVE_SPAWNED);
        (value > 0).then_some(value as usize)
    }

    /// Configured hourly cap on the sessions schedules start, or `None` when unlimited.
    pub fn max_scheduled_starts_per_hour(&self) -> Option<usize> {
        let value = self.max_scheduled_starts_per_hour.unwrap_or(DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR);
        (value > 0).then_some(value as usize)
    }

    /// Configured hourly cap on the messages schedules send to one session, or `None` when unlimited.
    pub fn max_scheduled_messages_per_hour(&self) -> Option<usize> {
        let value = self
            .max_scheduled_messages_per_hour
            .unwrap_or(DEFAULT_AGENT_MAX_SCHEDULED_MESSAGES_PER_HOUR);
        (value > 0).then_some(value as usize)
    }

    /// What sessions may do with schedules. A word that is none of the three
    /// allows nothing: whoever wrote it wanted something other than the
    /// default.
    pub fn schedules(&self) -> AgentSchedules {
        self.schedules
            .as_deref()
            .map_or(AgentSchedules::Manage, |word| AgentSchedules::parse(word).unwrap_or(AgentSchedules::Off))
    }

    /// A `schedules` that is none of the three words, for the log.
    pub fn unknown_schedules(&self) -> Option<&str> {
        self.schedules.as_deref().filter(|word| AgentSchedules::parse(word).is_none())
    }

    /// Whether sessions may approve for a person. A word that is neither `on`
    /// nor `off` is `off`: whoever wrote it wanted something other than the
    /// default.
    pub fn approvals(&self) -> AgentApprovals {
        self.approvals
            .as_deref()
            .map_or(AgentApprovals::On, |word| AgentApprovals::parse(word).unwrap_or(AgentApprovals::Off))
    }

    /// An `approvals` that is neither word, for the log.
    pub fn unknown_approvals(&self) -> Option<&str> {
        self.approvals.as_deref().filter(|word| AgentApprovals::parse(word).is_none())
    }

    /// Configured per-caller per-minute `answer_*` cap, or `None` when unlimited.
    pub fn max_answers_per_minute(&self) -> Option<usize> {
        let value = self.max_answers_per_minute.unwrap_or(DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE);
        (value > 0).then_some(value as usize)
    }

    /// Default wait on a pending prompt before a `waiting` status receipt, or
    /// `None` when default `waiting` receipts are off (subscriptions with an
    /// explicit `waitingAfterSeconds` still fire).
    ///
    /// Precedence: `status_waiting_threshold_minutes` → legacy
    /// `status_waiting_minutes` → default (`5` minutes). Values above
    /// [`MAX_AGENT_STATUS_MINUTES`] are clamped; `0` disables default `waiting`
    /// receipts.
    pub fn status_waiting_after(&self) -> Option<std::time::Duration> {
        let value = self
            .status_waiting_threshold_minutes
            .or(self.status_waiting_minutes)
            .unwrap_or(DEFAULT_AGENT_STATUS_WAITING_THRESHOLD_MINUTES)
            .min(MAX_AGENT_STATUS_MINUTES);
        (value > 0).then(|| std::time::Duration::from_secs(u64::from(value) * 60))
    }

    /// Maximum time a `reportTo` `turn_end` receipt is held while waiting for
    /// busy children to settle.
    ///
    /// Precedence: `status_turn_end_hold_minutes` → legacy
    /// `status_waiting_minutes` → default (`5` minutes). A zero value falls
    /// back to the default, and values above [`MAX_AGENT_STATUS_MINUTES`] are
    /// clamped.
    pub fn status_turn_end_hold_cap(&self) -> std::time::Duration {
        let minutes = self
            .status_turn_end_hold_minutes
            .or(self.status_waiting_minutes)
            .filter(|minutes| *minutes > 0)
            .unwrap_or(DEFAULT_AGENT_STATUS_TURN_END_HOLD_MINUTES)
            .min(MAX_AGENT_STATUS_MINUTES);
        std::time::Duration::from_secs(u64::from(minutes) * 60)
    }

    /// Any effective status-receipt minute setting that exceeds
    /// [`MAX_AGENT_STATUS_MINUTES`] and will be clamped, as `(key, raw_value)`.
    ///
    /// Legacy `status_waiting_minutes` is reported only when it actually takes
    /// effect (at least one of the split keys is unset).
    pub fn clamped_status_minutes(&self) -> Vec<(&'static str, u32)> {
        let legacy_effective = self.status_waiting_threshold_minutes.is_none() || self.status_turn_end_hold_minutes.is_none();
        [
            ("status_waiting_threshold_minutes", self.status_waiting_threshold_minutes),
            ("status_turn_end_hold_minutes", self.status_turn_end_hold_minutes),
            (
                "status_waiting_minutes",
                legacy_effective.then_some(self.status_waiting_minutes).flatten(),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.filter(|v| *v > MAX_AGENT_STATUS_MINUTES).map(|v| (key, v)))
        .collect()
    }

    /// The deepest automatic receipt chain Droppen passes on, or `None` when
    /// only the rate limit applies.
    pub fn status_receipt_max_depth(&self) -> Option<u32> {
        let value = self.status_receipt_max_depth.unwrap_or(DEFAULT_AGENT_STATUS_RECEIPT_MAX_DEPTH);
        (value > 0).then_some(value)
    }
}

/// `[plugins]` — `enable = "a,b"`, `disable = "c"`, or `APP_PLUGINS__ENABLE` /
/// `APP_PLUGINS__DISABLE`.
///
/// Comma-separated strings rather than arrays because mofa's environment
/// source can only produce strings (see the module docs), and an emergency
/// switch that works in the file but not in the environment is not one. Both
/// carry a typed empty-string default in [`Defaults`]. A plugin named in
/// `disable` is off whatever else says so; one named only in `enable` is on;
/// either way the switch in the settings is read-only for it
/// (the server's `plugins`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginSettings {
    /// Plugin ids to force on.
    #[serde(default)]
    pub enable: Option<String>,
    /// Plugin ids to force off. Beats `enable`.
    #[serde(default)]
    pub disable: Option<String>,
}

impl PluginSettings {
    /// The ids `enable` names, trimmed, blanks dropped.
    pub fn enabled(&self) -> std::collections::BTreeSet<String> {
        split_ids(self.enable.as_deref())
    }

    /// The ids `disable` names, trimmed, blanks dropped.
    pub fn disabled(&self) -> std::collections::BTreeSet<String> {
        split_ids(self.disable.as_deref())
    }
}

fn split_ids(list: Option<&str>) -> std::collections::BTreeSet<String> {
    list.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect()
}

/// What the server's `auth` reads out of the configuration.
///
/// Every field is optional and every default is expressed twice: once as the
/// accessor's fallback below, and once — typed — in [`Defaults`]. The second
/// copy is not redundant. mofa's environment source can only produce strings,
/// and its merge coerces one into a number only where an earlier source
/// already put a number (`mofa-0.2.0/src/utils.rs:122`), so without the typed
/// default `APP_AUTH__SESSION_TTL_DAYS=14` would arrive at serde as
/// `Value::String("14")` and fail the entire load. See the module docs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuthSettings {
    /// Force authentication on (`true`) or off (`false`).
    ///
    /// Unset means on, the same as `true`: an instance with a user account asks
    /// for a login, one without is in its setup state (the server's `auth::setup`).
    /// `false` switches authentication off: development and tests only.
    ///
    /// The one field with no typed default — there is no TOML value meaning
    /// "unset" — so it carries its own lenient deserializer instead, and accepts
    /// the string an environment variable is bound to arrive as.
    #[serde(default, deserialize_with = "lenient_bool")]
    pub enabled: Option<bool>,
    /// How long a login lasts, in days. Absolute: using a token never extends it.
    #[serde(default)]
    pub session_ttl_days: Option<u32>,
    /// Consecutive failed logins that lock an account; `0` disables the lockout.
    #[serde(default)]
    pub lockout_attempts: Option<u32>,
    /// How long that lock holds, in minutes.
    #[serde(default)]
    pub lockout_minutes: Option<u32>,
}

/// The default session lifetime, in days.
pub const DEFAULT_SESSION_TTL_DAYS: u32 = 7;
/// The default number of failures before an account is locked.
pub const DEFAULT_LOCKOUT_ATTEMPTS: u32 = 5;
/// The default lockout duration, in minutes.
pub const DEFAULT_LOCKOUT_MINUTES: u32 = 5;

impl AuthSettings {
    /// The three-state switch, exactly as configured.
    pub fn enabled(&self) -> Option<bool> {
        self.enabled
    }

    /// How long a login lasts, defaulted.
    pub fn session_ttl_days(&self) -> u32 {
        // Zero would mint tokens that are already expired, which is a very
        // confusing way to spell "nobody may log in".
        self.session_ttl_days.filter(|days| *days > 0).unwrap_or(DEFAULT_SESSION_TTL_DAYS)
    }

    /// Failures before a lock, defaulted. `Some(0)` is honoured: it means never.
    pub fn lockout_attempts(&self) -> u32 {
        self.lockout_attempts.unwrap_or(DEFAULT_LOCKOUT_ATTEMPTS)
    }

    /// Lockout duration in minutes, defaulted.
    pub fn lockout_minutes(&self) -> u32 {
        self.lockout_minutes.filter(|minutes| *minutes > 0).unwrap_or(DEFAULT_LOCKOUT_MINUTES)
    }
}

/// Deserialize a `u32` that may have arrived as the string an environment
/// variable is, while leaving an absent key as `None`.
fn lenient_u32<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum IntOrText {
        Int(u32),
        Text(String),
    }
    match Option::<IntOrText>::deserialize(deserializer)? {
        None => Ok(None),
        Some(IntOrText::Int(value)) => Ok(Some(value)),
        Some(IntOrText::Text(raw)) => raw
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("expected a non-negative integer, not {raw:?}"))),
    }
}

/// Deserialize a boolean that may have arrived as the string an environment
/// variable is.
///
/// The typed-defaults trick the rest of this module uses cannot express "absent"
/// for a three-state flag, so this field meets the environment source where it
/// is. The accepted spellings are mofa's own (`mofa-0.2.0/src/utils.rs:95`), so
/// `APP_AUTH__ENABLED=1` means what it would mean for any other boolean.
fn lenient_bool<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoolOrText {
        Bool(bool),
        Text(String),
    }
    match Option::<BoolOrText>::deserialize(deserializer)? {
        None => Ok(None),
        Some(BoolOrText::Bool(value)) => Ok(Some(value)),
        Some(BoolOrText::Text(raw)) => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(Some(true)),
            "false" | "0" => Ok(Some(false)),
            other => Err(serde::de::Error::custom(format!("auth.enabled is true or false, not {other:?}"))),
        },
    }
}

impl AppConfig {
    /// The home directory to use, falling back to the process environment.
    pub fn home(&self) -> std::path::PathBuf {
        self.home_dir
            .clone()
            .or_else(|| std::env::var("HOME").ok())
            .map(std::path::PathBuf::from)
            .unwrap_or_default()
    }

    /// The instance name to own, defaulted. Validated where it is used, so a
    /// bad name is one clear refusal at boot rather than a silently sanitised
    /// directory somebody later cannot find.
    pub fn instance(&self) -> String {
        // An empty value means "unset", matching how `home_dir` and every
        // `DROPPEN_*` override in `droppen_instance::paths::Paths` read one.
        self.instance
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(droppen_instance::instance::DEFAULT_INSTANCE)
            .to_string()
    }
}

/// gotcha's `ServerConfig` defaults to port 3000; remote-hand's contract is 8700 on
/// the loopback interface, which is what `web/vite.config.ts` proxies to.
pub const DEFAULT_HOST: &str = "127.0.0.1";
/// The port `web/vite.config.ts` proxies `/api` to.
pub const DEFAULT_PORT: u16 = 8700;

/// The lowest-priority source: remote-hand's defaults, correctly typed.
///
/// Every later source (file, `HOST`/`PORT`, then `APP_*`) merges on top, and a
/// typed value here is what lets an environment string be coerced into a
/// number at that path. `server` is the framework's reserved section; the rest
/// sits at the top level of the document.
#[derive(Serialize)]
struct Defaults {
    server: ServerConfig,
    auth: AuthDefaults,
    plugins: PluginDefaults,
    agents: AgentsDefaults,
}

/// The numeric agent-bus quota defaults, typed so `APP_AGENTS__*` env vars coerce cleanly.
///
/// The three status-waiting / hold-cap keys are deliberately omitted here so
/// "unset" remains distinguishable from the default when applying legacy
/// `status_waiting_minutes` fallback; each carries [`lenient_u32`] instead.
#[derive(Serialize)]
struct AgentsDefaults {
    max_starts_per_hour: u32,
    max_active_spawned: u32,
    max_answers_per_minute: u32,
    max_scheduled_starts_per_hour: u32,
    max_scheduled_messages_per_hour: u32,
    status_receipt_max_depth: u32,
}

/// The numeric auth defaults, typed so the environment can override them.
#[derive(Serialize)]
struct AuthDefaults {
    session_ttl_days: u32,
    lockout_attempts: u32,
    lockout_minutes: u32,
}

/// The plugin switches, present with their type so the section always has the
/// shape [`PluginSettings`] reads.
#[derive(Serialize)]
struct PluginDefaults {
    enable: String,
    disable: String,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            server: ServerConfig {
                host: DEFAULT_HOST.to_string(),
                port: DEFAULT_PORT,
            },
            auth: AuthDefaults {
                session_ttl_days: DEFAULT_SESSION_TTL_DAYS,
                lockout_attempts: DEFAULT_LOCKOUT_ATTEMPTS,
                lockout_minutes: DEFAULT_LOCKOUT_MINUTES,
            },
            plugins: PluginDefaults {
                enable: String::new(),
                disable: String::new(),
            },
            agents: AgentsDefaults {
                max_starts_per_hour: DEFAULT_AGENT_MAX_STARTS_PER_HOUR,
                max_active_spawned: DEFAULT_AGENT_MAX_ACTIVE_SPAWNED,
                max_answers_per_minute: DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE,
                max_scheduled_starts_per_hour: DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR,
                max_scheduled_messages_per_hour: DEFAULT_AGENT_MAX_SCHEDULED_MESSAGES_PER_HOUR,
                status_receipt_max_depth: DEFAULT_AGENT_STATUS_RECEIPT_MAX_DEPTH,
            },
        }
    }
}

/// `PORT` and `HOST`, the names every host and container runtime already sets.
///
/// A fallback rather than an override: a variable that is not set changes
/// nothing, and the layer sits *below* `APP_*`, so `APP_SERVER__PORT` — and
/// every spelling mofa maps to the same path, such as `APP_server__port` —
/// still wins wherever both are given. It exists because "why is it not on the
/// port I set?" is the first thing anyone hits who runs the image behind a
/// platform that hands the port over in `PORT`.
struct LegacyEnv {
    host: Option<String>,
    port: Option<String>,
}

impl LegacyEnv {
    fn from_env() -> Self {
        let read = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
        let source = Self {
            host: read("HOST"),
            port: read("PORT"),
        };
        if source.host.is_some() || source.port.is_some() {
            tracing::warn!("using PORT/HOST; the framework's own names are APP_SERVER__PORT / APP_SERVER__HOST and take precedence");
        }
        source
    }

    /// The source's table, or `None` when neither name is set.
    ///
    /// Both values stay strings: mofa's merge coerces them against the typed
    /// defaults at `server.port`, which is what lets `APP_*` override either
    /// one later in the list, and what lets a value that is not a port fail
    /// only when nothing overrides it. The variable processors run over the
    /// merged document, so `${VAR}` is substituted here like everywhere else.
    fn value(&self) -> Option<Value> {
        let mut server = Table::new();
        if let Some(host) = &self.host {
            server.insert("host".into(), Value::String(host.clone()));
        }
        if let Some(port) = &self.port {
            server.insert("port".into(), Value::String(port.clone()));
        }
        if server.is_empty() {
            return None;
        }
        let mut root = Table::new();
        root.insert("server".into(), Value::Table(server));
        Some(Value::Table(root))
    }
}

/// `source`, with the word for it where `[agents] approvals` is a boolean.
///
/// Before the merge and not when the value is read: over a boolean mofa takes
/// only another one, so `approvals = false` in the file would keep a server
/// from starting whose environment says `on`.
fn with_approvals_as_word(source: ConfigSource) -> ConfigSource {
    let ConfigSource::File { path, .. } = &source else {
        return source;
    };
    // A file that is not there or does not parse is the builder's to judge.
    let Some(mut document) = std::fs::read_to_string(path).ok().and_then(|text| text.parse::<Table>().ok()) else {
        return source;
    };
    let approvals = document
        .get_mut("agents")
        .and_then(Value::as_table_mut)
        .and_then(|agents| agents.get_mut("approvals"));
    let Some(approvals) = approvals else {
        return source;
    };
    let Some(on) = approvals.as_bool() else {
        return source;
    };
    let word = if on { AgentApprovals::On } else { AgentApprovals::Off };
    *approvals = Value::String(word.as_str().to_owned());
    ConfigSource::Defaults {
        value: Value::Table(document),
    }
}

/// Load defaults, then `configurations/application.toml`, then the profile's
/// file, then `PORT`/`HOST`, then `APP_*`, substituting `${VAR}` and path
/// placeholders last.
///
/// The profile name comes from `GOTCHA_ACTIVE_PROFILE`, matching the framework;
/// the caller reads it and passes it here.
pub fn load(profile: Option<String>) -> Result<ConfigWrapper<AppConfig>, ConfigError> {
    let builder = ConfigBuilder::framework_defaults().defaults(Defaults::default())?;
    let builder = builder.file_optional("configurations/application.toml");
    let builder = match profile {
        Some(profile) => builder.file_optional(format!("configurations/application_{profile}.toml")),
        None => builder,
    };
    let builder = builder.env("APP").enable_vars();

    // A source, not a post-load fix-up: it has to merge between the profile
    // file and `APP_*`, so that order, coercion and the variable processors all
    // apply to it as they did to the hand-assembled loader. The builder has no
    // insert-a-source-here method, but its state is public; the source is a
    // `Defaults` table, which merges wherever it is listed rather than only
    // beneath the files.
    let mut state = builder.state();
    state.sources = state.sources.into_iter().map(with_approvals_as_word).collect();
    if let Some(value) = LegacyEnv::from_env().value() {
        let at = state
            .sources
            .iter()
            .position(|source| matches!(source, ConfigSource::Env { .. }))
            .unwrap_or(state.sources.len());
        state.sources.insert(at, ConfigSource::Defaults { value });
    }
    ConfigBuilder::from_state(state).build()
}

#[cfg(test)]
mod tests;

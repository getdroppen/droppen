//! UI preferences.
//!
//! Nine settings, one row each in the machine-wide state database
//! ([`droppen_instance::db`]) under [`scope::PREFS`], keyed by the same camelCase names the
//! wire uses. A row per field rather than one row holding the document, because
//! the settings are independent ones that happen to be saved together, and
//! because it is what makes the read below lenient for free.
//!
//! The read is deliberately lenient — every field falls back on its own, so a
//! value this build does not recognise (a newer client, a hand-edited file)
//! costs the user that one setting instead of all of them. A `prefs.json` written
//! straight over itself could lose them all to a crash mid-write; rows written in
//! one transaction cannot land in halves.
//!
//! `prefs.json` is read exactly once, by the import on the first boot after the
//! upgrade, and never written again. It is left where it is rather than deleted:
//! it costs nothing, and it is the cheapest way to seed a database that has to be
//! rebuilt from scratch.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use droppen_instance::db::scope;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_http::openapi_ext::Optional;
use droppen_http::refresh::Refresh;
use droppen_instance::paths::Paths;

/// Process-wide generation counter notified whenever `scope::PREFS` or
/// `scope::SESSION_PINS` is updated so idle resident drivers wake immediately
/// instead of polling SQLite.
static IDLE_POLICY_WATCH: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// Subscribe to idle-exit policy changes (`scope::PREFS` and `scope::SESSION_PINS`).
pub fn subscribe_idle_policy() -> tokio::sync::watch::Receiver<u64> {
    IDLE_POLICY_WATCH.subscribe()
}

/// Signal every idle resident driver that idle-exit preferences or pins changed.
pub fn notify_idle_policy_changed() {
    IDLE_POLICY_WATCH.send_modify(|gen| *gen = gen.wrapping_add(1));
}

/// How the session list is grouped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum SessionGrouping {
    /// One flat list, newest first.
    #[default]
    Flat,
    /// Grouped by the session's working directory.
    Directory,
}

/// Whether the session list shows the subagents each session delegated to.
///
/// Opt-in: off until somebody turns it on, and while it is off the subagents are
/// not even looked for (`sessions::children::apply`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum SubagentTree {
    /// No subagents in the list.
    #[default]
    Off,
    /// Each session's subagents as a tree under its row.
    On,
}

/// What sends a composer message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum ComposerSend {
    /// Enter sends.
    #[default]
    Enter,
    /// Cmd/Ctrl+Enter sends; Enter breaks the line.
    Modifier,
}

/// UI scale, applied as the document root font size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum FontSize {
    /// Smaller than the browser default.
    Small,
    /// The browser default.
    #[default]
    Default,
    /// One step up.
    Large,
    /// Two steps up.
    Xlarge,
}

/// UI language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// Follow the browser locale.
    #[default]
    Auto,
    /// English.
    En,
    /// Simplified Chinese.
    #[serde(rename = "zh-CN")]
    ZhCn,
    /// Traditional Chinese.
    #[serde(rename = "zh-TW")]
    ZhTw,
    /// Japanese.
    Ja,
}

/// How transcripts render.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptStyle {
    /// A flat list of items.
    #[default]
    Flat,
    /// Chat bubbles.
    Bubble,
}

/// How LaTeX math in a message renders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum MathStyle {
    /// Typeset: `$…$`, `$$…$$`, `\(…\)` and `\[…\]` outside code.
    #[default]
    Rendered,
    /// The text as the agent wrote it.
    Source,
}

/// How a Mermaid diagram in a message renders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum DiagramStyle {
    /// Drawn: a fenced `mermaid` block is shown as the diagram it describes.
    #[default]
    Rendered,
    /// The block as the agent wrote it.
    Source,
}

/// How long archived sessions are kept before their data is deleted.
///
/// The transcripts of an archived session stay on disk after it leaves the
/// list. This is the window after which the hourly retention pass
/// (`droppen_server::archived_retention`) deletes them: the transcript or
/// thread, and the metadata this server keeps about it. [`ArchivedRetention::Never`]
/// is the default, so nothing is deleted until the user asks for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub enum ArchivedRetention {
    /// Keep archived data forever.
    #[default]
    #[serde(rename = "never")]
    Never,
    /// Delete an archived session's data one day after it was archived.
    #[serde(rename = "1d")]
    Day1,
    /// Three days.
    #[serde(rename = "3d")]
    Day3,
    /// Five days.
    #[serde(rename = "5d")]
    Day5,
    /// Seven days.
    #[serde(rename = "7d")]
    Day7,
    /// Thirty days.
    #[serde(rename = "30d")]
    Day30,
}

impl ArchivedRetention {
    /// The window in milliseconds, or `None` for [`ArchivedRetention::Never`].
    pub fn ms(self) -> Option<i64> {
        match self {
            ArchivedRetention::Never => None,
            ArchivedRetention::Day1 => Some(1),
            ArchivedRetention::Day3 => Some(3),
            ArchivedRetention::Day5 => Some(5),
            ArchivedRetention::Day7 => Some(7),
            ArchivedRetention::Day30 => Some(30),
        }
        .map(|days| days * 24 * 60 * 60 * 1000)
    }
}

/// Default post-turn idle grace period in seconds before a resident CLI exits.
pub const DEFAULT_IDLE_EXIT_SECONDS: u32 = 60;

/// Minimum non-zero post-turn idle grace period in seconds (`0` disables
/// automatic idle exit; positive values must be at least `10` seconds to avoid
/// per-turn cold-resume thrashing).
pub const MIN_IDLE_EXIT_SECONDS: u32 = 10;

/// Maximum configurable post-turn idle grace period in seconds (24 hours).
pub const MAX_IDLE_EXIT_SECONDS: u32 = 86_400;

/// Whether `secs` is a valid `idleExitSeconds` value (`0` or `10..=86400`).
pub fn is_valid_idle_exit_seconds(secs: u32) -> bool {
    secs == 0 || (MIN_IDLE_EXIT_SECONDS..=MAX_IDLE_EXIT_SECONDS).contains(&secs)
}

/// Active `DROPPEN_RESIDENT_IDLE_MS` environment override (in milliseconds; `0`
/// means automatic idle exit is disabled by the environment), when set.
pub fn env_idle_exit_override_ms() -> Option<u64> {
    let raw = std::env::var("DROPPEN_RESIDENT_IDLE_MS").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

fn default_idle_exit_seconds() -> u32 {
    DEFAULT_IDLE_EXIT_SECONDS
}

/// Whether pinned sessions are exempt from automatic idle exit.
///
/// Opt-in: off by default so pinned sessions still release resident memory once
/// idle unless the user explicitly asks to keep them warm.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum KeepPinnedAlive {
    /// Pinned sessions retire after the normal idle grace period.
    #[default]
    Off,
    /// Pinned sessions stay resident while idle instead of auto-exiting.
    On,
}

/// The stored UI preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    /// How the session list is grouped.
    pub session_grouping: SessionGrouping,
    /// What sends a composer message.
    pub composer_send: ComposerSend,
    /// UI scale.
    pub font_size: FontSize,
    /// UI language; `auto` follows the browser locale.
    pub language: Language,
    /// How transcripts render.
    pub transcript_style: TranscriptStyle,
    /// How LaTeX math in a message renders; a body without it means `rendered`.
    // Defaulted, unlike the fields above, because it is newer than pages still
    // open somewhere: one of those saves the object it knows, without this
    // field, and that save should land rather than be refused.
    #[serde(default)]
    pub math: MathStyle,
    /// How a Mermaid diagram in a message renders; a body without it means `rendered`.
    // Defaulted for the same reason as `math`.
    #[serde(default)]
    pub diagrams: DiagramStyle,
    /// Whether the session list shows each session's subagents; a body
    /// without it means `off`.
    // Defaulted for the same reason as `math`: off is also what a page from
    // before the setting means, since it never showed the tree.
    #[serde(default)]
    pub subagent_tree: SubagentTree,
    /// How long archived sessions are kept before their data is deleted; a
    /// body without it means `never`.
    // Defaulted for the same reason as `math`: never is also what a page from
    // before the setting means, since nothing deleted archived data then.
    #[serde(default)]
    pub archived_retention: ArchivedRetention,
    /// Seconds an idle agent process stays warm after a turn before exiting
    /// gracefully; `0` disables automatic idle exit, positive values must be
    /// between `10` and `86400`. Defaults to `60`.
    #[serde(default = "default_idle_exit_seconds")]
    pub idle_exit_seconds: u32,
    /// Whether pinned sessions are exempt from automatic idle exit; defaults
    /// to `off`.
    #[serde(default)]
    pub keep_pinned_alive: KeepPinnedAlive,
    /// Read-only runtime override reported when `DROPPEN_RESIDENT_IDLE_MS` is
    /// set in the server environment (in milliseconds; `0` means disabled).
    /// Never stored in SQLite; ignored on `PUT /api/prefs`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub idle_exit_override_ms: Optional<u64>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            session_grouping: SessionGrouping::default(),
            composer_send: ComposerSend::default(),
            font_size: FontSize::default(),
            language: Language::default(),
            transcript_style: TranscriptStyle::default(),
            math: MathStyle::default(),
            diagrams: DiagramStyle::default(),
            subagent_tree: SubagentTree::default(),
            archived_retention: ArchivedRetention::default(),
            idle_exit_seconds: DEFAULT_IDLE_EXIT_SECONDS,
            keep_pinned_alive: KeepPinnedAlive::default(),
            idle_exit_override_ms: Optional(None),
        }
    }
}

/// Reading a parsed preferences object.
trait PrefsValueExt {
    /// One field of a parsed preferences file, or its default.
    ///
    /// Going through `serde_json::from_value` keeps the recognised spellings in
    /// the enum's serde attributes rather than repeating them here, so the wire
    /// values and the fallback rule cannot drift apart.
    fn prefs_field<T: DeserializeOwned + Default>(&self, key: &str) -> T;

    /// Map a parsed preferences file onto [`Prefs`], field by field.
    ///
    /// This — not the I/O — is the part with behaviour worth pinning down.
    fn prefs_from_value(&self) -> Prefs;
}

impl PrefsValueExt for Value {
    fn prefs_field<T: DeserializeOwned + Default>(&self, key: &str) -> T {
        self.get(key)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default()
    }

    fn prefs_from_value(&self) -> Prefs {
        let idle_exit_seconds = self
            .get("idleExitSeconds")
            .and_then(|value| match value {
                Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
                Value::String(s) => s.trim().parse::<u32>().ok(),
                _ => None,
            })
            .filter(|&secs| is_valid_idle_exit_seconds(secs))
            .unwrap_or(DEFAULT_IDLE_EXIT_SECONDS);
        Prefs {
            session_grouping: self.prefs_field("sessionGrouping"),
            composer_send: self.prefs_field("composerSend"),
            font_size: self.prefs_field("fontSize"),
            language: self.prefs_field("language"),
            transcript_style: self.prefs_field("transcriptStyle"),
            math: self.prefs_field("math"),
            diagrams: self.prefs_field("diagrams"),
            subagent_tree: self.prefs_field("subagentTree"),
            archived_retention: self.prefs_field("archivedRetention"),
            idle_exit_seconds,
            keep_pinned_alive: self.prefs_field("keepPinnedAlive"),
            idle_exit_override_ms: Optional(None),
        }
    }
}

/// The UI preferences: rows in the machine-wide state database, and the
/// `prefs.json` they were imported from once.
///
/// Its own type rather than methods on [`Paths`], so that reading and
/// writing the preferences goes through this module.
#[derive(Debug, Clone)]
pub struct PrefsStore {
    db: PathBuf,
    file: PathBuf,
}

impl PrefsStore {
    /// The preferences of the machine `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self {
            db: paths.config_db(),
            file: paths.config_dir().join("prefs.json"),
        }
    }

    /// `prefs.json`, the file the first read imports, if it is there.
    pub fn file(&self) -> PathBuf {
        self.file.clone()
    }
}

impl PrefsStore {
    /// The database, with `prefs.json` drained into it if nobody has yet.
    fn store(&self) -> std::sync::Arc<droppen_instance::db::Db> {
        let db = droppen_instance::db::at(&self.db);
        db.import_once(scope::PREFS, || {
            // Only string and integer values cross: a field of the wrong JSON
            // type would read as its default anyway, and importing it would put
            // a value in the table that nothing can ever parse.
            let Value::Object(map) = self.parse_file() else {
                return Vec::new();
            };
            map.into_iter()
                .filter_map(|(key, value)| match value {
                    Value::String(s) => Some((key, s)),
                    Value::Number(n) => Some((key, n.to_string())),
                    _ => None,
                })
                .collect()
        });
        db
    }

    /// The file, parsed. Read exactly once per install, by the import.
    fn parse_file(&self) -> Value {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null)
    }
}

impl PrefsStore {
    /// The stored preferences; an empty store reads as the defaults.
    ///
    /// The rows are reassembled into the object [`PrefsValueExt::prefs_from_value`] already knows
    /// how to read, rather than parsed field by field here. That keeps the fallback
    /// rule and the recognised spellings in exactly one place — a setting saved by a
    /// newer client and a setting hand-edited into nonsense degrade identically.
    pub async fn read(&self) -> Prefs {
        let stored = self.store().kv_scope(scope::PREFS);
        let raw = Value::Object(stored.into_iter().map(|(key, value)| (key, Value::String(value))).collect());
        raw.prefs_from_value()
    }
}

/// Persist the preferences, in one transaction.
///
/// Still `io::Result` because [`put_prefs`] turns its error into the route's
/// `500` and that path is part of the contract. Only the encode of a struct of
/// enums can fail, which is to say nothing can; the commit itself logs rather
/// than returns, as every other store's does.
impl PrefsStore {
    /// Persist the preferences, in one transaction.
    ///
    /// Still `io::Result` because [`put_prefs`] turns its error into the route's
    /// `500` and that path is part of the contract. Only the encode of a struct
    /// of enums can fail, which is to say nothing can; the commit itself logs
    /// rather than returns, as every other store's does.
    pub async fn write(&self, prefs: &Prefs) -> std::io::Result<()> {
        let mut to_store = prefs.clone();
        to_store.idle_exit_override_ms = Optional(None);
        let encoded = serde_json::to_value(&to_store).map_err(std::io::Error::other)?;
        let rows: Vec<(String, String)> = encoded
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| match value {
                Value::String(s) => Some((key.clone(), s.clone())),
                Value::Number(n) => Some((key.clone(), n.to_string())),
                _ => None,
            })
            .collect();
        // Replaced whole rather than upserted field by field, because that is
        // what this route means: the client PUTs the entire object, and a
        // setting it omitted is a setting it wants at its default.
        self.store().kv_replace_scope(scope::PREFS, rows.iter().map(|(key, value)| (key.as_str(), value.as_str())));
        notify_idle_policy_changed();
        Ok(())
    }
}

/// What the prefs routes use of the server's state: where the preferences are
/// stored, and the feed told when they change.
#[derive(Clone)]
pub struct PrefsState {
    /// The instance's paths, under which the preferences live.
    pub paths: Arc<Paths>,
    /// The global feed's inputs, told when a write changes what the list shows.
    pub refresh: Refresh,
}
droppen_http::substate!(PrefsState);

/// The stored UI preferences.
#[api(id = "get_prefs", group = "prefs", summary = "UI preferences", responses(200 = "UI preferences"))]
pub async fn get_prefs(State(state): State<PrefsState>) -> Json<Prefs> {
    let mut prefs = PrefsStore::of(&state.paths).read().await;
    prefs.idle_exit_override_ms = Optional(env_idle_exit_override_ms());
    Json(prefs)
}

/// Persist the UI preferences and hand them straight back.
#[api(id = "put_prefs", group = "prefs", summary = "Update UI preferences", responses(200 = "Updated preferences"), drop_default)]
pub async fn put_prefs(State(state): State<PrefsState>, ApiJson(mut prefs): ApiJson<Prefs>) -> Result<Json<Prefs>, ApiError> {
    if !is_valid_idle_exit_seconds(prefs.idle_exit_seconds) {
        return Err(ApiError::bad_request(format!(
            "idleExitSeconds must be 0 or between {MIN_IDLE_EXIT_SECONDS} and {MAX_IDLE_EXIT_SECONDS}"
        )));
    }
    prefs.idle_exit_override_ms = Optional(None);
    let store = PrefsStore::of(&state.paths);
    let before = store.read().await;
    store.write(&prefs)
        .await
        .map_err(|error| ApiError::internal(format!("failed to write prefs: {error}")))?;
    // The one setting the server itself acts on: every open list is re-sent,
    // with the subagents or without them.
    if before.subagent_tree != prefs.subagent_tree {
        state.refresh.request_refresh(None);
    }
    prefs.idle_exit_override_ms = Optional(env_idle_exit_override_ms());
    Ok(Json(prefs))
}

impl PrefsState {
    /// Register this subsystem's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        PrefsState: FromRef<S>,
    {
        router.get("/api/prefs", get_prefs).put("/api/prefs", put_prefs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each sidecar is per instance: a path that went through the config
    /// directory would be one shared file again.
    #[test]
    fn the_moved_sidecars_are_disjoint_between_instances() {
        let a = droppen_instance::paths::Paths::for_instance(PathBuf::from("/home/me"), "a");
        let b = droppen_instance::paths::Paths::for_instance(PathBuf::from("/home/me"), "b");

        assert_ne!(a.instance_dir().join("scheduled-tasks.json"), b.instance_dir().join("scheduled-tasks.json"));

        // And the sidecars that are shared by design did not move with them.
        assert_eq!(crate::prefs::PrefsStore::of(&a).file(), crate::prefs::PrefsStore::of(&b).file());
        assert_eq!(a.config_dir().join("titles.json"), b.config_dir().join("titles.json"));
        assert_eq!(a.config_dir().join("seen.json"), b.config_dir().join("seen.json"));
        assert_eq!(a.config_dir().join("archived.json"), b.config_dir().join("archived.json"));
    }

    #[test]
    fn a_missing_file_reads_as_the_defaults() {
        let prefs = (Value::Null).prefs_from_value();
        assert_eq!(prefs, Prefs::default());
        assert_eq!(prefs.session_grouping, SessionGrouping::Flat);
        assert_eq!(prefs.composer_send, ComposerSend::Enter);
        assert_eq!(prefs.font_size, FontSize::Default);
        assert_eq!(prefs.language, Language::Auto);
        assert_eq!(prefs.transcript_style, TranscriptStyle::Flat);
        assert_eq!(prefs.math, MathStyle::Rendered, "math is typeset unless the user asks for the source");
        assert_eq!(prefs.diagrams, DiagramStyle::Rendered, "and so are diagrams drawn");
        assert_eq!(prefs.subagent_tree, SubagentTree::Off, "opt-in");
        assert_eq!(prefs.archived_retention, ArchivedRetention::Never, "nothing is deleted until asked");
        assert_eq!(prefs.idle_exit_seconds, DEFAULT_IDLE_EXIT_SECONDS);
        assert_eq!(prefs.keep_pinned_alive, KeepPinnedAlive::Off);
    }

    #[test]
    fn every_field_is_read_when_it_is_recognised() {
        let raw = serde_json::json!({
            "sessionGrouping": "directory",
            "composerSend": "modifier",
            "fontSize": "xlarge",
            "language": "zh-TW",
            "transcriptStyle": "bubble",
            "math": "source",
            "diagrams": "source",
            "subagentTree": "on",
            "archivedRetention": "7d",
            "idleExitSeconds": 300,
            "keepPinnedAlive": "on",
        });
        let prefs = (raw).prefs_from_value();
        assert_eq!(prefs.subagent_tree, SubagentTree::On);
        assert_eq!(prefs.archived_retention, ArchivedRetention::Day7);
        assert_eq!(prefs.idle_exit_seconds, 300);
        assert_eq!(prefs.keep_pinned_alive, KeepPinnedAlive::On);
        assert_eq!(prefs.session_grouping, SessionGrouping::Directory);
        assert_eq!(prefs.composer_send, ComposerSend::Modifier);
        assert_eq!(prefs.font_size, FontSize::Xlarge);
        assert_eq!(prefs.language, Language::ZhTw);
        assert_eq!(prefs.transcript_style, TranscriptStyle::Bubble);
        assert_eq!(prefs.math, MathStyle::Source);
        assert_eq!(prefs.diagrams, DiagramStyle::Source);
    }

    #[test]
    fn an_unrecognised_value_only_costs_its_own_field() {
        let raw = serde_json::json!({
            "sessionGrouping": "directory",
            "fontSize": "gigantic",
            "language": 42,
            "transcriptStyle": "bubble",
            "archivedRetention": "2d",
        });
        let prefs = (raw).prefs_from_value();
        assert_eq!(prefs.font_size, FontSize::Default, "an unknown size falls back on its own");
        assert_eq!(prefs.language, Language::Auto, "so does a value of the wrong JSON type");
        assert_eq!(prefs.composer_send, ComposerSend::Enter, "an absent field is a default");
        assert_eq!(prefs.session_grouping, SessionGrouping::Directory, "the readable fields survive");
        assert_eq!(prefs.transcript_style, TranscriptStyle::Bubble);
        assert_eq!(
            prefs.archived_retention,
            ArchivedRetention::Never,
            "an unknown window falls back on its own"
        );
    }

    #[test]
    fn a_file_that_is_not_an_object_reads_as_the_defaults() {
        for raw in [serde_json::json!("nonsense"), serde_json::json!([1, 2]), serde_json::json!(7)] {
            assert_eq!((raw).prefs_from_value(), Prefs::default());
        }
    }

    #[test]
    fn the_wire_spellings_are_the_contract_ones() {
        let prefs = Prefs {
            session_grouping: SessionGrouping::Directory,
            composer_send: ComposerSend::Modifier,
            font_size: FontSize::Xlarge,
            language: Language::ZhCn,
            transcript_style: TranscriptStyle::Bubble,
            math: MathStyle::Source,
            diagrams: DiagramStyle::Source,
            subagent_tree: SubagentTree::On,
            archived_retention: ArchivedRetention::Day7,
            idle_exit_seconds: 120,
            keep_pinned_alive: KeepPinnedAlive::On,
            idle_exit_override_ms: None.into(),
        };
        let encoded = serde_json::to_value(&prefs).expect("encode");
        assert_eq!(encoded["subagentTree"], "on", "a string, which is what the store keeps");
        assert_eq!(encoded["sessionGrouping"], "directory");
        assert_eq!(encoded["composerSend"], "modifier");
        assert_eq!(encoded["fontSize"], "xlarge");
        assert_eq!(encoded["language"], "zh-CN", "the locale tags are literal, not kebab-cased");
        assert_eq!(encoded["transcriptStyle"], "bubble");
        assert_eq!(encoded["math"], "source");
        assert_eq!(encoded["diagrams"], "source");
        assert_eq!(encoded["archivedRetention"], "7d", "a window is its short wire spelling");
        assert_eq!(encoded["idleExitSeconds"], 120);
        assert_eq!(encoded["keepPinnedAlive"], "on");
    }

    #[test]
    fn every_window_is_milliseconds_or_never() {
        assert_eq!(ArchivedRetention::Never.ms(), None);
        assert_eq!(ArchivedRetention::Day1.ms(), Some(24 * 60 * 60 * 1000));
        assert_eq!(ArchivedRetention::Day30.ms(), Some(30 * 24 * 60 * 60 * 1000));
    }

    /// A page from before the setting saves the five fields it knows. The save
    /// lands, and the setting it never mentioned goes back to its default: a
    /// PUT is the whole object.
    #[test]
    fn a_body_without_math_is_still_a_save() {
        let body = serde_json::json!({
            "sessionGrouping": "directory",
            "composerSend": "modifier",
            "fontSize": "large",
            "language": "ja",
            "transcriptStyle": "bubble",
        });
        let prefs: Prefs = serde_json::from_value(body).expect("an older page's save decodes");
        assert_eq!(prefs.session_grouping, SessionGrouping::Directory);
        assert_eq!(prefs.math, MathStyle::Rendered);
    }

    /// The same for a page from before diagrams: its save lands, and diagrams
    /// go back to being drawn.
    #[test]
    fn a_body_without_diagrams_is_still_a_save() {
        let body = serde_json::json!({
            "sessionGrouping": "directory",
            "composerSend": "modifier",
            "fontSize": "large",
            "language": "ja",
            "transcriptStyle": "bubble",
            "math": "source",
        });
        let prefs: Prefs = serde_json::from_value(body).expect("an older page's save decodes");
        assert_eq!(prefs.math, MathStyle::Source);
        assert_eq!(prefs.diagrams, DiagramStyle::Rendered);
        assert_eq!(
            prefs.archived_retention,
            ArchivedRetention::Never,
            "and nothing is deleted until a page says so"
        );
    }

    fn paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        (dir, paths)
    }

    fn saved() -> Prefs {
        Prefs {
            session_grouping: SessionGrouping::Directory,
            composer_send: ComposerSend::Modifier,
            font_size: FontSize::Large,
            language: Language::Ja,
            transcript_style: TranscriptStyle::Bubble,
            math: MathStyle::Source,
            diagrams: DiagramStyle::Source,
            subagent_tree: SubagentTree::On,
            archived_retention: ArchivedRetention::Day7,
            idle_exit_seconds: 0,
            keep_pinned_alive: KeepPinnedAlive::On,
            idle_exit_override_ms: None.into(),
        }
    }

    /// The file is an input, once, and never an output. A save that wrote it
    /// back would be a save that a hand-restored `prefs.json` could not survive
    /// being imported from.
    #[tokio::test]
    async fn a_save_round_trips_and_writes_no_file() {
        let (_dir, paths) = paths();
        let store = PrefsStore::of(&paths);
        assert_eq!(store.read().await, Prefs::default(), "an empty store is the defaults");

        store.write(&saved()).await.expect("write");
        assert_eq!(store.read().await, saved());
        assert!(!store.file().exists(), "no file is created where there was none");
    }

    #[tokio::test]
    async fn a_pre_existing_file_is_read_and_then_left_untouched() {
        let (_dir, paths) = paths();
        let store = PrefsStore::of(&paths);
        std::fs::create_dir_all(paths.config_dir()).expect("config dir");
        let before = "{\n  \"language\": \"ja\"\n}\n";
        std::fs::write(store.file(), before).expect("seed");

        assert_eq!(store.read().await.language, Language::Ja, "the import read it");
        store.write(&Prefs::default()).await.expect("write");
        assert_eq!(store.read().await.language, Language::Auto, "and the save took");
        assert_eq!(
            std::fs::read_to_string(store.file()).expect("read"),
            before,
            "byte for byte as it was found, import and save notwithstanding"
        );
    }

    /// The file is drained on the first look and never consulted again, so a
    /// setting the user has since changed is not undone by the file that still
    /// remembers the old one.
    #[tokio::test]
    async fn the_file_is_imported_once_and_then_stops_being_the_truth() {
        let (_dir, paths) = paths();
        let store = PrefsStore::of(&paths);
        std::fs::create_dir_all(paths.config_dir()).expect("config dir");
        std::fs::write(store.file(), r#"{"language":"ja","fontSize":42}"#).expect("seed");

        let prefs = store.read().await;
        assert_eq!(prefs.language, Language::Ja, "what was in the file is in the store");
        assert_eq!(
            prefs.font_size,
            FontSize::Default,
            "and a field of the wrong type still costs only itself"
        );

        std::fs::write(store.file(), r#"{"language":"en"}"#).expect("re-seed");
        assert_eq!(store.read().await.language, Language::Ja, "the import does not run a second time");
    }

    #[test]
    fn a_client_from_before_the_tree_can_still_save() {
        let older = serde_json::json!({"sessionGrouping": "directory", "composerSend": "enter", "fontSize": "default", "language": "auto", "transcriptStyle": "flat"});
        let prefs: Prefs = serde_json::from_value(older).expect("accepted without the new field");
        assert_eq!(
            (prefs.session_grouping, prefs.subagent_tree),
            (SessionGrouping::Directory, SubagentTree::Off)
        );
    }

    #[tokio::test]
    async fn a_setting_is_still_there_through_a_fresh_connection() {
        let (_dir, paths) = paths();
        let store = PrefsStore::of(&paths);
        store.write(&saved()).await.expect("write");

        let reopened = droppen_instance::db::Db::open(paths.config_db());
        assert_eq!(reopened.kv_scope(scope::PREFS).get("language").map(String::as_str), Some("ja"));
        assert_eq!(
            reopened.kv_scope(scope::PREFS).get("subagentTree").map(String::as_str),
            Some("on"),
            "kept, as a string"
        );
        assert_eq!(
            reopened.kv_scope(scope::PREFS).get("archivedRetention").map(String::as_str),
            Some("7d"),
            "a window keeps its short spelling"
        );
        assert_eq!(
            reopened.kv_scope(scope::PREFS).get("idleExitSeconds").map(String::as_str),
            Some("0"),
            "idle exit seconds stored as its decimal spelling"
        );
        assert_eq!(
            reopened.kv_scope(scope::PREFS).get("keepPinnedAlive").map(String::as_str),
            Some("on"),
        );
        assert_eq!(
            reopened.kv_scope(scope::PREFS).len(),
            11,
            "one row per field, and the row is the wire spelling"
        );
    }
}
